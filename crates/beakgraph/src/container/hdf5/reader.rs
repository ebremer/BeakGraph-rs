//! Reading the HDF5 container, through Multara's reader (`multara-hdf5`):
//! every file that HDF5 1.0 to 2.0 writes, whatever its superblock, object
//! headers, groups or index of chunks.
//!
//! The tree of groups and attributes is read when a store opens. The bytes of
//! a dataset are not copied: Multara says where they are, and they are a
//! slice of the mapped file or a range of a remote one. A typed array's chunks
//! are read the same way, one at a time as rows are read, and Multara undoes
//! their filters; it also finds the strings of the global heap.

use std::collections::HashSet;
use std::sync::{Arc, Mutex};

use multara_core::{ErrorKind, OpenOptions};
use multara_hdf5::{
    Attribute, Chunk, Dataset, Datatype, Group as H5Group, Hdf5File, Link, Location, Object, StorageKind, TypeClass, Value,
};
use multara_io::{ByteOrder, ReadAt};

use crate::container::typed::{Codec, ElementType, Storage, TypedArray};
use crate::container::{Array, Attr, Attrs, Group, STORE_GROUP};
use crate::io::{Data, Mapped};
use crate::remote::RemoteFile;
use crate::{Error, Result};

/// Groups nested deeper than this are taken for a cycle.
const MAX_DEPTH: usize = 64;

/// Where a file's bytes are, as BeakGraph holds them.
enum Bytes {
    /// A file in memory (mapped), whose structures Multara reads where they lie.
    Local(Mapped),
    /// A file read over HTTP, block by block, through the session's cache.
    Remote(Arc<RemoteFile>),
}

/// A file's bytes, given to Multara: what it reads them through, and the
/// error of the last read that failed, which is the store's error.
struct Source {
    bytes: Bytes,
    name: String,
    failure: Mutex<Option<Error>>,
}

impl Source {
    fn len(&self) -> u64 {
        match &self.bytes {
            Bytes::Local(mapped) => mapped.len(),
            Bytes::Remote(file) => file.len(),
        }
    }

    /// `len` bytes from `offset` of the file, as a dataset of its own.
    fn region(&self, offset: u64, len: u64, path: &str) -> Result<Data> {
        let end = offset.checked_add(len).ok_or_else(|| self.outside(offset, len, path))?;
        let data = match &self.bytes {
            Bytes::Local(mapped) => mapped.slice(offset..end),
            Bytes::Remote(file) => Data::remote_range(file.clone(), offset..end),
        };
        data.map_err(|_| self.outside(offset, len, path))
    }

    fn outside(&self, offset: u64, len: u64, path: &str) -> Error {
        Error::format(format!("{}: '{path}' has data at bytes {offset}..+{len} of a file of {} bytes (truncated?)", self.name, self.len()))
    }

    /// The elements of a dataset that was never written: zeros, its fill
    /// value; no more of them than the file has bytes, as a store's datasets
    /// are written.
    fn zeros(&self, len: u64, path: &str) -> Result<Data> {
        if len == 0 {
            return Ok(Data::empty());
        }
        if len > self.len() {
            return Err(Error::format(format!(
                "{}: '{path}' was never written, and its {len} bytes are more than the file has (damaged file)",
                self.name
            )));
        }
        Ok(Data::from_vec(vec![0; len as usize]))
    }

    /// Multara's error as this crate's: a read that failed is the store's own error.
    fn error(&self, e: multara_core::Error) -> Error {
        if e.kind() == ErrorKind::Io
            && let Some(failure) = self.failure.lock().expect("not poisoned").take()
        {
            return failure;
        }
        let message = format!("{}: {}", self.name, e.message());
        match e.kind() {
            ErrorKind::Io => Error::Io(std::io::Error::other(message)),
            ErrorKind::Unsupported => Error::unsupported(message),
            ErrorKind::InvalidArgument | ErrorKind::OutOfBounds => Error::invalid(message),
            _ => Error::format(message),
        }
    }
}

impl ReadAt for Source {
    fn len(&self) -> u64 {
        Source::len(self)
    }

    fn read_exact_at(&self, buf: &mut [u8], offset: u64) -> std::io::Result<()> {
        if let Some(bytes) = self.bytes_at(offset, buf.len()) {
            buf.copy_from_slice(bytes);
            return Ok(());
        }
        let end = offset.checked_add(buf.len() as u64).filter(|&end| end <= self.len());
        let (Some(end), Bytes::Remote(file)) = (end, &self.bytes) else {
            return Err(std::io::ErrorKind::UnexpectedEof.into());
        };
        match file.read(offset, end) {
            Ok(bytes) => {
                buf.copy_from_slice(&bytes);
                Ok(())
            }
            Err(e) => {
                let message = e.to_string();
                *self.failure.lock().expect("not poisoned") = Some(e);
                Err(std::io::Error::other(message))
            }
        }
    }

    fn bytes_at(&self, offset: u64, len: usize) -> Option<&[u8]> {
        let Bytes::Local(mapped) = &self.bytes else {
            return None;
        };
        let start = usize::try_from(offset).ok()?;
        mapped.bytes().get(start..start.checked_add(len)?)
    }
}

/// What a typed array of an HDF5 file needs of Multara: the filters of its
/// chunks undone, and the strings its elements name found in the global heap.
pub(crate) struct Elements {
    source: Arc<Source>,
    dataset: Dataset,
    /// Each chunk of rows, where it is stored; `None` for one that is not.
    chunks: Vec<Option<Chunk>>,
    /// The bytes of the numbers whose byte order is the machine's after decoding.
    unit: usize,
}

impl Elements {
    /// Chunk `c`, whose stored bytes are `stored`, decoded: its elements, little-endian.
    pub(crate) fn decode(&self, c: usize, stored: &[u8], what: &str) -> Result<Vec<u8>> {
        let chunk = self.chunks.get(c).and_then(Option::as_ref);
        let chunk = chunk.ok_or_else(|| Error::format(format!("'{what}' has no chunk {c}")))?;
        let mut elements = self.dataset.decode_chunk(chunk, stored).map_err(|e| self.source.error(e))?;
        // Multara gives numbers in the machine's byte order; a typed array's are little-endian.
        ByteOrder::Little.to_native_in_place(&mut elements, self.unit);
        Ok(elements)
    }

    /// The strings that the variable-length elements `ids` name.
    pub(crate) fn strings(&self, ids: &[u8], what: &str) -> Result<Vec<String>> {
        let size = self.dataset.element_size().max(1);
        (ids.chunks_exact(size))
            .map(|id| {
                let bytes = self.dataset.variable_bytes(id).map_err(|e| self.source.error(e))?;
                String::from_utf8(bytes).map_err(|_| Error::format(format!("{what}: a string that is not UTF-8")))
            })
            .collect()
    }
}

/// Reads the tree of the HDF5 file `mapped`: its root group and, below it,
/// the `.BG` group with everything in it. `name` is the file's, for messages.
pub fn read_tree(mapped: Mapped, name: &str) -> Result<Group> {
    read_from(Bytes::Local(mapped), name)
}

/// Reads the tree of the HDF5 file `file`, read over HTTP: its metadata by
/// the blocks it lies in, each dataset a range read as it is used.
pub fn read_tree_remote(file: Arc<RemoteFile>, name: &str) -> Result<Group> {
    read_from(Bytes::Remote(file), name)
}

fn read_from(bytes: Bytes, name: &str) -> Result<Group> {
    let source = Arc::new(Source { bytes, name: name.to_owned(), failure: Mutex::new(None) });
    let file = Hdf5File::open(source.clone(), &OpenOptions::default()).map_err(|e| source.error(e))?;
    let mut reader = Reader { source, seen: HashSet::new() };
    let root = file.root().map_err(|e| reader.source.error(e))?;
    let attrs = reader.attrs(&root.attributes().map_err(|e| reader.source.error(e))?)?;
    let mut tree = Group { path: "/".into(), attrs, ..Group::default() };
    if let Some(Link::Hard(address)) = root.links().get(STORE_GROUP) {
        reader.seen.insert(*address);
        match root.object(STORE_GROUP).map_err(|e| reader.source.error(e))? {
            Object::Group(g) => {
                let store = reader.group(&g, &format!("/{STORE_GROUP}"), 1)?;
                tree.groups.insert(STORE_GROUP.to_owned(), store);
            }
            _ => {
                return Err(Error::format(format!("{name}: '/{STORE_GROUP}' must be a group (SPECIFICATIONS.md §4); found a dataset")));
            }
        }
    }
    Ok(tree)
}

struct Reader {
    source: Arc<Source>,
    /// The groups read so far, by the address of their headers: one linked twice is a cycle.
    seen: HashSet<u64>,
}

impl Reader {
    fn group(&mut self, g: &H5Group, path: &str, depth: usize) -> Result<Group> {
        let name = self.source.name.clone();
        if depth > MAX_DEPTH {
            return Err(Error::format(format!("{name}: groups nested deeper than {MAX_DEPTH} at '{path}' (a cycle?)")));
        }
        let attrs = self.attrs(&g.attributes().map_err(|e| self.source.error(e))?)?;
        let mut group = Group { path: path.to_owned(), attrs, ..Group::default() };
        for (child, link) in g.links() {
            // Soft and external links name nothing of this file's store.
            let Link::Hard(address) = link else {
                continue;
            };
            let child_path = format!("{path}/{child}");
            match g.object(child).map_err(|e| self.source.error(e))? {
                Object::Group(below) => {
                    if !self.seen.insert(*address) {
                        return Err(Error::format(format!("{name}: '{child_path}' is a group read before (a cycle?)")));
                    }
                    group.groups.insert(child.clone(), self.group(&below, &child_path, depth + 1)?);
                }
                Object::Dataset(dataset) => {
                    group.arrays.insert(child.clone(), self.array(&dataset, &child_path)?);
                }
                // A named datatype.
                _ => {}
            }
        }
        Ok(group)
    }

    fn attrs(&self, attributes: &[Attribute]) -> Result<Attrs> {
        let mut attrs = Attrs::new();
        for a in attributes {
            let values = a.values().map_err(|e| self.source.error(e))?;
            let datatype = a.datatype();
            let attr = match (&datatype.class, &values[..]) {
                (TypeClass::Integer(_), [Value::Int(v)]) => Attr::Int(*v),
                (TypeClass::Integer(_), [Value::UInt(v)]) => match i64::try_from(*v) {
                    Ok(v) => Attr::Int(v),
                    Err(_) => Attr::Other(format!("the unsigned value {v}, which no 64-bit signed integer holds")),
                },
                (TypeClass::String(_) | TypeClass::Variable { text: Some(_), .. }, [Value::Text(s)]) => Attr::Str(s.clone()),
                (_, [_]) => Attr::Other(datatype.to_string()),
                (_, values) => Attr::Other(format!("{} elements of {datatype}", values.len())),
            };
            attrs.insert(a.name().to_owned(), attr);
        }
        Ok(attrs)
    }

    fn array(&self, dataset: &Dataset, path: &str) -> Result<Array> {
        let attrs = self.attrs(&dataset.attributes().map_err(|e| self.source.error(e))?)?;
        let bytes = self.bytes(dataset, path)?;
        let typed = self.typed(dataset, path)?;
        Ok(Array { path: path.to_owned(), attrs, bytes, typed })
    }

    /// A dataset's bytes when it is in the byte profile (SPEC §3, items 1-3);
    /// else the message a reader of them gets. The outer error is a damaged file.
    fn bytes(&self, dataset: &Dataset, path: &str) -> Result<std::result::Result<Data, String>> {
        let kind = match dataset.storage() {
            StorageKind::Contiguous => None,
            StorageKind::Compact => Some("compact"),
            StorageKind::Chunked => Some("chunked"),
            StorageKind::External => Some("external"),
            _ => Some("virtual"),
        };
        if let Some(kind) = kind {
            return Ok(Err(format!(
                "Dataset '{path}' must use contiguous storage layout (SPECIFICATIONS.md §3, item 2); found a {kind} dataset"
            )));
        }
        if !dataset.filters().is_empty() {
            return Ok(Err(format!("Dataset '{path}' must not be filtered (SPECIFICATIONS.md §3, item 3)")));
        }
        let (datatype, shape) = (dataset.datatype(), dataset.shape());
        let bytes = matches!(datatype.class, TypeClass::Integer(_)) && datatype.size == 1;
        if !bytes || shape.len() != 1 {
            return Ok(Err(format!(
                "Dataset '{path}' must be a 1-dimensional array of 8-bit integers (SPECIFICATIONS.md §3, item 1); found {} dimensions of {datatype}",
                shape.len()
            )));
        }
        Ok(Ok(match dataset.location() {
            Location::Contiguous { offset, len } => self.source.region(offset, len, path)?,
            _ => self.source.zeros(shape[0], path)?,
        }))
    }

    /// The dataset as a typed array of `/.BG/arrays` (SPEC §7.6c), or why it is not one.
    fn typed(&self, dataset: &Dataset, path: &str) -> Result<std::result::Result<TypedArray, String>> {
        let datatype = dataset.datatype();
        let Some(ty) = element_type(datatype) else {
            return Ok(Err(format!("'{path}' holds {datatype}, no element type of a typed array")));
        };
        let unsupported = |what: String| Ok(Err(format!("'{path}' is a typed array {what}, which is not read")));
        if dataset.element_size() as u64 != ty.bytes() {
            return unsupported(format!("of elements of {} bytes", dataset.element_size()));
        }
        let shape = dataset.shape().to_vec();
        let size = ty.bytes();
        let elements = shape.iter().try_fold(1u64, |n, &d| n.checked_mul(d));
        let bytes = elements.and_then(|n| n.checked_mul(size));
        let bytes = bytes.ok_or_else(|| Error::format(format!("{}: '{path}' has more elements than can be", self.source.name)))?;
        let mut chunks = Vec::new();
        let storage = match dataset.location() {
            Location::Contiguous { offset, len } => Storage::Contiguous(self.source.region(offset, len, path)?),
            Location::Nowhere => Storage::Contiguous(self.source.zeros(bytes, path)?),
            Location::Chunked => {
                let chunk = dataset.chunk_shape().unwrap_or_default();
                if shape.is_empty() || chunk.len() != shape.len() || chunk[1..] != shape[1..] || chunk[0] == 0 {
                    return unsupported(format!("of chunk shape {chunk:?} for its shape {shape:?}"));
                }
                if let Some(why) = dataset.unsupported() {
                    return unsupported(why);
                }
                let rows = chunk[0];
                let count = shape[0].div_ceil(rows);
                // Each chunk stored has its place in an index of the file.
                if count > self.source.len() {
                    return Err(Error::format(format!(
                        "{}: '{path}' has {count} chunks, more than its file has bytes (damaged file)",
                        self.source.name
                    )));
                }
                let mut data = Vec::with_capacity(count as usize);
                for c in 0..count {
                    let mut coords = vec![0; shape.len()];
                    coords[0] = c;
                    let chunk = dataset.chunk(&coords).map_err(|e| self.source.error(e))?;
                    data.push(match &chunk {
                        Some(chunk) => Some(self.source.region(chunk.offset, chunk.len, path)?),
                        None => None,
                    });
                    chunks.push(chunk);
                }
                let codec = if dataset.filters().is_empty() { Codec::Raw } else { Codec::Hdf5 };
                Storage::Chunks { rows, chunks: data, codec }
            }
            Location::Compact => return unsupported("in compact layout".into()),
            _ => return unsupported("in virtual layout, or in other files".into()),
        };
        let decoded = matches!(&storage, Storage::Chunks { codec: Codec::Hdf5, .. });
        let elements = (ty == ElementType::Str || decoded).then(|| {
            let unit = if ty == ElementType::Str { 1 } else { size as usize };
            Arc::new(Elements { source: self.source.clone(), dataset: dataset.clone(), chunks, unit })
        });
        Ok(Ok(TypedArray::new(path.to_owned(), ty, shape, None, storage, elements)))
    }
}

/// The element type of a typed array that elements of `datatype` are, if any.
fn element_type(datatype: &Datatype) -> Option<ElementType> {
    let little = |order: ByteOrder| order == ByteOrder::Little;
    Some(match &datatype.class {
        TypeClass::Float(t) if little(t.order) && datatype.sample().is_some() => match datatype.size {
            8 => ElementType::F64,
            4 => ElementType::F32,
            _ => return None,
        },
        TypeClass::Integer(t) if little(t.order) && datatype.sample().is_some_and(|(_, bits)| u32::from(bits) == datatype.size * 8) => {
            match (datatype.size, t.signed) {
                (8, true) => ElementType::I64,
                (4, true) => ElementType::I32,
                (2, false) => ElementType::U16,
                _ => return None,
            }
        }
        TypeClass::Enum { base, .. } if matches!(base.class, TypeClass::Integer(_)) && base.size == 1 => ElementType::Bool,
        TypeClass::Variable { text: Some(_), .. } => ElementType::Str,
        _ => return None,
    })
}
