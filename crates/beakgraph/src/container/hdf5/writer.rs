//! Writing the HDF5 container, as the reference's library (Falcon) lays a
//! store out: a version-3 superblock; the datasets' bytes first, each as it
//! is given; then a version-2 object header for every dataset and group, the
//! groups holding their links as link messages; the superblock completed last.
//!
//! The typed arrays of `/.BG/arrays` (SPEC §7.6c) are laid out as Falcon
//! lays them: contiguous, the block placed at the first rows' write; or
//! chunked by whole rows, each chunk shuffled and deflated and placed once
//! its rows are in, indexed by a fixed array written before the dataset's
//! header. Variable-length strings go to global-heap collections of about
//! 1 MiB, each placed when it fills, when a chunk that refers to it is
//! filtered, or when the file is completed.

use std::fs::File;
use std::io::{BufWriter, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

use super::checksum::lookup3;
use super::{SIGNATURE, UNDEFINED};
use crate::container::typed::{ElementType, TypedSpec, TypedValues, deflate, shuffle};
use crate::container::write::{AttrValue, Node, NodeKind, Sink, TypedPlace, publish_file, sibling};
use crate::{Error, Result};

/// Bytes of a version-2/3 superblock with 8-byte offsets and lengths.
const SUPERBLOCK_LEN: u64 = 48;

/// A global-heap collection is at least this large (HDF5's rule).
const HEAP_MIN: u64 = 4096;
/// A collection holds at most this many objects: their indices are 16-bit, 0 marking free space.
const HEAP_MAX_OBJECTS: usize = 0xFFFF;
/// A new collection is begun past this many bytes.
const HEAP_TARGET: u64 = 1 << 20;
/// The page bits of a fixed-array chunk index: pages of 1024 entries.
const FA_PAGE_BITS: u8 = 10;

/// The global heap being written: the collection being filled, and where each placed one is.
#[derive(Default)]
struct GlobalHeap {
    current: Vec<Vec<u8>>,
    current_bytes: u64,
    placed: Vec<u64>,
    /// File positions of ids' address fields waiting for the current collection.
    waiting: Vec<u64>,
}

/// Variable-length ids, and where in them an address waits for which collection.
type VlenIds = (Vec<u8>, Vec<(usize, usize)>);

/// The typed array being written.
struct OpenTyped {
    spec: TypedSpec,
    /// Contiguous: the block's address, once its first rows are written.
    address: u64,
    /// Chunked: the rows of a chunk, the chunk being filled, its ids waiting for
    /// a collection (offset, collection), its rows so far, and the chunks placed.
    chunk_rows: u64,
    pending: Vec<u8>,
    pending_ids: Vec<(usize, usize)>,
    pending_rows: u64,
    chunks: Vec<(u64, u64)>,
    rows: u64,
}

/// An HDF5 file being written beside its destination.
pub(crate) struct Hdf5Sink {
    dest: PathBuf,
    tmp: PathBuf,
    file: Option<BufWriter<File>>,
    /// Where the next byte is allocated: the file's end.
    pos: u64,
    /// Where the file's stream is: the end of the last write.
    cursor: u64,
    /// The furthest byte written.
    written: u64,
    heap: GlobalHeap,
    /// Addresses to fill in once the file's bytes are all written: (position, value).
    patches: Vec<(u64, u64)>,
    typed: Option<OpenTyped>,
}

impl Hdf5Sink {
    pub(crate) fn create(dest: &Path) -> Result<Self> {
        if dest.is_dir() {
            return Err(Error::invalid(format!("{} is a directory; an HDF5 store is one file", dest.display())));
        }
        let tmp = sibling(dest, ".tmp");
        let file =
            File::create(&tmp).map_err(|e| Error::Io(std::io::Error::new(e.kind(), format!("cannot write {}: {e}", tmp.display()))))?;
        let mut file = BufWriter::with_capacity(1 << 20, file);
        // The superblock's place; it is written when the file's end and root are known.
        file.write_all(&[0u8; SUPERBLOCK_LEN as usize])?;
        Ok(Hdf5Sink {
            dest: dest.to_owned(),
            tmp,
            file: Some(file),
            pos: SUPERBLOCK_LEN,
            cursor: SUPERBLOCK_LEN,
            written: SUPERBLOCK_LEN,
            heap: GlobalHeap::default(),
            patches: Vec::new(),
            typed: None,
        })
    }

    fn out(&mut self) -> &mut BufWriter<File> {
        self.file.as_mut().expect("the file is open until it is finished")
    }

    /// Reserves `size` bytes at the file's end, aligned to 8, and returns their address.
    fn allocate(&mut self, size: u64) -> u64 {
        let at = self.pos.div_ceil(8) * 8;
        self.pos = at + size;
        at
    }

    /// Writes `bytes` at `at`: where the stream is, as nearly every write is, or after a seek.
    fn write_at(&mut self, at: u64, bytes: &[u8]) -> Result<()> {
        if at != self.cursor {
            let to = at.min(self.written);
            self.out().seek(SeekFrom::Start(to))?;
            self.cursor = to;
        }
        if at > self.cursor {
            // The bytes between the end of what is written and `at`: zeros.
            let gap = (at - self.cursor) as usize;
            self.out().write_all(&vec![0u8; gap])?;
            self.cursor = at;
        }
        self.out().write_all(bytes)?;
        self.cursor = at + bytes.len() as u64;
        self.written = self.written.max(self.cursor);
        Ok(())
    }

    /// Writes `bytes` at the next aligned position and returns its address.
    fn append(&mut self, bytes: &[u8]) -> Result<u64> {
        let at = self.allocate(bytes.len() as u64);
        self.write_at(at, bytes)?;
        Ok(at)
    }

    /// Puts `object` in the global heap's current collection, which is placed
    /// first when it is full: its collection and its index there.
    fn heap_add(&mut self, object: Vec<u8>) -> Result<(usize, u32)> {
        let footprint = 16 + (object.len() as u64).div_ceil(8) * 8;
        if self.heap.current.len() == HEAP_MAX_OBJECTS
            || (!self.heap.current.is_empty() && self.heap.current_bytes + footprint > HEAP_TARGET)
        {
            self.seal()?;
        }
        self.heap.current.push(object);
        self.heap.current_bytes += footprint;
        Ok((self.heap.placed.len(), self.heap.current.len() as u32))
    }

    /// Places the current collection at the file's end.
    fn seal(&mut self) -> Result<()> {
        let objects = std::mem::take(&mut self.heap.current);
        let used: u64 = objects.iter().map(|o| 16 + (o.len() as u64).div_ceil(8) * 8).sum();
        let total = (16 + used + 16).max(HEAP_MIN);
        let mut b = Vec::with_capacity(total as usize);
        b.extend_from_slice(b"GCOL");
        b.extend_from_slice(&[1, 0, 0, 0]);
        b.extend_from_slice(&total.to_le_bytes());
        for (i, o) in objects.iter().enumerate() {
            b.extend_from_slice(&(i as u16 + 1).to_le_bytes());
            b.extend_from_slice(&1u16.to_le_bytes()); // reference count
            b.extend_from_slice(&[0; 4]);
            b.extend_from_slice(&(o.len() as u64).to_le_bytes());
            b.extend_from_slice(o);
            b.resize(b.len().div_ceil(8) * 8, 0);
        }
        // The free space that ends the collection: its own header and the bytes after it.
        b.extend_from_slice(&[0; 8]);
        b.extend_from_slice(&(total - 16 - used).to_le_bytes());
        b.resize(total as usize, 0);
        let at = self.append(&b)?;
        self.heap.placed.push(at);
        for p in std::mem::take(&mut self.heap.waiting) {
            self.patches.push((p, at));
        }
        self.heap.current_bytes = 0;
        Ok(())
    }

    /// The address of collection `c`, placing it first when it is the current one.
    fn heap_address(&mut self, c: usize) -> Result<u64> {
        if c == self.heap.placed.len() {
            self.seal()?;
        }
        Ok(self.heap.placed[c])
    }

    /// The variable-length ids of `strings`, each string put in the heap: the
    /// ids, and where in them an address waits for which collection.
    fn vlen_ids(&mut self, strings: &[String]) -> Result<VlenIds> {
        let mut ids = vec![0u8; strings.len() * 16];
        let mut waiting = Vec::new();
        for (i, s) in strings.iter().enumerate() {
            ids[i * 16..i * 16 + 4].copy_from_slice(&(s.len() as u32).to_le_bytes());
            if !s.is_empty() {
                let (c, index) = self.heap_add(s.as_bytes().to_vec())?;
                waiting.push((i * 16 + 4, c));
                ids[i * 16 + 12..i * 16 + 16].copy_from_slice(&index.to_le_bytes());
            }
        }
        Ok((ids, waiting))
    }

    /// Filters the chunk being filled (its ids' collections placed first) and places it.
    fn flush_chunk(&mut self) -> Result<()> {
        let mut t = self.typed.take().expect("a typed array is open");
        for &(at, c) in &t.pending_ids {
            let address = self.heap_address(c)?;
            t.pending[at..at + 8].copy_from_slice(&address.to_le_bytes());
        }
        let size = t.spec.ty.bytes() as usize;
        let shuffled = if t.spec.ty == ElementType::Str { std::mem::take(&mut t.pending) } else { shuffle(&t.pending, size) };
        let stored = deflate(&shuffled);
        let at = self.append(&stored)?;
        t.chunks.push((at, stored.len() as u64));
        t.pending = vec![0u8; (t.chunk_rows * t.spec.row_bytes()) as usize];
        t.pending_ids.clear();
        t.pending_rows = 0;
        self.typed = Some(t);
        Ok(())
    }

    /// Writes the fixed array that indexes `chunks` (filtered chunks: each
    /// one's address, stored size and filter mask), its data block then its
    /// header, and returns the header's address.
    fn fixed_array(&mut self, chunks: &[(u64, u64)], chunk_bytes: u64) -> Result<u64> {
        let cells = chunks.len() as u64;
        let log2 = 63 - chunk_bytes.max(1).leading_zeros() as u64;
        let width = (1 + (log2 + 8) / 8).min(8) as usize;
        let entry = 8 + width + 4;
        let page = 1u64 << FA_PAGE_BITS;
        let paged = cells > page;
        let pages = if paged { cells.div_ceil(page) } else { 0 };
        let bitmap = pages.div_ceil(8);
        let block_len = if paged { 6 + 8 + bitmap + 4 + cells * entry as u64 + 4 * pages } else { 6 + 8 + cells * entry as u64 + 4 };
        let block_at = self.pos.div_ceil(8) * 8;
        let header_at = (block_at + block_len).div_ceil(8) * 8;
        let mut b = Vec::with_capacity(block_len as usize);
        b.extend_from_slice(b"FADB");
        b.extend_from_slice(&[0, 1]); // version 0; client: filtered chunks
        b.extend_from_slice(&header_at.to_le_bytes());
        let put = |b: &mut Vec<u8>, &(address, size): &(u64, u64)| {
            b.extend_from_slice(&address.to_le_bytes());
            uvar(b, size, width);
            b.extend_from_slice(&0u32.to_le_bytes());
        };
        if !paged {
            chunks.iter().for_each(|c| put(&mut b, c));
            let sum = lookup3(&b, 0);
            b.extend_from_slice(&sum.to_le_bytes());
        } else {
            for i in 0..bitmap {
                let bits = (pages - 8 * i).min(8);
                b.push(((0xFFu32 << (8 - bits)) & 0xFF) as u8);
            }
            let sum = lookup3(&b, 0);
            b.extend_from_slice(&sum.to_le_bytes());
            for p in chunks.chunks(page as usize) {
                let start = b.len();
                p.iter().for_each(|c| put(&mut b, c));
                let sum = lookup3(&b[start..], 0);
                b.extend_from_slice(&sum.to_le_bytes());
            }
        }
        let at = self.append(&b)?;
        debug_assert_eq!(at, block_at);
        let mut h = Vec::with_capacity(32);
        h.extend_from_slice(b"FAHD");
        h.extend_from_slice(&[0, 1, entry as u8, FA_PAGE_BITS]);
        h.extend_from_slice(&cells.to_le_bytes());
        h.extend_from_slice(&block_at.to_le_bytes());
        let sum = lookup3(&h, 0);
        h.extend_from_slice(&sum.to_le_bytes());
        let at = self.append(&h)?;
        debug_assert_eq!(at, header_at);
        Ok(at)
    }
}

/// Rows of a chunk as the reference's writer chunks a compressed typed array:
/// whole rows, about 1 MiB a chunk.
pub(crate) fn row_chunk(spec: &TypedSpec) -> Vec<u64> {
    let mut chunk: Vec<u64> = spec.shape.iter().map(|&d| d.max(1)).collect();
    chunk[0] = (spec.shape[0].max(1)).min((1u64 << 20) / spec.row_bytes().max(1)).max(1);
    chunk
}

/// The datatype message of a typed array's element type, as Falcon encodes it.
fn element_datatype(ty: ElementType) -> Vec<u8> {
    let float = |size: u32, sign: u8, exp_loc: u8, exp_size: u8, mant_size: u8, bias: u32| {
        let mut d = vec![0x11, 0x20, sign, 0];
        d.extend_from_slice(&size.to_le_bytes());
        d.extend_from_slice(&0u16.to_le_bytes());
        d.extend_from_slice(&((size * 8) as u16).to_le_bytes());
        d.extend_from_slice(&[exp_loc, exp_size, 0, mant_size]);
        d.extend_from_slice(&bias.to_le_bytes());
        d
    };
    let fixed = |size: u32, signed: bool| {
        let mut d = integer_datatype(size).to_vec();
        if !signed {
            d[1] = 0;
        }
        d
    };
    match ty {
        ElementType::F64 => float(8, 63, 52, 11, 52, 1023),
        ElementType::F32 => float(4, 31, 23, 8, 23, 127),
        ElementType::I64 => fixed(8, true),
        ElementType::I32 => fixed(4, true),
        ElementType::U16 => fixed(2, false),
        ElementType::Bool => {
            // h5py's boolean: an enumeration (version 3) of two members over int8.
            let mut d = vec![0x38, 2, 0, 0];
            d.extend_from_slice(&1u32.to_le_bytes());
            d.extend_from_slice(&integer_datatype(1));
            d.extend_from_slice(b"FALSE\0TRUE\0");
            d.extend_from_slice(&[0, 1]);
            d
        }
        ElementType::Str => {
            // A variable-length string, null-terminated UTF-8, over unsigned bytes.
            let mut d = vec![0x19, 0x01, 0x01, 0];
            d.extend_from_slice(&16u32.to_le_bytes());
            d.extend_from_slice(&fixed(1, false));
            d
        }
    }
}

/// An unsigned integer of `width` bytes, little-endian.
fn uvar(out: &mut Vec<u8>, v: u64, width: usize) {
    out.extend_from_slice(&v.to_le_bytes()[..width]);
}

/// One header message: type, flags, body.
fn message(out: &mut Vec<u8>, kind: u8, flags: u8, body: &[u8]) {
    out.push(kind);
    out.extend_from_slice(&(body.len() as u16).to_le_bytes());
    out.push(flags);
    out.extend_from_slice(body);
}

/// The datatype message of a little-endian signed integer of `size` bytes.
fn integer_datatype(size: u32) -> [u8; 12] {
    let mut d = [0u8; 12];
    d[0] = 0x10; // version 1, class 0 (fixed-point)
    d[1] = 0x08; // little-endian, signed
    d[4..8].copy_from_slice(&size.to_le_bytes());
    d[10..12].copy_from_slice(&((size * 8) as u16).to_le_bytes());
    d
}

/// An attribute message (version 3) holding one scalar.
fn attribute(out: &mut Vec<u8>, name: &str, value: &AttrValue) {
    let (datatype, data): (Vec<u8>, Vec<u8>) = match value {
        AttrValue::I32(v) => (integer_datatype(4).to_vec(), v.to_le_bytes().to_vec()),
        AttrValue::I64(v) => (integer_datatype(8).to_vec(), v.to_le_bytes().to_vec()),
        AttrValue::Str(s) => {
            // As Falcon writes a string attribute: fixed-length, null-padded, as
            // long as the value (at least one byte), ASCII when it is, else UTF-8.
            let size = s.len().max(1);
            let mut d = [0u8; 8];
            d[0] = 0x13; // version 1, class 3 (string)
            d[1] = if s.is_ascii() { 0x01 } else { 0x11 }; // null-padded; the character set
            d[4..8].copy_from_slice(&(size as u32).to_le_bytes());
            let mut data = s.as_bytes().to_vec();
            data.resize(size, 0);
            (d.to_vec(), data)
        }
    };
    let mut body = Vec::with_capacity(32 + name.len() + data.len());
    body.push(3); // version
    body.push(0); // flags: nothing shared
    body.extend_from_slice(&(name.len() as u16 + 1).to_le_bytes());
    body.extend_from_slice(&(datatype.len() as u16).to_le_bytes());
    body.extend_from_slice(&4u16.to_le_bytes());
    body.push(if name.is_ascii() { 0 } else { 1 }); // the name's character set
    body.extend_from_slice(name.as_bytes());
    body.push(0);
    body.extend_from_slice(&datatype);
    body.extend_from_slice(&[2, 0, 0, 0]); // dataspace version 2, rank 0: a scalar
    body.extend_from_slice(&data);
    message(out, 0x0C, 0, &body);
}

/// A version-2 object header around `messages`, with its checksum.
fn object_header(messages: &[u8]) -> Vec<u8> {
    let mut h = Vec::with_capacity(messages.len() + 16);
    h.extend_from_slice(b"OHDR");
    h.push(2);
    // The flags' low two bits say how many bytes the size of chunk 0 takes.
    match messages.len() {
        n if n < 1 << 8 => {
            h.push(0);
            h.push(n as u8);
        }
        n if n < 1 << 16 => {
            h.push(1);
            h.extend_from_slice(&(n as u16).to_le_bytes());
        }
        n => {
            h.push(2);
            h.extend_from_slice(&(n as u32).to_le_bytes());
        }
    }
    h.extend_from_slice(messages);
    let sum = lookup3(&h, 0);
    h.extend_from_slice(&sum.to_le_bytes());
    h
}

impl Sink for Hdf5Sink {
    fn put_array(&mut self, _path: &str, bytes: &[u8]) -> Result<u64> {
        if bytes.is_empty() {
            // No storage: the layout message carries the undefined address.
            return Ok(UNDEFINED);
        }
        self.append(bytes)
    }

    fn put_array_file(&mut self, _path: &str, file: &Path, len: u64) -> Result<u64> {
        if len == 0 {
            let _ = std::fs::remove_file(file);
            return Ok(UNDEFINED);
        }
        let at = self.allocate(len);
        self.write_at(at, &[])?;
        let mut from = std::fs::File::open(file)?;
        let copied = std::io::copy(&mut (&mut from).take(len), self.out())?;
        if copied != len {
            return Err(Error::invalid(format!("{} holds {copied} bytes where {len} were written", file.display())));
        }
        self.cursor = at + len;
        self.written = self.written.max(self.cursor);
        drop(from);
        let _ = std::fs::remove_file(file);
        Ok(at)
    }

    fn typed_begin(&mut self, _path: &str, spec: &TypedSpec) -> Result<()> {
        let chunked = spec.compress && spec.elements() > 0;
        let chunk_rows = if chunked { row_chunk(spec)[0] } else { 0 };
        self.typed = Some(OpenTyped {
            spec: spec.clone(),
            address: UNDEFINED,
            chunk_rows,
            pending: vec![0u8; (chunk_rows * spec.row_bytes()) as usize],
            pending_ids: Vec::new(),
            pending_rows: 0,
            chunks: Vec::new(),
            rows: 0,
        });
        Ok(())
    }

    fn typed_append(&mut self, values: &TypedValues) -> Result<()> {
        if values.is_empty() {
            return Ok(());
        }
        // The values encoded first (strings into the heap), then written, as Falcon writes a box.
        let (bytes, ids) = match values {
            TypedValues::Str(strings) => self.vlen_ids(strings)?,
            other => (other.le_bytes(), Vec::new()),
        };
        let t = self.typed.as_mut().expect("a typed array is open");
        let row_bytes = t.spec.row_bytes() as usize;
        let rows = (bytes.len() / row_bytes) as u64;
        if t.chunk_rows == 0 {
            if t.address == UNDEFINED {
                let size = t.spec.elements() * t.spec.ty.bytes();
                let at = self.allocate(size);
                self.typed.as_mut().expect("open").address = at;
            }
            let t = self.typed.as_mut().expect("open");
            let at = t.address + t.rows * row_bytes as u64;
            t.rows += rows;
            self.write_at(at, &bytes)?;
            for (off, c) in ids {
                if c < self.heap.placed.len() {
                    let address = self.heap.placed[c];
                    self.patches.push((at + off as u64, address));
                } else {
                    self.heap.waiting.push(at + off as u64);
                }
            }
            return Ok(());
        }
        // Chunked: rows gather into the chunk being filled, which is placed once full (or the array ends).
        let mut row = 0usize;
        let mut ids = ids.into_iter().peekable();
        while row < rows as usize {
            let t = self.typed.as_mut().expect("open");
            let take = ((t.chunk_rows - t.pending_rows) as usize).min(rows as usize - row);
            let dst = t.pending_rows as usize * row_bytes;
            t.pending[dst..dst + take * row_bytes].copy_from_slice(&bytes[row * row_bytes..(row + take) * row_bytes]);
            while let Some(&(off, c)) = ids.peek() {
                if off >= (row + take) * row_bytes {
                    break;
                }
                t.pending_ids.push((dst + off - row * row_bytes, c));
                ids.next();
            }
            t.pending_rows += take as u64;
            t.rows += take as u64;
            row += take;
            if t.pending_rows == t.chunk_rows || t.rows == t.spec.shape[0] {
                self.flush_chunk()?;
            }
        }
        Ok(())
    }

    fn typed_end(&mut self) -> Result<TypedPlace> {
        let t = self.typed.take().expect("a typed array is open");
        if t.chunk_rows == 0 {
            let size = t.spec.elements() * t.spec.ty.bytes();
            return Ok(TypedPlace::Contiguous { address: if size == 0 { UNDEFINED } else { t.address }, size });
        }
        Ok(TypedPlace::Chunked { chunk: row_chunk(&t.spec), chunks: t.chunks })
    }

    fn finish(&mut self, nodes: &[Node]) -> Result<()> {
        // The variable-length data still held, then the metadata after it all.
        if !self.heap.current.is_empty() {
            self.seal()?;
        }
        // Children before parents, as Falcon lays them out: a group's subgroups,
        // then its datasets, each in the order they were made, then the group
        // itself, whose links hold their addresses.
        fn post_order(nodes: &[Node], i: usize, out: &mut Vec<usize>) {
            let children = &nodes[i].children;
            for &c in children.iter().filter(|&&c| nodes[c].kind == NodeKind::Group) {
                post_order(nodes, c, out);
            }
            out.extend(children.iter().copied().filter(|&c| nodes[c].kind != NodeKind::Group));
            out.push(i);
        }
        let mut order = Vec::with_capacity(nodes.len());
        post_order(nodes, 0, &mut order);
        let mut addresses = vec![UNDEFINED; nodes.len()];
        for i in order {
            let node = &nodes[i];
            let mut messages = Vec::new();
            match &node.kind {
                NodeKind::Array { len, place } => {
                    // Dataspace: version 2, rank 1, no maximum, simple; the one dimension.
                    let mut space = vec![2, 1, 0, 1];
                    space.extend_from_slice(&len.to_le_bytes());
                    message(&mut messages, 0x01, 0, &space);
                    message(&mut messages, 0x03, 1, &integer_datatype(1));
                    // Fill value: version 3; allocated late, written if set, none defined.
                    message(&mut messages, 0x05, 1, &[3, 0x0A]);
                    // Layout: version 3, contiguous, address and size.
                    let mut layout = vec![3, 1];
                    layout.extend_from_slice(&place.to_le_bytes());
                    layout.extend_from_slice(&len.to_le_bytes());
                    message(&mut messages, 0x08, 0, &layout);
                }
                NodeKind::Typed(typed) => {
                    let (spec, place) = &**typed;
                    let mut space = vec![2, spec.shape.len() as u8, 0, if spec.shape.is_empty() { 0 } else { 1 }];
                    spec.shape.iter().for_each(|d| space.extend_from_slice(&d.to_le_bytes()));
                    message(&mut messages, 0x01, 0, &space);
                    message(&mut messages, 0x03, 1, &element_datatype(spec.ty));
                    message(&mut messages, 0x05, 1, &[3, 0x0A]);
                    let size = spec.ty.bytes();
                    match place {
                        TypedPlace::Contiguous { address, size } => {
                            let mut layout = vec![3, 1];
                            layout.extend_from_slice(&address.to_le_bytes());
                            layout.extend_from_slice(&size.to_le_bytes());
                            message(&mut messages, 0x08, 0, &layout);
                        }
                        TypedPlace::Chunked { chunk, chunks } => {
                            let index = if chunks.is_empty() {
                                UNDEFINED
                            } else {
                                let chunk_bytes = chunk.iter().product::<u64>() * size;
                                self.fixed_array(chunks, chunk_bytes)?
                            };
                            // Layout version 4: chunked, the chunk's dimensions and the element size, a fixed-array index.
                            let max = chunk.iter().copied().fold(size, u64::max);
                            let width = ((63 - max.leading_zeros()) / 8 + 1) as usize;
                            let mut layout = vec![4, 2, 0, chunk.len() as u8 + 1, width as u8];
                            chunk.iter().for_each(|&c| uvar(&mut layout, c, width));
                            uvar(&mut layout, size, width);
                            layout.extend_from_slice(&[3, FA_PAGE_BITS]);
                            layout.extend_from_slice(&index.to_le_bytes());
                            message(&mut messages, 0x08, 0, &layout);
                            // The filter pipeline (version 2): shuffle by the element's bytes (not for strings), then deflate at 6.
                            let mut pipeline = vec![2, if spec.ty == ElementType::Str { 1 } else { 2 }];
                            let mut filter = |id: u16, value: u32| {
                                pipeline.extend_from_slice(&id.to_le_bytes());
                                pipeline.extend_from_slice(&1u16.to_le_bytes()); // optional
                                pipeline.extend_from_slice(&1u16.to_le_bytes());
                                pipeline.extend_from_slice(&value.to_le_bytes());
                            };
                            if spec.ty != ElementType::Str {
                                filter(2, size as u32);
                            }
                            filter(1, 6);
                            message(&mut messages, 0x0B, 0, &pipeline);
                        }
                        TypedPlace::Open | TypedPlace::Zarr { .. } => unreachable!("an HDF5 typed array, finished"),
                    }
                }
                NodeKind::Group => {
                    // Link info: version 0, no flags, no fractal heap and no name index: the links are messages.
                    let mut info = vec![0, 0];
                    info.extend_from_slice(&UNDEFINED.to_le_bytes());
                    info.extend_from_slice(&UNDEFINED.to_le_bytes());
                    message(&mut messages, 0x02, 0, &info);
                    message(&mut messages, 0x0A, 1, &[0, 0]);
                    for &child in &node.children {
                        let name = nodes[child].name.as_bytes();
                        // Version 1; the flags say how many bytes the name's length takes, and its character set.
                        let (size_flag, length): (u8, Vec<u8>) =
                            if name.len() < 256 { (0, vec![name.len() as u8]) } else { (1, (name.len() as u16).to_le_bytes().to_vec()) };
                        let utf8 = !nodes[child].name.is_ascii();
                        let mut link = vec![1, size_flag | if utf8 { 0x10 } else { 0 }];
                        if utf8 {
                            link.push(1);
                        }
                        link.extend_from_slice(&length);
                        link.extend_from_slice(name);
                        link.extend_from_slice(&addresses[child].to_le_bytes());
                        message(&mut messages, 0x06, 0, &link);
                    }
                }
            }
            for (name, value) in &node.attrs {
                attribute(&mut messages, name, value);
            }
            addresses[i] = self.append(&object_header(&messages))?;
        }
        // The file ends with the last header, unpadded, as Falcon's does.
        let end = self.pos;

        let mut superblock = Vec::with_capacity(SUPERBLOCK_LEN as usize);
        superblock.extend_from_slice(&SIGNATURE);
        superblock.extend_from_slice(&[3, 8, 8, 0]); // version 3; 8-byte offsets and lengths; no flags
        superblock.extend_from_slice(&0u64.to_le_bytes()); // base address
        superblock.extend_from_slice(&UNDEFINED.to_le_bytes()); // no superblock extension
        superblock.extend_from_slice(&end.to_le_bytes());
        superblock.extend_from_slice(&addresses[0].to_le_bytes());
        let sum = lookup3(&superblock, 0);
        superblock.extend_from_slice(&sum.to_le_bytes());

        let mut file = self.file.take().expect("finished once").into_inner().map_err(|e| Error::Io(e.into_error()))?;
        // The ids written before their collections were placed.
        for &(at, value) in &self.patches {
            file.seek(SeekFrom::Start(at))?;
            file.write_all(&value.to_le_bytes())?;
        }
        file.seek(SeekFrom::Start(0))?;
        file.write_all(&superblock)?;
        file.sync_all()?;
        drop(file);
        publish_file(&self.tmp, &self.dest)
    }

    fn abort(&mut self) {
        self.typed = None;
        self.file = None;
        let _ = std::fs::remove_file(&self.tmp);
    }
}
