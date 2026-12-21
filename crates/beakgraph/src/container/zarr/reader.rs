//! Reading the Zarr container through Multara's reader (`multara-zarr`): the
//! metadata of every node, consolidated or not, and the arrays of a store in a
//! directory, in a ZIP archive or at an `http:` URL.
//!
//! Only the root and the `.BG` group with what is below it are read (SPEC §3,
//! item 6). A byte array is not copied: each of its chunks is the file of its
//! key, mapped, or the bytes of its entry where they lie in the mapped
//! archive, or a range read over HTTP as it is used. A typed array is read by
//! Multara a chunk of rows at a time, which undoes its codecs (shards, zstd,
//! `vlen-utf8`).

use std::path::{Path, PathBuf};
use std::sync::Arc;

use multara_core::OpenOptions;
use multara_zarr::{Array as ZarrArray, BytesCodec, DataType, DirectoryStore, Hierarchy, Node, Serializer, Store, ZipStore};
use serde_json::{Map, Value};

use crate::container::source::{Bytes, Source, error_of};
use crate::container::typed::{ElementType, Storage, TypedArray};
use crate::container::{Array, Attr, Attrs, Group, STORE_GROUP};
use crate::io::{Data, Mapped};
use crate::remote::RemoteKeys;
use crate::{Error, Result};

/// The name of a node's metadata document.
pub const ZARR_JSON: &str = "zarr.json";

/// Where the values of a store's keys are, as BeakGraph reads its chunks.
enum Place {
    /// A directory: the key `a/b` is the file `a/b` below it.
    Directory(PathBuf),
    /// A ZIP archive, mapped, whose entries are stored as they are.
    Archive { zip: Arc<ZipStore>, mapped: Mapped },
    /// A directory over HTTP: its keys are URLs below the store's.
    Remote(Arc<RemoteKeys>),
}

/// A store being read: its keys, and what it is, for messages.
struct Reader {
    place: Place,
    what: String,
}

/// Reads the tree of the Zarr store in the directory `root`.
pub(crate) fn read_directory(root: &Path) -> Result<Group> {
    let store = Arc::new(DirectoryStore::new(root));
    let reader = Reader { place: Place::Directory(root.to_owned()), what: root.display().to_string() };
    reader.read(store)
}

/// Reads the tree of the Zarr store in the ZIP archive `mapped`; `name` is for messages.
pub(crate) fn read_archive(mapped: Mapped, name: &str) -> Result<Group> {
    let source = Arc::new(Source::new(Bytes::Local(mapped.clone()), name));
    let zip = ZipStore::open_with(source, &OpenOptions::default().with_strict(true))
        .map_err(|e| Error::format(format!("{name}: not a ZIP archive, or its central directory is damaged: {}", e.message())))?;
    let zip = Arc::new(zip);
    let reader = Reader { place: Place::Archive { zip: Arc::clone(&zip), mapped }, what: name.to_owned() };
    reader.read(zip)
}

/// Reads the tree of the Zarr directory store at `keys`, over HTTP.
pub(crate) fn read_remote(keys: RemoteKeys) -> Result<Group> {
    let keys = Arc::new(keys);
    let reader = Reader { place: Place::Remote(Arc::clone(&keys)), what: keys.describe() };
    reader.read(keys)
}

/// An attribute's value as the tree keeps it.
fn attr(value: &Value) -> Attr {
    match value {
        Value::Number(n) if n.is_i64() => Attr::Int(n.as_i64().expect("an i64")),
        Value::String(s) => Attr::Str(s.clone()),
        other => Attr::Other(other.to_string()),
    }
}

fn attributes(map: &Map<String, Value>) -> Attrs {
    map.iter().map(|(name, value)| (name.clone(), attr(value))).collect()
}

/// The element type of a typed array, of Zarr's `data_type`.
fn element_type(data_type: DataType) -> Option<ElementType> {
    Some(match data_type {
        DataType::Float64 => ElementType::F64,
        DataType::Float32 => ElementType::F32,
        DataType::Int64 => ElementType::I64,
        DataType::Int32 => ElementType::I32,
        DataType::Bool => ElementType::Bool,
        DataType::UInt16 => ElementType::U16,
        DataType::String => ElementType::Str,
        _ => return None,
    })
}

impl Reader {
    fn error(&self, e: &multara_core::Error) -> Error {
        error_of(&self.what, e)
    }

    /// Reads the root group and, below it, the `.BG` group with everything in it.
    fn read(&self, store: Arc<dyn Store>) -> Result<Group> {
        let what = &self.what;
        if store.get(ZARR_JSON).map_err(|e| self.error(&e))?.is_none() {
            return Err(Error::format(format!("{what}: no {ZARR_JSON} at the root: not a Zarr v3 store (SPECIFICATIONS.md §3a, item 1)")));
        }
        let mut hierarchy = Hierarchy::open_root(store, &OpenOptions::default()).map_err(|e| self.error(&e))?;
        let Node::Group(root) = hierarchy.root() else {
            return Err(Error::format(format!("{what}: '/' must be a Zarr group")));
        };
        let mut tree = Group { path: "/".into(), attrs: attributes(&root.attributes), ..Group::default() };
        if matches!(self.place, Place::Remote(_)) && !hierarchy.is_consolidated() {
            return Err(Error::unsupported(format!(
                "{what}: a Zarr store read over HTTP must carry consolidated metadata in its root zarr.json (its directories cannot be listed)"
            )));
        }
        hierarchy.load_tree(STORE_GROUP).map_err(|e| self.error(&e))?;
        let below = format!("{STORE_GROUP}/");
        let inside = |path: &str| path == STORE_GROUP || path.starts_with(&below);
        if let Some((path, why)) = hierarchy.left_out().find(|(path, _)| inside(path)) {
            return Err(Error::format(format!("{what}: '/{path}' is not a Zarr v3 node (SPECIFICATIONS.md §3a): {why}")));
        }
        // Parents before their children; a node whose parent is not a group is not in the tree.
        let mut nodes: Vec<(&str, &Node)> = hierarchy.nodes().filter(|(path, _)| inside(path)).collect();
        nodes.sort_by_key(|(path, _)| path.matches('/').count());
        for (path, node) in nodes {
            let (parent, name) = path.rsplit_once('/').unwrap_or(("", path));
            let shown = format!("/{path}");
            let Some(group) = find(&mut tree, parent) else { continue };
            match node {
                Node::Group(g) => {
                    let child = Group { path: shown, attrs: attributes(&g.attributes), ..Group::default() };
                    group.groups.insert(name.to_owned(), child);
                }
                Node::Array(array) => {
                    let array = self.array(array, shown)?;
                    group.arrays.insert(name.to_owned(), array);
                }
            }
        }
        Ok(tree)
    }

    /// The array `array` of the tree: its bytes, if it is a byte array, or its rows, if a typed one.
    fn array(&self, array: &Arc<ZarrArray>, shown: String) -> Result<Array> {
        let attrs = attributes(&array.metadata().attributes);
        let (bytes, typed) = match byte_array(array, &shown) {
            Ok((len, chunk_len, fill_is_zero)) => {
                (Ok(self.chunks(array, &shown, len, chunk_len, fill_is_zero)?), Err(format!("'{shown}' is not a typed array")))
            }
            Err(why) => (Err(why), typed_array(array, &shown)),
        };
        Ok(Array { path: shown, attrs, bytes, typed })
    }

    /// The bytes of a byte array of `len` bytes in chunks of `chunk_len`, each where it lies.
    fn chunks(&self, array: &ZarrArray, shown: &str, len: u64, chunk_len: u64, fill_is_zero: bool) -> Result<Data> {
        if len == 0 {
            return Ok(Data::empty());
        }
        let count = len.div_ceil(chunk_len);
        let mut chunks = Vec::with_capacity(count as usize);
        for i in 0..count {
            let key = array.chunk_key(&[i]);
            match self.chunk(&key, chunk_len, fill_is_zero)? {
                Some(chunk) => {
                    // Zarr stores every chunk at its full declared length (SPEC §3a, item 3).
                    if chunk.len() != chunk_len {
                        return Err(Error::format(format!(
                            "chunk '{key}' of array '{shown}' holds {} bytes where the array declares chunks of {chunk_len} (SPECIFICATIONS.md §3a, item 3)",
                            chunk.len()
                        )));
                    }
                    chunks.push(chunk);
                }
                None if fill_is_zero => chunks.push(Data::from_vec(vec![0; chunk_len as usize])),
                None => {
                    return Err(Error::format(format!(
                        "chunk '{key}' of array '{shown}' is not stored and the array's fill value is not 0 (SPECIFICATIONS.md §3a, item 4)"
                    )));
                }
            }
        }
        Data::from_chunks(chunks, chunk_len, len)
    }

    /// The value of the chunk `key`, of `len` bytes, where it lies; `None` when the store does
    /// not hold it. Over HTTP it is read as it is used, and is zeros when the
    /// server has none and `fill_is_zero`.
    fn chunk(&self, key: &str, len: u64, fill_is_zero: bool) -> Result<Option<Data>> {
        match &self.place {
            Place::Directory(root) => {
                let mut file = root.clone();
                file.extend(key.split('/'));
                match std::fs::metadata(&file) {
                    Ok(m) if m.is_file() => Ok(Some(Mapped::open(&file)?.data())),
                    Ok(_) => Ok(None),
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
                    Err(e) => Err(Error::Io(std::io::Error::new(e.kind(), format!("{}: {e}", file.display())))),
                }
            }
            Place::Archive { zip, mapped } => {
                let Some(entry) = zip.entry(key).map_err(|e| self.error(&e))? else {
                    return Ok(None);
                };
                if !entry.is_stored() {
                    return Err(Error::format(format!(
                        "{}: entry '{key}' is {}; every entry of a Zarr archive must be stored, not compressed and not encrypted (SPECIFICATIONS.md §3a, item 8)",
                        self.what,
                        if entry.encrypted { "encrypted" } else { "compressed" }
                    )));
                }
                let damaged = || Error::format(format!("{}: the local header of entry '{key}' is damaged", self.what));
                let end = entry.offset.checked_add(entry.size).ok_or_else(damaged)?;
                Ok(Some(mapped.slice(entry.offset..end).map_err(|_| damaged())?))
            }
            Place::Remote(keys) => keys.get_chunk(key, len, fill_is_zero).map(Some),
        }
    }
}

/// The group at `path` (`""` for the root) of `tree`, if there is one.
fn find<'t>(tree: &'t mut Group, path: &str) -> Option<&'t mut Group> {
    if path.is_empty() {
        return Some(tree);
    }
    path.split('/').try_fold(tree, |group, name| group.groups.get_mut(name))
}

/// Checks an array's metadata against the byte profile (SPEC §3a, items
/// 2-4): its length, the bytes of a chunk, and whether chunks not stored are
/// zeros. The error is the message a reader of the array's bytes gets.
fn byte_array(array: &ZarrArray, shown: &str) -> std::result::Result<(u64, u64, bool), String> {
    let rule = "(SPECIFICATIONS.md §3a, item 2)";
    let meta = array.metadata();
    let ([len], [chunk_len]) = (meta.shape.as_slice(), meta.chunk_shape.as_slice()) else {
        return Err(format!("Array '{shown}' must be 1-dimensional {rule}; found shape {}", Value::from(meta.shape.clone())));
    };
    if !matches!(meta.data_type, DataType::UInt8 | DataType::Int8) {
        return Err(format!("Array '{shown}' must hold uint8 elements {rule}; found data_type \"{}\"", meta.data_type.name()));
    }
    let plain = meta.codecs.array.is_empty() && meta.codecs.bytes.is_empty() && matches!(meta.codecs.serializer, Serializer::Bytes(_));
    if !plain {
        return Err(format!(
            "Array '{shown}' must be stored by the bytes codec alone, uncompressed {rule}; found codecs {}",
            Value::from(meta.codecs.names())
        ));
    }
    Ok((*len, *chunk_len, meta.fill_bytes == [0]))
}

/// An array's metadata as a typed array of `/.BG/arrays` (SPEC §7.6c):
/// chunked (and sharded) by whole rows, its fill value 0, false or `""`, its
/// codecs any that Multara reads; or why it is not one.
fn typed_array(array: &Arc<ZarrArray>, shown: &str) -> std::result::Result<TypedArray, String> {
    let meta = array.metadata();
    let Some(ty) = element_type(meta.data_type) else {
        return Err(format!("'{shown}' holds data_type \"{}\", no element type of a typed array", meta.data_type.name()));
    };
    let unsupported = |what: String| Err(format!("'{shown}' is a typed array {what}, which is not read"));
    let shape = &meta.shape;
    let rows_only = |chunk: &[u64]| !shape.is_empty() && chunk.len() == shape.len() && chunk[1..] == shape[1..];
    let inner = meta.read_chunk_shape();
    if !rows_only(&meta.chunk_shape) || !rows_only(inner) {
        return unsupported(format!("of chunk shape {:?} for its shape {shape:?}", meta.chunk_shape));
    }
    if meta.fill_bytes.iter().any(|&b| b != 0) {
        return unsupported("whose fill value is not 0, false or \"\"".into());
    }
    if let Some(why) = array.unsupported() {
        return unsupported(format!("with codecs {why}"));
    }
    let compressed = meta.is_sharded() || meta.codecs.bytes.iter().any(BytesCodec::is_compressor);
    let dims = meta.dimension_names.as_ref().map(|names| names.iter().map(|n| n.clone().unwrap_or_default()).collect());
    let storage = Storage::Zarr { rows: inner[0], array: Arc::clone(array), compressed };
    Ok(TypedArray::new(shown.to_owned(), ty, shape.clone(), dims, storage, None))
}
