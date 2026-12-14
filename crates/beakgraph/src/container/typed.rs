//! Typed N-D arrays: the arrays of `/.BG/arrays` (SPEC §7.6c), the only
//! arrays of a store whose element type a reader honours.
//!
//! A typed array has an element type, a shape whose first dimension is its
//! rows, and its values, row-major and little-endian in both containers. It
//! is written a whole number of rows at a time ([`crate::container::StoreWriter::typed_array`])
//! and read a box of rows at a time ([`TypedArray::rows`]). Each container
//! lays it out its own way, as the reference's library does: in HDF5
//! contiguous, or chunked by rows and filtered by shuffle and deflate, its
//! strings variable-length in the global heap; in Zarr chunked by rows with
//! the `bytes` codec, or sharded by rows with zstd inside, its strings by the
//! `vlen-utf8` codec.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use super::write::AttrValue;
use crate::io::Data;
use crate::{Error, Result};

/// The element type of a typed array.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ElementType {
    /// IEEE 754 binary64.
    F64,
    /// IEEE 754 binary32.
    F32,
    /// A signed 64-bit integer.
    I64,
    /// A signed 32-bit integer.
    I32,
    /// A boolean: one byte, 0 or 1 (in HDF5 the enumeration `{FALSE = 0, TRUE = 1}` over int8).
    Bool,
    /// An unsigned 16-bit integer.
    U16,
    /// A variable-length UTF-8 string.
    Str,
}

impl ElementType {
    /// The bytes of one element as the container stores it; for a string,
    /// what HDF5 stores in its place (a variable-length id), which is also
    /// what the writers size chunks by.
    pub fn bytes(self) -> u64 {
        match self {
            ElementType::F64 | ElementType::I64 => 8,
            ElementType::F32 | ElementType::I32 => 4,
            ElementType::Bool => 1,
            ElementType::U16 => 2,
            ElementType::Str => 16,
        }
    }

    /// Zarr's name for it (`data_type`).
    pub fn zarr_name(self) -> &'static str {
        match self {
            ElementType::F64 => "float64",
            ElementType::F32 => "float32",
            ElementType::I64 => "int64",
            ElementType::I32 => "int32",
            ElementType::Bool => "bool",
            ElementType::U16 => "uint16",
            ElementType::Str => "string",
        }
    }

    /// The type Zarr's `data_type` names, if it is one of these.
    pub fn of_zarr(name: &str) -> Option<ElementType> {
        Some(match name {
            "float64" => ElementType::F64,
            "float32" => ElementType::F32,
            "int64" => ElementType::I64,
            "int32" => ElementType::I32,
            "bool" => ElementType::Bool,
            "uint16" => ElementType::U16,
            "string" => ElementType::Str,
            _ => return None,
        })
    }
}

/// The values of a typed array, or of some of its rows, row-major.
#[derive(Clone, Debug, PartialEq)]
pub enum TypedValues {
    /// `float64` values.
    F64(Vec<f64>),
    /// `float32` values.
    F32(Vec<f32>),
    /// `int64` values.
    I64(Vec<i64>),
    /// `int32` values.
    I32(Vec<i32>),
    /// Booleans.
    Bool(Vec<bool>),
    /// `uint16` values.
    U16(Vec<u16>),
    /// Strings.
    Str(Vec<String>),
}

impl TypedValues {
    /// `n` elements of `ty`, each 0, false or `""`.
    pub fn zeros(ty: ElementType, n: usize) -> TypedValues {
        match ty {
            ElementType::F64 => TypedValues::F64(vec![0.0; n]),
            ElementType::F32 => TypedValues::F32(vec![0.0; n]),
            ElementType::I64 => TypedValues::I64(vec![0; n]),
            ElementType::I32 => TypedValues::I32(vec![0; n]),
            ElementType::Bool => TypedValues::Bool(vec![false; n]),
            ElementType::U16 => TypedValues::U16(vec![0; n]),
            ElementType::Str => TypedValues::Str(vec![String::new(); n]),
        }
    }

    /// Their element type.
    pub fn element_type(&self) -> ElementType {
        match self {
            TypedValues::F64(_) => ElementType::F64,
            TypedValues::F32(_) => ElementType::F32,
            TypedValues::I64(_) => ElementType::I64,
            TypedValues::I32(_) => ElementType::I32,
            TypedValues::Bool(_) => ElementType::Bool,
            TypedValues::U16(_) => ElementType::U16,
            TypedValues::Str(_) => ElementType::Str,
        }
    }

    /// How many elements.
    pub fn len(&self) -> usize {
        match self {
            TypedValues::F64(v) => v.len(),
            TypedValues::F32(v) => v.len(),
            TypedValues::I64(v) => v.len(),
            TypedValues::I32(v) => v.len(),
            TypedValues::Bool(v) => v.len(),
            TypedValues::U16(v) => v.len(),
            TypedValues::Str(v) => v.len(),
        }
    }

    /// Whether there are none.
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Elements `[from, to)`, a copy.
    pub fn slice(&self, from: usize, to: usize) -> TypedValues {
        match self {
            TypedValues::F64(v) => TypedValues::F64(v[from..to].to_vec()),
            TypedValues::F32(v) => TypedValues::F32(v[from..to].to_vec()),
            TypedValues::I64(v) => TypedValues::I64(v[from..to].to_vec()),
            TypedValues::I32(v) => TypedValues::I32(v[from..to].to_vec()),
            TypedValues::Bool(v) => TypedValues::Bool(v[from..to].to_vec()),
            TypedValues::U16(v) => TypedValues::U16(v[from..to].to_vec()),
            TypedValues::Str(v) => TypedValues::Str(v[from..to].to_vec()),
        }
    }

    /// Appends `other`'s elements, of the same type.
    pub(crate) fn extend(&mut self, other: &TypedValues) {
        match (self, other) {
            (TypedValues::F64(a), TypedValues::F64(b)) => a.extend_from_slice(b),
            (TypedValues::F32(a), TypedValues::F32(b)) => a.extend_from_slice(b),
            (TypedValues::I64(a), TypedValues::I64(b)) => a.extend_from_slice(b),
            (TypedValues::I32(a), TypedValues::I32(b)) => a.extend_from_slice(b),
            (TypedValues::Bool(a), TypedValues::Bool(b)) => a.extend_from_slice(b),
            (TypedValues::U16(a), TypedValues::U16(b)) => a.extend_from_slice(b),
            (TypedValues::Str(a), TypedValues::Str(b)) => a.extend_from_slice(b),
            _ => unreachable!("values of one type"),
        }
    }

    /// The elements as the containers store a fixed-size type: little-endian,
    /// a boolean one byte of 0 or 1. Strings have no such form.
    pub(crate) fn le_bytes(&self) -> Vec<u8> {
        match self {
            TypedValues::F64(v) => v.iter().flat_map(|x| x.to_le_bytes()).collect(),
            TypedValues::F32(v) => v.iter().flat_map(|x| x.to_le_bytes()).collect(),
            TypedValues::I64(v) => v.iter().flat_map(|x| x.to_le_bytes()).collect(),
            TypedValues::I32(v) => v.iter().flat_map(|x| x.to_le_bytes()).collect(),
            TypedValues::Bool(v) => v.iter().map(|&b| b as u8).collect(),
            TypedValues::U16(v) => v.iter().flat_map(|x| x.to_le_bytes()).collect(),
            TypedValues::Str(_) => unreachable!("strings are variable-length"),
        }
    }

    /// Values of `ty` from their little-endian bytes (a boolean any nonzero byte).
    pub(crate) fn from_le(ty: ElementType, b: &[u8]) -> TypedValues {
        fn words<const N: usize, T>(b: &[u8], f: impl Fn([u8; N]) -> T) -> Vec<T> {
            b.chunks_exact(N).map(|c| f(c.try_into().expect("N bytes"))).collect()
        }
        match ty {
            ElementType::F64 => TypedValues::F64(words(b, f64::from_le_bytes)),
            ElementType::F32 => TypedValues::F32(words(b, f32::from_le_bytes)),
            ElementType::I64 => TypedValues::I64(words(b, i64::from_le_bytes)),
            ElementType::I32 => TypedValues::I32(words(b, i32::from_le_bytes)),
            ElementType::Bool => TypedValues::Bool(b.iter().map(|&x| x != 0).collect()),
            ElementType::U16 => TypedValues::U16(words(b, u16::from_le_bytes)),
            ElementType::Str => unreachable!("strings are variable-length"),
        }
    }
}

/// What a typed array is, as a writer creates it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TypedSpec {
    /// Its element type.
    pub ty: ElementType,
    /// Its dimensions, rows first; every one after the first positive.
    pub shape: Vec<u64>,
    /// A name for each dimension, which Zarr keeps (`dimension_names`) and HDF5 has no place for.
    pub dims: Option<Vec<String>>,
    /// Its attributes, strings or integers.
    pub attrs: Vec<(String, AttrValue)>,
    /// Chunked by rows and compressed (shuffle and deflate in HDF5, sharding with zstd in Zarr), or raw.
    pub compress: bool,
}

impl TypedSpec {
    /// The elements of one row: the product of the dimensions after the first.
    pub fn row_elements(&self) -> u64 {
        self.shape[1..].iter().product()
    }

    /// The elements of the whole array.
    pub fn elements(&self) -> u64 {
        self.shape.iter().product()
    }

    /// The bytes of one row, as the writers size chunks by.
    pub(crate) fn row_bytes(&self) -> u64 {
        self.row_elements() * self.ty.bytes()
    }
}

/// CRC-32C (Castagnoli), which Zarr's `crc32c` codec appends to a shard's index.
pub(crate) fn crc32c(bytes: &[u8]) -> u32 {
    static TABLE: std::sync::OnceLock<[u32; 256]> = std::sync::OnceLock::new();
    let table = TABLE.get_or_init(|| {
        let mut t = [0u32; 256];
        for (i, slot) in t.iter_mut().enumerate() {
            let mut c = i as u32;
            for _ in 0..8 {
                c = if c & 1 != 0 { 0x82F6_3B78 ^ (c >> 1) } else { c >> 1 };
            }
            *slot = c;
        }
        t
    });
    !bytes.iter().fold(!0u32, |c, &b| table[((c ^ b as u32) & 0xFF) as usize] ^ (c >> 8))
}

/// HDF5's shuffle filter: the first byte of every element, then the second, and so
/// on; bytes past the last whole element stay where they are.
pub(crate) fn shuffle(b: &[u8], size: usize) -> Vec<u8> {
    if size <= 1 || b.len() < size {
        return b.to_vec();
    }
    let n = b.len() / size;
    let mut out = vec![0u8; b.len()];
    for (i, element) in b[..n * size].chunks_exact(size).enumerate() {
        for (j, &byte) in element.iter().enumerate() {
            out[j * n + i] = byte;
        }
    }
    out[n * size..].copy_from_slice(&b[n * size..]);
    out
}

/// The inverse of [`shuffle`].
pub(crate) fn unshuffle(b: &[u8], size: usize) -> Vec<u8> {
    if size <= 1 || b.len() < size {
        return b.to_vec();
    }
    let n = b.len() / size;
    let mut out = vec![0u8; b.len()];
    for i in 0..n {
        for j in 0..size {
            out[i * size + j] = b[j * n + i];
        }
    }
    out[n * size..].copy_from_slice(&b[n * size..]);
    out
}

/// A zlib stream of `b`, at deflate level 6, as HDF5's deflate filter stores a chunk.
pub(crate) fn deflate(b: &[u8]) -> Vec<u8> {
    use std::io::Write;
    let mut e = flate2::write::ZlibEncoder::new(Vec::with_capacity(b.len() / 2 + 64), flate2::Compression::new(6));
    e.write_all(b).expect("writing to memory");
    e.finish().expect("writing to memory")
}

fn inflate(b: &[u8], expect: usize, what: &str) -> Result<Vec<u8>> {
    use std::io::Read;
    let mut out = Vec::with_capacity(expect);
    flate2::read::ZlibDecoder::new(b)
        .take(expect as u64 + 1)
        .read_to_end(&mut out)
        .map_err(|e| Error::format(format!("{what}: a chunk does not inflate: {e}")))?;
    Ok(out)
}

fn unzstd(b: &[u8], what: &str) -> Result<Vec<u8>> {
    use std::io::Read;
    let mut out = Vec::new();
    ruzstd::decoding::StreamingDecoder::new(b)
        .map_err(|e| Error::format(format!("{what}: a chunk is not a zstd frame: {e}")))?
        .read_to_end(&mut out)
        .map_err(|e| Error::format(format!("{what}: a chunk does not decompress: {e}")))?;
    Ok(out)
}

/// Strings as Zarr's `vlen-utf8` codec stores them: their count, then each one's
/// byte length and bytes, the numbers little-endian 32-bit.
pub(crate) fn vlen_utf8(strings: &[String]) -> Vec<u8> {
    let mut out = Vec::with_capacity(4 + strings.iter().map(|s| 4 + s.len()).sum::<usize>());
    out.extend_from_slice(&(strings.len() as u32).to_le_bytes());
    for s in strings {
        out.extend_from_slice(&(s.len() as u32).to_le_bytes());
        out.extend_from_slice(s.as_bytes());
    }
    out
}

fn un_vlen_utf8(b: &[u8], what: &str) -> Result<Vec<String>> {
    let bad = || Error::format(format!("{what}: a vlen-utf8 chunk is damaged"));
    let word =
        |at: usize| -> Result<usize> { Ok(u32::from_le_bytes(b.get(at..at + 4).ok_or_else(bad)?.try_into().expect("4 bytes")) as usize) };
    let n = word(0)?;
    let mut out = Vec::with_capacity(n.min(b.len()));
    let mut at = 4;
    for _ in 0..n {
        let len = word(at)?;
        let s = b.get(at + 4..at + 4 + len).ok_or_else(bad)?;
        out.push(String::from_utf8(s.to_vec()).map_err(|_| bad())?);
        at += 4 + len;
    }
    Ok(out)
}

/// How the stored bytes of a chunk become its elements.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Codec {
    /// The elements as they are.
    Raw,
    /// HDF5's filters: shuffle (of the element's bytes) and deflate, either or both.
    Hdf5 { shuffle: bool, deflate: bool },
    /// Zarr's `bytes`, then `zstd`.
    Zstd,
    /// Zarr's `vlen-utf8`, perhaps followed by `zstd`.
    VlenUtf8 { zstd: bool },
}

/// Where a typed array's elements are.
#[derive(Clone)]
pub(crate) enum Storage {
    /// In one piece, uncompressed (HDF5 contiguous): for strings, HDF5's variable-length ids.
    Contiguous(Data),
    /// In chunks of `rows` rows each (the last may reach past the array), each
    /// stored or (`None`) all fill: 0, false or `""`.
    Chunks { rows: u64, chunks: Vec<Option<Data>>, codec: Codec },
}

/// A collection's objects: by index, where each one's bytes are and how many.
type Objects = HashMap<u16, (u64, u64)>;

/// HDF5's global heap, where its variable-length strings are: the file's
/// bytes from its base address, and each collection's objects once found.
pub(crate) struct Heap {
    pub(crate) file: Data,
    collections: Mutex<HashMap<u64, Arc<Objects>>>,
}

impl Heap {
    pub(crate) fn new(file: Data) -> Heap {
        Heap { file, collections: Mutex::new(HashMap::new()) }
    }

    /// Object `index` of the collection at `addr`.
    fn object(&self, addr: u64, index: u32, what: &str) -> Result<String> {
        if addr == 0 || addr == u64::MAX || index == 0 {
            return Ok(String::new());
        }
        let bad = || Error::format(format!("{what}: no object {index} in the global heap collection at {addr}"));
        let objects = {
            let mut cache = self.collections.lock().expect("the heap's cache");
            match cache.get(&addr) {
                Some(o) => Arc::clone(o),
                None => {
                    let head = self.file.bytes(addr..(addr + 16).min(self.file.len()))?;
                    if head.len() < 16 || &head[..4] != b"GCOL" {
                        return Err(bad());
                    }
                    let size = u64::from_le_bytes(head[8..16].try_into().expect("8 bytes"));
                    let end = addr.checked_add(size).filter(|&e| e <= self.file.len()).ok_or_else(bad)?;
                    let all = self.file.bytes(addr..end)?;
                    let mut map = HashMap::new();
                    let mut at = 16usize;
                    while at + 16 <= all.len() {
                        let id = u16::from_le_bytes(all[at..at + 2].try_into().expect("2 bytes"));
                        let len = u64::from_le_bytes(all[at + 8..at + 16].try_into().expect("8 bytes"));
                        if id == 0 {
                            break;
                        }
                        map.insert(id, (addr + at as u64 + 16, len));
                        at += 16 + (len as usize).div_ceil(8) * 8;
                    }
                    let map = Arc::new(map);
                    cache.insert(addr, Arc::clone(&map));
                    map
                }
            }
        };
        let &(start, len) = objects.get(&(index as u16)).ok_or_else(bad)?;
        let bytes = self.file.bytes(start..start + len)?;
        String::from_utf8(bytes.into_owned()).map_err(|_| Error::format(format!("{what}: a string that is not UTF-8")))
    }

    /// The strings HDF5's variable-length ids `ids` name.
    fn strings(&self, ids: &[u8], what: &str) -> Result<Vec<String>> {
        ids.chunks_exact(16)
            .map(|id| {
                let addr = u64::from_le_bytes(id[4..12].try_into().expect("8 bytes"));
                let index = u32::from_le_bytes(id[12..16].try_into().expect("4 bytes"));
                self.object(addr, index, what)
            })
            .collect()
    }
}

/// A chunk decoded: its elements as stored bytes (fixed-size elements, or HDF5's ids), or its strings.
enum Decoded {
    Bytes(Vec<u8>),
    Strings(Vec<String>),
}

/// A typed array of a store, as a reader finds it: read a box of rows at a time.
pub struct TypedArray {
    pub(crate) path: String,
    pub(crate) ty: ElementType,
    pub(crate) shape: Vec<u64>,
    pub(crate) dims: Option<Vec<String>>,
    pub(crate) storage: Storage,
    /// For HDF5's strings, the heap their ids point into.
    pub(crate) heap: Option<Arc<Heap>>,
    /// The chunk decoded last: rows are mostly read in order.
    last: Mutex<Option<(usize, Arc<Decoded>)>>,
}

impl Clone for TypedArray {
    /// Another reader of the same array, with a cache of its own.
    fn clone(&self) -> Self {
        TypedArray::new(self.path.clone(), self.ty, self.shape.clone(), self.dims.clone(), self.storage.clone(), self.heap.clone())
    }
}

impl std::fmt::Debug for TypedArray {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "TypedArray[{} {:?} {:?}]", self.path, self.ty, self.shape)
    }
}

impl TypedArray {
    pub(crate) fn new(
        path: String,
        ty: ElementType,
        shape: Vec<u64>,
        dims: Option<Vec<String>>,
        storage: Storage,
        heap: Option<Arc<Heap>>,
    ) -> TypedArray {
        TypedArray { path, ty, shape, dims, storage, heap, last: Mutex::new(None) }
    }

    /// Its element type.
    pub fn element_type(&self) -> ElementType {
        self.ty
    }

    /// Its dimensions, rows first.
    pub fn shape(&self) -> &[u64] {
        &self.shape
    }

    /// Its dimensions' names, where the container keeps them (Zarr).
    pub fn dimension_names(&self) -> Option<&[String]> {
        self.dims.as_deref()
    }

    /// Whether it is stored compressed: chunked and filtered in HDF5, sharded in Zarr.
    pub fn compressed(&self) -> bool {
        matches!(&self.storage, Storage::Chunks { codec, .. } if *codec != Codec::Raw)
    }

    /// How many rows: its first dimension (1 for a scalar).
    pub fn rows_len(&self) -> u64 {
        self.shape.first().copied().unwrap_or(1)
    }

    /// The elements of one row.
    pub fn row_elements(&self) -> u64 {
        self.shape.get(1..).map(|s| s.iter().product()).unwrap_or(1)
    }

    /// Every value.
    pub fn values(&self) -> Result<TypedValues> {
        self.rows(0, self.rows_len())
    }

    /// The values of rows `[first, first + count)`.
    pub fn rows(&self, first: u64, count: u64) -> Result<TypedValues> {
        let end = first.checked_add(count).filter(|&e| e <= self.rows_len()).ok_or_else(|| {
            Error::invalid(format!("rows {first}..{} of '{}', which has {}", first.saturating_add(count), self.path, self.rows_len()))
        })?;
        let per = self.row_elements();
        let size = self.ty.bytes();
        match &self.storage {
            Storage::Contiguous(data) => {
                let bytes = data.bytes(first * per * size..end * per * size)?;
                self.convert(Decoded::Bytes(bytes.into_owned()))
            }
            Storage::Chunks { rows, .. } => {
                let mut out = TypedValues::zeros(self.ty, 0);
                let mut row = first;
                while row < end {
                    let c = (row / rows) as usize;
                    let within = row - c as u64 * rows;
                    let take = (rows - within).min(end - row);
                    let chunk = self.chunk(c)?;
                    let (from, to) = ((within * per) as usize, ((within + take) * per) as usize);
                    let part = match &*chunk {
                        Decoded::Bytes(b) => Decoded::Bytes(b[from * size as usize..to * size as usize].to_vec()),
                        Decoded::Strings(s) => Decoded::Strings(s[from..to].to_vec()),
                    };
                    out.extend(&self.convert(part)?);
                    row += take;
                }
                Ok(out)
            }
        }
    }

    fn convert(&self, d: Decoded) -> Result<TypedValues> {
        Ok(match d {
            Decoded::Strings(s) => TypedValues::Str(s),
            Decoded::Bytes(b) if self.ty == ElementType::Str => {
                let heap = self.heap.as_ref().ok_or_else(|| Error::format(format!("'{}': strings without a heap", self.path)))?;
                TypedValues::Str(heap.strings(&b, &self.path)?)
            }
            Decoded::Bytes(b) => TypedValues::from_le(self.ty, &b),
        })
    }

    /// Chunk `c`, decoded: the elements of its rows, as many as a whole chunk holds.
    fn chunk(&self, c: usize) -> Result<Arc<Decoded>> {
        if let Some((at, d)) = &*self.last.lock().expect("the chunk cache") {
            if *at == c {
                return Ok(Arc::clone(d));
            }
        }
        let Storage::Chunks { rows, chunks, codec } = &self.storage else { unreachable!("a chunked array") };
        let elements = (rows * self.row_elements()) as usize;
        let bytes = elements * self.ty.bytes() as usize;
        let what = &self.path;
        let decoded = match chunks.get(c).ok_or_else(|| Error::format(format!("'{what}' has no chunk {c}")))? {
            None if self.ty == ElementType::Str => Decoded::Strings(vec![String::new(); elements]),
            None => Decoded::Bytes(vec![0; bytes]),
            Some(stored) => {
                let stored = stored.bytes(0..stored.len())?;
                match *codec {
                    Codec::Raw => Decoded::Bytes(stored.into_owned()),
                    Codec::Hdf5 { shuffle, deflate } => {
                        let raw = if deflate { inflate(&stored, bytes, what)? } else { stored.into_owned() };
                        Decoded::Bytes(if shuffle { unshuffle(&raw, self.ty.bytes() as usize) } else { raw })
                    }
                    Codec::Zstd => Decoded::Bytes(unzstd(&stored, what)?),
                    Codec::VlenUtf8 { zstd } => {
                        let raw = if zstd { unzstd(&stored, what)? } else { stored.into_owned() };
                        Decoded::Strings(un_vlen_utf8(&raw, what)?)
                    }
                }
            }
        };
        let ok = match &decoded {
            Decoded::Bytes(b) => b.len() >= bytes,
            Decoded::Strings(s) => s.len() >= elements,
        };
        if !ok {
            return Err(Error::format(format!("'{what}': chunk {c} holds fewer elements than a chunk of {rows} rows")));
        }
        let decoded = Arc::new(decoded);
        *self.last.lock().expect("the chunk cache") = Some((c, Arc::clone(&decoded)));
        Ok(decoded)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn crc32c_is_castagnoli() {
        // RFC 3720, B.4: 32 bytes of zeros.
        assert_eq!(crc32c(&[0u8; 32]), 0x8A91_36AA);
        assert_eq!(crc32c(b"123456789"), 0xE306_9283);
    }

    #[test]
    fn shuffle_is_undone() {
        let b: Vec<u8> = (0..23).collect();
        for size in [1, 2, 4, 8] {
            assert_eq!(unshuffle(&shuffle(&b, size), size), b);
        }
        assert_eq!(shuffle(&[1, 2, 3, 4], 2), [1, 3, 2, 4]);
    }

    #[test]
    fn vlen_utf8_round_trips() {
        let s = vec!["a".to_owned(), String::new(), "ü".to_owned()];
        assert_eq!(un_vlen_utf8(&vlen_utf8(&s), "t").unwrap(), s);
    }
}
