//! The bytes of one dataset, wherever they lie.
//!
//! A dataset is an opaque byte region (SPEC §3, item 1). In an HDF5 file it is
//! one contiguous range of the file; in a Zarr store it is one chunk file, or
//! several equal chunks for an array past 2^30 bytes (SPEC §3a, item 3).
//! [`Data`] is a cheap handle on either: the readers above it take values out
//! by offset and never learn which they have.

use std::borrow::Cow;
use std::fs::File;
use std::ops::Range;
use std::path::Path;
use std::sync::Arc;

use crate::remote::RemoteFile;
use crate::{Error, Result};

/// What keeps a contiguous region's memory alive.
enum Owner {
    Mmap(memmap2::Mmap),
    Vec(Vec<u8>),
}

impl Owner {
    fn bytes(&self) -> &[u8] {
        match self {
            Owner::Mmap(m) => m,
            Owner::Vec(v) => v,
        }
    }
}

/// A file mapped into memory, shared by the datasets that are ranges of it.
#[derive(Clone)]
pub struct Mapped(Arc<Owner>);

impl Mapped {
    /// Maps the whole of `path`, read-only.
    ///
    /// The mapping stays valid only while no one truncates or rewrites the
    /// file: a store is immutable once published (writers build beside the
    /// destination and move the finished store into place), which is what
    /// makes this sound in practice.
    pub fn open(path: &Path) -> Result<Self> {
        let file = File::open(path).map_err(|e| io_at(path, e))?;
        let len = file.metadata().map_err(|e| io_at(path, e))?.len();
        if len == 0 {
            // Mapping a file of length 0 fails on some platforms.
            return Ok(Mapped(Arc::new(Owner::Vec(Vec::new()))));
        }
        // SAFETY: the mapping is read-only, and the store it belongs to is
        // immutable by contract (see above). Nothing here hands out `&mut`.
        #[allow(unsafe_code)]
        let map = unsafe { memmap2::Mmap::map(&file) }.map_err(|e| io_at(path, e))?;
        Ok(Mapped(Arc::new(Owner::Mmap(map))))
    }

    /// Wraps bytes already in memory.
    pub fn from_vec(bytes: Vec<u8>) -> Self {
        Mapped(Arc::new(Owner::Vec(bytes)))
    }

    /// How many bytes the file holds.
    pub fn len(&self) -> u64 {
        self.0.bytes().len() as u64
    }

    /// Whether the file is empty.
    pub fn is_empty(&self) -> bool {
        self.0.bytes().is_empty()
    }

    /// All of it.
    pub fn bytes(&self) -> &[u8] {
        self.0.bytes()
    }

    /// The whole file as a [`Data`].
    pub fn data(&self) -> Data {
        self.slice(0..self.len()).expect("the whole range is in range")
    }

    /// `range` of the file as a [`Data`]; an error if it runs past the end.
    pub fn slice(&self, range: Range<u64>) -> Result<Data> {
        let all = self.0.bytes();
        if range.start > range.end || range.end > all.len() as u64 {
            return Err(Error::format(format!(
                "bytes {}..{} lie outside a file of {} bytes (truncated?)",
                range.start,
                range.end,
                all.len()
            )));
        }
        let part = &all[range.start as usize..range.end as usize];
        Ok(Data(Repr::Contiguous(Contiguous { start: range.start as usize, len: part.len(), owner: self.0.clone() })))
    }
}

fn io_at(path: &Path, e: std::io::Error) -> Error {
    Error::Io(std::io::Error::new(e.kind(), format!("{}: {e}", path.display())))
}

/// One contiguous region of the memory its owner keeps alive.
#[derive(Clone)]
struct Contiguous {
    start: usize,
    len: usize,
    owner: Arc<Owner>,
}

impl Contiguous {
    #[inline]
    fn bytes(&self) -> &[u8] {
        &self.owner.bytes()[self.start..self.start + self.len]
    }
}

/// Several equal chunks read as one region (a Zarr array of more than one chunk).
struct Chunked {
    /// Each chunk: in memory, or remote.
    chunks: Vec<Data>,
    /// Bytes per chunk; every chunk but the last holds exactly this many bytes of the array.
    chunk_len: u64,
    len: u64,
}

/// A region of an object read over HTTP, fetched block by block as it is read.
#[derive(Clone)]
struct Remote {
    file: Arc<RemoteFile>,
    start: u64,
    len: u64,
}

#[derive(Clone)]
enum Repr {
    Contiguous(Contiguous),
    Chunked(Arc<Chunked>),
    Remote(Remote),
}

/// The bytes of one dataset. Cheap to clone.
#[derive(Clone)]
pub struct Data(Repr);

impl Data {
    /// A dataset held in memory.
    pub fn from_vec(bytes: Vec<u8>) -> Self {
        Mapped::from_vec(bytes).data()
    }

    /// A dataset of no bytes.
    pub fn empty() -> Self {
        Data::from_vec(Vec::new())
    }

    /// The whole of an object read over HTTP.
    pub fn remote(file: Arc<RemoteFile>) -> Self {
        let len = file.len();
        Data(Repr::Remote(Remote { file, start: 0, len }))
    }

    /// `range` of an object read over HTTP.
    pub(crate) fn remote_range(file: Arc<RemoteFile>, range: Range<u64>) -> Result<Self> {
        if range.start > range.end || range.end > file.len() {
            return Err(Error::format(format!(
                "bytes {}..{} lie outside {} of {} bytes (truncated?)",
                range.start,
                range.end,
                file.display(),
                file.len()
            )));
        }
        Ok(Data(Repr::Remote(Remote { file, start: range.start, len: range.end - range.start })))
    }

    /// One dataset out of `chunks`, each holding `chunk_len` bytes of it (the
    /// last possibly padded beyond the dataset's end, which is not read),
    /// `len` bytes in all.
    pub fn from_chunks(chunks: Vec<Data>, chunk_len: u64, len: u64) -> Result<Self> {
        if chunks.len() == 1 {
            let only = chunks.into_iter().next().expect("one chunk");
            if only.len() < len {
                return Err(Error::format(format!("a chunk of {} bytes cannot hold an array of {len}", only.len())));
            }
            return only.slice(0..len);
        }
        if chunk_len == 0 && len > 0 {
            return Err(Error::format("an array of chunks of 0 bytes"));
        }
        for (i, c) in chunks.iter().enumerate() {
            if matches!(c.0, Repr::Chunked(_)) {
                return Err(Error::format("a chunk must be one region"));
            }
            let start = i as u64 * chunk_len;
            let need = chunk_len.min(len.saturating_sub(start));
            if c.len() < need {
                return Err(Error::format(format!("chunk {i} holds {} bytes where the array needs {need}", c.len())));
            }
        }
        let held = (chunks.len() as u64).saturating_mul(chunk_len);
        if held < len {
            return Err(Error::format(format!("{} chunks of {chunk_len} bytes cannot hold an array of {len}", chunks.len())));
        }
        Ok(Data(Repr::Chunked(Arc::new(Chunked { chunks, chunk_len, len }))))
    }

    /// How many bytes the dataset holds.
    #[inline]
    pub fn len(&self) -> u64 {
        match &self.0 {
            Repr::Contiguous(c) => c.len as u64,
            Repr::Chunked(c) => c.len,
            Repr::Remote(r) => r.len,
        }
    }

    /// Whether the dataset holds no bytes.
    #[inline]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// The dataset as one slice, when it lies in one piece in memory.
    #[inline]
    pub fn as_slice(&self) -> Option<&[u8]> {
        match &self.0 {
            Repr::Contiguous(c) => Some(c.bytes()),
            Repr::Chunked(_) | Repr::Remote(_) => None,
        }
    }

    /// The 64-bit big-endian word at byte `at`, the bytes past the dataset's
    /// end read as zeros. This is the read SPEC §5.1 decodes an entry with.
    #[inline]
    pub fn u64_be(&self, at: u64) -> u64 {
        match &self.0 {
            Repr::Contiguous(c) => {
                let b = c.bytes();
                let at = at as usize;
                if let Some(w) = b.get(at..at.wrapping_add(8)) {
                    u64::from_be_bytes(w.try_into().expect("8 bytes"))
                } else {
                    tail_word(b, at)
                }
            }
            Repr::Chunked(c) => {
                let i = (at / c.chunk_len) as usize;
                let off = at % c.chunk_len;
                if at + 8 <= c.len && off + 8 <= c.chunk_len {
                    c.chunks[i].u64_be(off)
                } else {
                    let mut w = [0u8; 8];
                    for (k, slot) in w.iter_mut().enumerate() {
                        let p = at + k as u64;
                        if p < c.len {
                            *slot = self.u8(p);
                        }
                    }
                    u64::from_be_bytes(w)
                }
            }
            Repr::Remote(r) => {
                let mut w = [0u8; 8];
                if at < r.len {
                    let n = (r.len - at).min(8) as usize;
                    r.file.fill(r.start + at, &mut w[..n]);
                }
                u64::from_be_bytes(w)
            }
        }
    }

    /// The byte at `at`. Panics past the end.
    #[inline]
    pub fn u8(&self, at: u64) -> u8 {
        match &self.0 {
            Repr::Contiguous(c) => c.bytes()[at as usize],
            Repr::Chunked(c) => {
                assert!(at < c.len, "byte {at} of a dataset of {}", c.len);
                c.chunks[(at / c.chunk_len) as usize].u8(at % c.chunk_len)
            }
            Repr::Remote(r) => {
                assert!(at < r.len, "byte {at} of a dataset of {}", r.len);
                r.file.byte(r.start + at)
            }
        }
    }

    /// `range` of the dataset: borrowed when it lies in one piece in memory, else copied.
    pub fn bytes(&self, range: Range<u64>) -> Result<Cow<'_, [u8]>> {
        self.check(&range)?;
        // At the end of the last of whole chunks no chunk holds it.
        if range.is_empty() {
            return Ok(Cow::Borrowed(&[]));
        }
        match &self.0 {
            Repr::Contiguous(c) => Ok(Cow::Borrowed(&c.bytes()[range.start as usize..range.end as usize])),
            Repr::Chunked(c) => {
                let first = (range.start / c.chunk_len) as usize;
                let last = ((range.end - 1) / c.chunk_len) as usize;
                if first == last {
                    let off = range.start % c.chunk_len;
                    let n = range.end - range.start;
                    return c.chunks[first].bytes(off..off + n);
                }
                let mut out = Vec::with_capacity((range.end - range.start) as usize);
                let mut at = range.start;
                while at < range.end {
                    let i = (at / c.chunk_len) as usize;
                    let off = at % c.chunk_len;
                    let n = (c.chunk_len - off).min(range.end - at);
                    out.extend_from_slice(&c.chunks[i].bytes(off..off + n)?);
                    at += n;
                }
                Ok(Cow::Owned(out))
            }
            Repr::Remote(r) => Ok(Cow::Owned(r.file.read(r.start + range.start, r.start + range.end)?)),
        }
    }

    /// A copy of the whole dataset. Only a remote read can fail here: it
    /// unwinds to the nearest [`crate::remote::caught`].
    pub fn to_vec(&self) -> Vec<u8> {
        match self.bytes(0..self.len()) {
            Ok(b) => b.into_owned(),
            Err(e) => crate::remote::fail(e),
        }
    }

    /// `range` of the dataset as a dataset of its own.
    pub fn slice(&self, range: Range<u64>) -> Result<Data> {
        self.check(&range)?;
        match &self.0 {
            Repr::Contiguous(c) => Ok(Data(Repr::Contiguous(Contiguous {
                start: c.start + range.start as usize,
                len: (range.end - range.start) as usize,
                owner: c.owner.clone(),
            }))),
            Repr::Chunked(_) => Ok(Data::from_vec(self.bytes(range)?.into_owned())),
            Repr::Remote(r) => {
                Ok(Data(Repr::Remote(Remote { file: r.file.clone(), start: r.start + range.start, len: range.end - range.start })))
            }
        }
    }

    fn check(&self, range: &Range<u64>) -> Result<()> {
        if range.start > range.end || range.end > self.len() {
            return Err(Error::format(format!("bytes {}..{} lie outside a dataset of {} bytes", range.start, range.end, self.len())));
        }
        Ok(())
    }
}

impl std::fmt::Debug for Data {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Data({} bytes)", self.len())
    }
}

/// The word at `at` of `b` when fewer than 8 bytes are left: the rest are zeros.
#[cold]
fn tail_word(b: &[u8], at: usize) -> u64 {
    let mut w = [0u8; 8];
    if at < b.len() {
        let n = b.len() - at;
        w[..n].copy_from_slice(&b[at..]);
    }
    u64::from_be_bytes(w)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn words_past_the_end_read_as_zeros() {
        let d = Data::from_vec(vec![1, 2, 3, 4, 5, 6, 7, 8, 9]);
        assert_eq!(d.u64_be(0), 0x0102030405060708);
        assert_eq!(d.u64_be(1), 0x0203040506070809);
        assert_eq!(d.u64_be(2), 0x0304050607080900);
        assert_eq!(d.u64_be(8), 0x0900000000000000);
        assert_eq!(d.u64_be(9), 0);
        assert_eq!(d.u64_be(100), 0);
    }

    #[test]
    fn chunks_read_as_one_region() {
        let all: Vec<u8> = (0..=22).collect();
        // Three chunks of 8 bytes, the last padded beyond the array's 23 bytes.
        let chunks = vec![
            Data::from_vec(all[0..8].to_vec()),
            Data::from_vec(all[8..16].to_vec()),
            Data::from_vec([&all[16..23], &[0xEE][..]].concat()),
        ];
        let d = Data::from_chunks(chunks, 8, 23).unwrap();
        let whole = Data::from_vec(all.clone());
        assert_eq!(d.len(), 23);
        assert!(d.as_slice().is_none());
        for at in 0..30 {
            assert_eq!(d.u64_be(at), whole.u64_be(at), "word at {at}");
        }
        for at in 0..23 {
            assert_eq!(d.u8(at), all[at as usize]);
        }
        assert_eq!(d.to_vec(), all);
        assert_eq!(&*d.bytes(6..18).unwrap(), &all[6..18]);
        assert_eq!(&*d.bytes(9..12).unwrap(), &all[9..12]);
        assert_eq!(d.slice(7..20).unwrap().to_vec(), &all[7..20]);
        assert!(d.bytes(20..24).is_err());
    }

    #[test]
    fn nothing_is_read_at_the_end_of_whole_chunks() {
        let whole = Data::from_chunks(vec![Data::from_vec(vec![1; 8]), Data::from_vec(vec![2; 8])], 8, 16).unwrap();
        for at in [0, 5, 8, 16] {
            assert!(whole.bytes(at..at).unwrap().is_empty(), "at {at}");
            assert_eq!(whole.slice(at..at).unwrap().len(), 0, "at {at}");
        }
        assert_eq!(&*whole.bytes(8..16).unwrap(), &[2; 8]);
        assert!(whole.bytes(17..17).is_err());
        assert!(Data::from_vec(vec![1; 8]).bytes(8..8).unwrap().is_empty());
    }

    #[test]
    fn one_chunk_is_cut_to_the_array() {
        let d = Data::from_chunks(vec![Data::from_vec(vec![7; 10])], 10, 6).unwrap();
        assert_eq!(d.len(), 6);
        assert!(d.as_slice().is_some());
    }
}
