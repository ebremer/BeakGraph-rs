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

use std::cell::{Cell, RefCell};
use std::collections::HashSet;
use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use multara_core::OpenOptions;
use multara_zarr::{Array as ZarrArray, BytesCodec, DataType, DirectoryStore, Hierarchy, Node, Serializer, Store, ZipStore};
use serde_json::{Map, Value};

use crate::container::source::{Bytes, Source, error_of};
use crate::container::typed::{ElementType, Storage, TypedArray};
use crate::container::zarr::CHUNK_MAX;
use crate::container::{Array, Attr, Attrs, Group, STORE_GROUP};
use crate::io::{Data, Mapped};
use crate::remote::RemoteKeys;
use crate::{Error, Result};

/// The name of a node's metadata document.
pub const ZARR_JSON: &str = "zarr.json";

/// The most chunks of a store's byte arrays, all together, that the metadata
/// alone says there are: those not stored, and over HTTP every one, for what
/// the server has is not known before it is read.
const MOST_UNSEEN: u64 = 1 << 20;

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
    /// The chunks so far that the metadata alone says there are ([`MOST_UNSEEN`]).
    unseen: Cell<u64>,
    /// The bytes of the chunks stored so far, and of those that are not.
    stored: Cell<u64>,
    absent: Cell<u64>,
    /// What every chunk that is not stored is a part of.
    zeros: RefCell<Data>,
}

/// Reads the tree of the Zarr store in the directory `root`.
pub(crate) fn read_directory(root: &Path) -> Result<Group> {
    let store = Arc::new(DirectoryStore::new(root));
    let reader = Reader::new(Place::Directory(root.to_owned()), root.display().to_string());
    reader.read(store)
}

/// Reads the tree of the Zarr store in the ZIP archive `mapped`; `name` is for messages.
pub(crate) fn read_archive(mapped: Mapped, name: &str) -> Result<Group> {
    let source = Arc::new(Source::new(Bytes::Local(mapped.clone()), name));
    let zip = ZipStore::open_with(source, &OpenOptions::default().with_strict(true))
        .map_err(|e| Error::format(format!("{name}: not a ZIP archive, or its central directory is damaged: {}", e.message())))?;
    let zip = Arc::new(zip);
    let reader = Reader::new(Place::Archive { zip: Arc::clone(&zip), mapped }, name.to_owned());
    reader.read(zip)
}

/// Reads the tree of the Zarr directory store at `keys`, over HTTP.
pub(crate) fn read_remote(keys: RemoteKeys) -> Result<Group> {
    let keys = Arc::new(keys);
    let reader = Reader::new(Place::Remote(Arc::clone(&keys)), keys.describe());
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
    fn new(place: Place, what: String) -> Reader {
        let none = Cell::default;
        Reader { place, what, unseen: none(), stored: none(), absent: none(), zeros: RefCell::new(Data::empty()) }
    }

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
        // As the HDF5 reader has it of a dataset never written, but for what a tool may leave out.
        if self.absent.get() > self.stored.get().max(CHUNK_MAX) {
            return Err(Error::format(format!(
                "{what}: {} bytes of its arrays are not stored, more than the {} that are (damaged store)",
                self.absent.get(),
                self.stored.get()
            )));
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
        if let Ok(typed) = &typed {
            self.rows(array, typed, &shown)?;
        }
        Ok(Array { path: shown, attrs, bytes, typed })
    }

    /// Holds the typed array `array`, which is read a chunk at a time, to what a
    /// byte array is held to: its chunks no longer than a writer makes them,
    /// and, where it is longer than that itself, not most of it unstored.
    fn rows(&self, array: &ZarrArray, typed: &TypedArray, shown: &str) -> Result<()> {
        let Storage::Zarr { rows: read, .. } = typed.storage else { return Ok(()) };
        let row = typed.shape[1..].iter().try_fold(typed.ty.bytes(), |n, &d| n.checked_mul(d));
        let bytes = |rows: u64| row.and_then(|row| row.checked_mul(rows.min(typed.shape[0]))).unwrap_or(u64::MAX);
        if bytes(read) > CHUNK_MAX {
            return Err(Error::format(format!(
                "array '{shown}' is in chunks of {read} rows, {} bytes: more than the {CHUNK_MAX} of the largest chunk a writer makes \
                 (SPECIFICATIONS.md §3a, item 3)",
                bytes(read)
            )));
        }
        if bytes(typed.shape[0]) <= CHUNK_MAX {
            return Ok(());
        }
        let chunk = array.metadata().chunk_shape[0];
        let count = typed.shape[0].div_ceil(chunk);
        if matches!(self.place, Place::Remote(_)) {
            return self.unseen(count, shown);
        }
        let mut at = vec![0; typed.shape.len()];
        for c in 0..count {
            at[0] = c;
            if self.is_stored(&array.chunk_key(&at))? {
                self.stored.set(self.stored.get().saturating_add(bytes(chunk)));
            } else {
                self.unseen(1, shown)?;
                self.absent.set(self.absent.get().saturating_add(bytes(chunk)));
            }
        }
        Ok(())
    }

    /// Whether the store, a directory or an archive, holds a value for `key`.
    fn is_stored(&self, key: &str) -> Result<bool> {
        match &self.place {
            Place::Directory(root) => Ok(file_of(root, key).is_file()),
            Place::Archive { zip, .. } => Ok(zip.entry(key).map_err(|e| self.error(&e))?.is_some()),
            Place::Remote(_) => Ok(true),
        }
    }

    /// The bytes of a byte array of `len` bytes in chunks of `chunk_len`, each where it lies.
    fn chunks(&self, array: &ZarrArray, shown: &str, len: u64, chunk_len: u64, fill_is_zero: bool) -> Result<Data> {
        if len == 0 {
            return Ok(Data::empty());
        }
        let count = len.div_ceil(chunk_len);
        if matches!(self.place, Place::Remote(_)) {
            self.unseen(count, shown)?;
        }
        // Of several in a directory, those that are there: asking for each takes long where most are not.
        let listed = match &self.place {
            Place::Directory(root) if count > 1 => Some(files_beside(&file_of(root, &array.chunk_key(&[0])))?),
            _ => None,
        };
        // As many as are found, not as many as the metadata says.
        let mut chunks = Vec::new();
        for i in 0..count {
            let key = array.chunk_key(&[i]);
            let there = listed.as_ref().is_none_or(|files| key.rsplit('/').next().is_some_and(|name| files.contains(OsStr::new(name))));
            // Over HTTP, one the server does not have is found out as it is read: zeros no longer than here.
            let may_be_zeros = fill_is_zero && chunk_len.min(len - i * chunk_len) <= CHUNK_MAX;
            let chunk = if there { self.chunk(&key, chunk_len, may_be_zeros)? } else { None };
            match chunk {
                Some(chunk) => {
                    // Zarr stores every chunk at its full declared length (SPEC §3a, item 3).
                    if chunk.len() != chunk_len {
                        return Err(Error::format(format!(
                            "chunk '{key}' of array '{shown}' holds {} bytes where the array declares chunks of {chunk_len} (SPECIFICATIONS.md §3a, item 3)",
                            chunk.len()
                        )));
                    }
                    self.stored.set(self.stored.get().saturating_add(chunk_len));
                    chunks.push(chunk);
                }
                None if fill_is_zero => {
                    self.unseen(1, shown)?;
                    // The last of an array: as much of it as the array has.
                    chunks.push(self.zeros(chunk_len.min(len - i * chunk_len), &key, shown)?);
                }
                None => {
                    return Err(Error::format(format!(
                        "chunk '{key}' of array '{shown}' is not stored and the array's fill value is not 0 (SPECIFICATIONS.md §3a, item 4)"
                    )));
                }
            }
        }
        Data::from_chunks(chunks, chunk_len, len)
    }

    /// Counts `chunks` of the array `shown` that nothing but the metadata
    /// says there are: an error past [`MOST_UNSEEN`].
    fn unseen(&self, chunks: u64, shown: &str) -> Result<()> {
        self.unseen.set(self.unseen.get().saturating_add(chunks));
        if self.unseen.get() > MOST_UNSEEN {
            let why = match self.place {
                Place::Remote(_) => "in more chunks than are read over HTTP",
                _ => "in chunks most of which are not stored (damaged store)",
            };
            return Err(Error::format(format!("{}: up to array '{shown}' there are {} {why}", self.what, self.unseen.get())));
        }
        Ok(())
    }

    /// `len` bytes of the chunk `key` of array `shown`, which is not stored:
    /// zeros, the same ones for every such chunk.
    fn zeros(&self, len: u64, key: &str, shown: &str) -> Result<Data> {
        if len > CHUNK_MAX {
            return Err(Error::format(format!(
                "chunk '{key}' of array '{shown}' is not stored, and its {len} bytes are more than the {CHUNK_MAX} of the largest chunk \
                 a writer makes (SPECIFICATIONS.md §3a, item 3)"
            )));
        }
        self.absent.set(self.absent.get().saturating_add(len));
        let mut zeros = self.zeros.borrow_mut();
        if zeros.len() < len {
            *zeros = Data::from_vec(vec![0; len.next_power_of_two() as usize]);
        }
        zeros.slice(0..len)
    }

    /// The value of the chunk `key`, of `len` bytes, where it lies; `None` when the store does
    /// not hold it. Over HTTP it is read as it is used, and is zeros when the
    /// server has none and `fill_is_zero`.
    fn chunk(&self, key: &str, len: u64, fill_is_zero: bool) -> Result<Option<Data>> {
        match &self.place {
            Place::Directory(root) => {
                let file = file_of(root, key);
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

/// The file of the key `key` in the directory store `root`.
fn file_of(root: &Path, key: &str) -> PathBuf {
    let mut file = root.to_owned();
    file.extend(key.split('/'));
    file
}

/// The names in the directory of `file`: none if there is no such directory.
fn files_beside(file: &Path) -> Result<HashSet<OsString>> {
    let Some(directory) = file.parent() else { return Ok(HashSet::new()) };
    let failed = |e: std::io::Error| Error::Io(std::io::Error::new(e.kind(), format!("{}: {e}", directory.display())));
    match std::fs::read_dir(directory) {
        Ok(entries) => entries.map(|entry| entry.map(|e| e.file_name()).map_err(failed)).collect(),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(HashSet::new()),
        Err(e) => Err(failed(e)),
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
