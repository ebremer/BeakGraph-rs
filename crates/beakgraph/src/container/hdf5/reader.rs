//! Reading the HDF5 container.
//!
//! Only what a store needs is read, but from every shape of file a store has
//! been written in: superblocks of version 0 to 3; object headers of version
//! 1 and 2; groups as link messages, as symbol tables (B-tree v1 and a local
//! heap), and as dense link storage (a fractal heap indexed by a B-tree v2).

use std::cell::OnceCell;
use std::collections::BTreeMap;
use std::sync::Arc;

use super::checksum::lookup3;
use super::{SIGNATURE, UNDEFINED};
use crate::container::typed::{Codec, ElementType, Heap, Storage, TypedArray};
use crate::container::{Array, Attr, Attrs, Group, STORE_GROUP};
use crate::io::{Data, Mapped};
use crate::remote::RemoteFile;
use crate::{Error, Result};

/// Bytes read at an address of a remote file when the structure there does not say its length.
const WINDOW: u64 = 64 * 1024;

/// The bytes of a remote file read so far, for the metadata parsed out of
/// them: pieces that stay where they are until the tree is read, each in a
/// cell filled once, after the one before.
struct Arena {
    file: Arc<RemoteFile>,
    first: Piece,
}

/// The cell for a piece; empty until it is read.
#[derive(Default)]
struct Piece(OnceCell<Box<Read>>);

/// A piece read at an address, and the cell for the next.
struct Read {
    start: u64,
    bytes: Box<[u8]>,
    next: Piece,
}

impl Arena {
    /// The bytes from `pos` on: at least `len` of them (or to the end), from a piece read before or one read now.
    fn window(&self, pos: u64, len: u64) -> Result<&[u8]> {
        let size = self.file.len();
        if pos > size {
            return Err(truncated());
        }
        let need = len.min(size - pos);
        let mut at = &self.first;
        while let Some(read) = at.0.get() {
            if read.start <= pos && pos + need <= read.start + read.bytes.len() as u64 {
                return Ok(&read.bytes[(pos - read.start) as usize..]);
            }
            at = &read.next;
        }
        let end = pos.saturating_add(len.max(WINDOW)).min(size);
        let piece = self.file.read(pos, end)?.into_boxed_slice();
        Ok(&at.0.get_or_init(|| Box::new(Read { start: pos, bytes: piece, next: Piece::default() })).bytes)
    }
}

/// Where a file's bytes come from.
enum Src<'a> {
    /// A file in memory (mapped).
    Local { mapped: &'a Mapped, b: &'a [u8] },
    /// A file read over HTTP, piece by piece.
    Remote(&'a Arena),
}

// Header message types (HDF5 File Format Specification, §IV.A.2).
const MSG_DATASPACE: u16 = 0x01;
const MSG_LINK_INFO: u16 = 0x02;
const MSG_DATATYPE: u16 = 0x03;
const MSG_LINK: u16 = 0x06;
const MSG_LAYOUT: u16 = 0x08;
const MSG_FILTERS: u16 = 0x0B;
const MSG_ATTRIBUTE: u16 = 0x0C;
const MSG_CONTINUATION: u16 = 0x10;
const MSG_SYMBOL_TABLE: u16 = 0x11;
const MSG_ATTRIBUTE_INFO: u16 = 0x15;

/// Groups nested deeper than this are taken for a cycle.
const MAX_DEPTH: usize = 64;

/// A bounds-checked little-endian reader over part of the file.
struct Rd<'a> {
    b: &'a [u8],
    pos: usize,
}

impl<'a> Rd<'a> {
    fn new(b: &'a [u8]) -> Self {
        Rd { b, pos: 0 }
    }

    fn bytes(&mut self, n: usize) -> Result<&'a [u8]> {
        let end = self.pos.checked_add(n).filter(|&e| e <= self.b.len()).ok_or_else(truncated)?;
        let s = &self.b[self.pos..end];
        self.pos = end;
        Ok(s)
    }

    fn skip(&mut self, n: usize) -> Result<()> {
        self.bytes(n).map(|_| ())
    }

    fn u8(&mut self) -> Result<u8> {
        Ok(self.bytes(1)?[0])
    }

    fn u16(&mut self) -> Result<u16> {
        Ok(u16::from_le_bytes(self.bytes(2)?.try_into().expect("2 bytes")))
    }

    fn u32(&mut self) -> Result<u32> {
        Ok(u32::from_le_bytes(self.bytes(4)?.try_into().expect("4 bytes")))
    }

    fn u64(&mut self) -> Result<u64> {
        Ok(u64::from_le_bytes(self.bytes(8)?.try_into().expect("8 bytes")))
    }

    /// An unsigned integer of `n` bytes, 1 to 8.
    fn uint(&mut self, n: usize) -> Result<u64> {
        let s = self.bytes(n)?;
        Ok(s.iter().rev().fold(0u64, |v, &byte| (v << 8) | byte as u64))
    }

    fn rest(&self) -> &'a [u8] {
        &self.b[self.pos..]
    }
}

fn truncated() -> Error {
    Error::format("HDF5 metadata runs past the end of the file (truncated?)")
}

fn pad8(n: usize) -> usize {
    n.div_ceil(8) * 8
}

/// One header message: its type, flags and bytes.
struct Message<'a> {
    kind: u16,
    flags: u8,
    data: &'a [u8],
}

/// A datatype, as far as a store's attributes and datasets need it.
#[derive(Clone, Debug, PartialEq)]
enum Datatype {
    Fixed { size: usize, signed: bool, big_endian: bool },
    Float { size: usize },
    String { size: usize },
    VlenString,
    Enum { base: Box<Datatype> },
    Other { class: u8, size: usize },
}

impl Datatype {
    fn size(&self) -> usize {
        match self {
            Datatype::Fixed { size, .. } | Datatype::Float { size } | Datatype::String { size } | Datatype::Other { size, .. } => *size,
            Datatype::VlenString => 16,
            Datatype::Enum { base } => base.size(),
        }
    }

    fn describe(&self) -> String {
        match self {
            Datatype::Fixed { size, signed, .. } => format!("{}-bit {} integer", size * 8, if *signed { "signed" } else { "unsigned" }),
            Datatype::Float { size } => format!("{}-bit float", size * 8),
            Datatype::String { size } => format!("string of {size} bytes"),
            Datatype::VlenString => "variable-length string".into(),
            Datatype::Enum { .. } => "enumeration".into(),
            Datatype::Other { class, size } => format!("datatype class {class} of {size} bytes"),
        }
    }
}

fn parse_datatype(d: &[u8]) -> Result<Datatype> {
    let mut r = Rd::new(d);
    let class_version = r.u8()?;
    let bits = r.bytes(3)?;
    let size = r.u32()? as usize;
    Ok(match class_version & 0x0F {
        0 => Datatype::Fixed { size, signed: bits[0] & 0x08 != 0, big_endian: bits[0] & 0x01 != 0 },
        1 => Datatype::Float { size },
        3 => Datatype::String { size },
        8 => Datatype::Enum { base: Box::new(parse_datatype(r.rest())?) },
        9 if bits[0] & 0x0F == 1 => Datatype::VlenString,
        class => Datatype::Other { class, size },
    })
}

/// A dataspace: its dimensions, `None` for a null dataspace.
fn parse_dataspace(d: &[u8]) -> Result<Option<Vec<u64>>> {
    let mut r = Rd::new(d);
    let version = r.u8()?;
    let rank = r.u8()? as usize;
    let _flags = r.u8()?;
    match version {
        1 => r.skip(5)?,
        2 => {
            if r.u8()? == 2 {
                return Ok(None);
            }
        }
        v => return Err(Error::unsupported(format!("HDF5 dataspace message version {v}"))),
    }
    (0..rank).map(|_| r.u64()).collect::<Result<Vec<_>>>().map(Some)
}

/// How a dataset's raw data is stored.
enum Layout {
    Contiguous { address: u64, size: Option<u64> },
    Compact,
    Chunked,
    Virtual,
}

fn parse_layout(d: &[u8]) -> Result<Layout> {
    let mut r = Rd::new(d);
    let version = r.u8()?;
    match version {
        1 | 2 => {
            let _dimensionality = r.u8()?;
            let class = r.u8()?;
            r.skip(5)?;
            Ok(match class {
                0 => Layout::Compact,
                1 => Layout::Contiguous { address: r.u64()?, size: None },
                _ => Layout::Chunked,
            })
        }
        3 | 4 => Ok(match r.u8()? {
            0 => Layout::Compact,
            1 => Layout::Contiguous { address: r.u64()?, size: Some(r.u64()?) },
            2 => Layout::Chunked,
            _ => Layout::Virtual,
        }),
        v => Err(Error::unsupported(format!("HDF5 data layout message version {v}"))),
    }
}

/// An open HDF5 file.
struct File<'a> {
    src: Src<'a>,
    base: u64,
    name: &'a str,
}

impl<'a> File<'a> {
    /// The file's length.
    fn len(&self) -> u64 {
        match &self.src {
            Src::Local { b, .. } => b.len() as u64,
            Src::Remote(arena) => arena.file.len(),
        }
    }

    /// The bytes from file address `addr` (relative to the base address) on.
    fn at(&self, addr: u64) -> Result<&'a [u8]> {
        self.at_len(addr, WINDOW)
    }

    /// The bytes from file address `addr` on, at least `len` of them when the
    /// file has them (a remote file is read that far; a local one is all there).
    fn at_len(&self, addr: u64, len: u64) -> Result<&'a [u8]> {
        if addr == UNDEFINED {
            return Err(Error::format(format!("{}: an undefined address where an object is needed", self.name)));
        }
        let pos = self.base.checked_add(addr).filter(|&p| p <= self.len()).ok_or_else(truncated)?;
        match &self.src {
            Src::Local { b, .. } => Ok(&b[pos as usize..]),
            Src::Remote(arena) => arena.window(pos, len),
        }
    }

    fn signed(&self, addr: u64, signature: &[u8; 4]) -> Result<Rd<'a>> {
        let mut r = Rd::new(self.at(addr)?);
        if r.bytes(4)? != signature {
            return Err(Error::format(format!(
                "{}: no '{}' at address {addr} (damaged HDF5 metadata)",
                self.name,
                String::from_utf8_lossy(signature)
            )));
        }
        Ok(r)
    }

    /// The header messages of the object at `addr`, continuation blocks included.
    fn messages(&self, addr: u64) -> Result<Vec<Message<'a>>> {
        let start = self.at(addr)?;
        let mut out = Vec::new();
        if start.starts_with(b"OHDR") {
            let mut r = Rd::new(start);
            r.skip(4)?;
            let version = r.u8()?;
            if version != 2 {
                return Err(Error::unsupported(format!("{}: object header version {version}", self.name)));
            }
            let flags = r.u8()?;
            if flags & 0x20 != 0 {
                r.skip(16)?;
            }
            if flags & 0x10 != 0 {
                r.skip(4)?;
            }
            let chunk_size = r.uint(1 << (flags & 0x03))? as usize;
            // The whole first chunk, now that its size is known.
            let whole = r.pos.checked_add(chunk_size).and_then(|n| n.checked_add(4)).ok_or_else(truncated)?;
            let start = self.at_len(addr, whole as u64)?;
            let mut r = Rd { b: start, pos: r.pos };
            let body = r.bytes(chunk_size)?;
            let stored = r.u32()?;
            self.verify(&start[..r.pos - 4], stored, addr)?;
            let mut blocks = vec![body];
            while let Some(block) = blocks.pop() {
                let mut m = Rd::new(block);
                // A gap too small for a message header may end a chunk.
                while m.rest().len() >= 4 + if flags & 0x04 != 0 { 2 } else { 0 } {
                    let kind = m.u8()? as u16;
                    let size = m.u16()? as usize;
                    let msg_flags = m.u8()?;
                    if flags & 0x04 != 0 {
                        m.skip(2)?;
                    }
                    let data = m.bytes(size)?;
                    if kind == MSG_CONTINUATION {
                        let mut c = Rd::new(data);
                        let (offset, length) = (c.u64()?, c.u64()? as usize);
                        let whole = self.at_len(offset, length as u64)?;
                        let mut chunk = self.signed(offset, b"OCHK")?;
                        let body = chunk.bytes(length.checked_sub(8).ok_or_else(truncated)?)?;
                        let stored = chunk.u32()?;
                        self.verify(&whole[..chunk.pos - 4], stored, offset)?;
                        blocks.push(body);
                    } else if kind != 0 {
                        out.push(Message { kind, flags: msg_flags, data });
                    }
                }
            }
        } else {
            let mut r = Rd::new(start);
            let version = r.u8()?;
            if version != 1 {
                return Err(Error::format(format!("{}: no object header at address {addr} (found version byte {version})", self.name)));
            }
            r.skip(1)?;
            let count = r.u16()? as usize;
            let _references = r.u32()?;
            let size = r.u32()? as usize;
            r.skip(4)?;
            let start = self.at_len(addr, (r.pos + size) as u64)?;
            let mut r = Rd { b: start, pos: r.pos };
            let mut blocks = vec![r.bytes(size)?];
            let mut seen = 0usize;
            while let Some(block) = blocks.pop() {
                let mut m = Rd::new(block);
                while seen < count && m.rest().len() >= 8 {
                    let kind = m.u16()?;
                    let size = m.u16()? as usize;
                    let msg_flags = m.u8()?;
                    m.skip(3)?;
                    let data = m.bytes(size)?;
                    seen += 1;
                    if kind == MSG_CONTINUATION {
                        let mut c = Rd::new(data);
                        let (offset, length) = (c.u64()?, c.u64()? as usize);
                        blocks.push(Rd::new(self.at_len(offset, length as u64)?).bytes(length)?);
                    } else if kind != 0 {
                        out.push(Message { kind, flags: msg_flags, data });
                    }
                }
            }
        }
        Ok(out)
    }

    fn verify(&self, covered: &[u8], stored: u32, addr: u64) -> Result<()> {
        if lookup3(covered, 0) != stored {
            return Err(Error::format(format!(
                "{}: the checksum of the metadata at address {addr} does not match (damaged file)",
                self.name
            )));
        }
        Ok(())
    }

    /// The hard links of the group whose header messages are `messages`: name to object address.
    fn links(&self, messages: &[Message<'a>]) -> Result<BTreeMap<String, u64>> {
        let mut links = BTreeMap::new();
        for m in messages {
            match m.kind {
                MSG_LINK => {
                    if let Some((name, addr)) = parse_link(m.data)? {
                        links.insert(name, addr);
                    }
                }
                MSG_LINK_INFO => {
                    let mut r = Rd::new(m.data);
                    let _version = r.u8()?;
                    let flags = r.u8()?;
                    if flags & 0x01 != 0 {
                        r.skip(8)?;
                    }
                    let heap = r.u64()?;
                    let index = r.u64()?;
                    if heap != UNDEFINED && index != UNDEFINED {
                        let heap = FractalHeap::open(self, heap)?;
                        for record in self.btree2_records(index)? {
                            // Type 5, the name index of a group: a 4-byte hash, then the heap id.
                            let id = record.get(4..).ok_or_else(truncated)?;
                            if let Some((name, addr)) = parse_link(heap.object(self, id)?)? {
                                links.insert(name, addr);
                            }
                        }
                    }
                }
                MSG_SYMBOL_TABLE => {
                    let mut r = Rd::new(m.data);
                    let (btree, heap) = (r.u64()?, r.u64()?);
                    self.symbol_table(btree, heap, &mut links, 0)?;
                }
                _ => {}
            }
        }
        Ok(links)
    }

    /// The entries of a version-1 group B-tree, names taken from the local heap at `heap`.
    fn symbol_table(&self, node: u64, heap: u64, links: &mut BTreeMap<String, u64>, depth: usize) -> Result<()> {
        if depth > MAX_DEPTH {
            return Err(Error::format(format!("{}: a group B-tree deeper than {MAX_DEPTH} levels (a cycle?)", self.name)));
        }
        let mut h = self.signed(heap, b"HEAP")?;
        h.skip(4)?;
        let segment_size = h.u64()?;
        let _free_list = h.u64()?;
        let names = self.at_len(h.u64()?, segment_size)?;

        let mut r = self.signed(node, b"TREE")?;
        let node_type = r.u8()?;
        let level = r.u8()?;
        let used = r.u16()? as usize;
        r.skip(16)?;
        if node_type != 0 {
            return Err(Error::format(format!("{}: a group's B-tree node of type {node_type}", self.name)));
        }
        for _ in 0..used {
            r.skip(8)?; // the key: an offset into the heap
            let child = r.u64()?;
            if level > 0 {
                self.symbol_table(child, heap, links, depth + 1)?;
                continue;
            }
            let mut s = self.signed(child, b"SNOD")?;
            s.skip(2)?;
            let symbols = s.u16()?;
            for _ in 0..symbols {
                let name_offset = s.u64()? as usize;
                let address = s.u64()?;
                let cache_type = s.u32()?;
                s.skip(20)?;
                // Cache type 2 is a symbolic link: it names no object of this file.
                if cache_type == 2 || address == UNDEFINED {
                    continue;
                }
                let name = names.get(name_offset..).ok_or_else(truncated)?;
                let end = name.iter().position(|&c| c == 0).ok_or_else(truncated)?;
                links.insert(String::from_utf8_lossy(&name[..end]).into_owned(), address);
            }
        }
        Ok(())
    }

    /// Every record of the version-2 B-tree at `addr`.
    fn btree2_records(&self, addr: u64) -> Result<Vec<&'a [u8]>> {
        let mut r = self.signed(addr, b"BTHD")?;
        let _version = r.u8()?;
        let _kind = r.u8()?;
        let node_size = r.u32()? as u64;
        let record_size = r.u16()? as u64;
        let depth = r.u16()? as usize;
        r.skip(2)?;
        let root = r.u64()?;
        let root_records = r.u16()? as u64;
        let _total = r.u64()?;
        if record_size == 0 || node_size < 16 {
            return Err(Error::format(format!("{}: a B-tree with records of {record_size} bytes in nodes of {node_size}", self.name)));
        }
        // The sizes of a child pointer's two counts follow from how many
        // records a node of each depth can hold (H5B2 in the HDF5 library).
        let enc = |x: u64| (x.max(1).ilog2() / 8 + 1) as usize;
        let leaf_max = (node_size - 10) / record_size;
        let count_size = enc(leaf_max);
        let mut cumulative = vec![(leaf_max, 0usize)]; // per depth: records a subtree can hold, bytes of that count
        for d in 1..=depth {
            let pointer = 8 + count_size as u64 + cumulative[d - 1].1 as u64;
            let max = node_size.saturating_sub(10 + pointer) / (record_size + pointer);
            let total = (max + 1).saturating_mul(cumulative[d - 1].0).saturating_add(max);
            cumulative.push((total, enc(total)));
        }
        let mut records = Vec::new();
        let mut stack = vec![(root, root_records, depth)];
        while let Some((node, count, depth)) = stack.pop() {
            if node == UNDEFINED || count == 0 {
                continue;
            }
            if records.len() + stack.len() > 1 << 24 {
                return Err(Error::format(format!("{}: a B-tree of more than 2^24 records (a cycle?)", self.name)));
            }
            let mut n = self.signed(node, if depth == 0 { b"BTLF" } else { b"BTIN" })?;
            n.skip(2)?;
            for _ in 0..count {
                records.push(n.bytes(record_size as usize)?);
            }
            if depth > 0 {
                for _ in 0..=count {
                    let child = n.u64()?;
                    let child_records = n.uint(count_size)?;
                    if depth > 1 {
                        n.skip(cumulative[depth - 1].1)?;
                    }
                    stack.push((child, child_records, depth - 1));
                }
            }
        }
        Ok(records)
    }

    /// The attributes among `messages`, in-header and dense.
    fn attributes(&self, messages: &[Message<'a>]) -> Result<Attrs> {
        let mut attrs = Attrs::new();
        for m in messages {
            match m.kind {
                MSG_ATTRIBUTE => {
                    let (name, value) = self.attribute(m.data)?;
                    attrs.insert(name, value);
                }
                MSG_ATTRIBUTE_INFO => {
                    let mut r = Rd::new(m.data);
                    let _version = r.u8()?;
                    let flags = r.u8()?;
                    if flags & 0x01 != 0 {
                        r.skip(2)?;
                    }
                    let heap = r.u64()?;
                    let index = r.u64()?;
                    if heap != UNDEFINED && index != UNDEFINED {
                        let heap = FractalHeap::open(self, heap)?;
                        for record in self.btree2_records(index)? {
                            // Type 8, the name index of attributes: the heap id comes first.
                            let id = record.get(..8).ok_or_else(truncated)?;
                            let (name, value) = self.attribute(heap.object(self, id)?)?;
                            attrs.insert(name, value);
                        }
                    }
                }
                _ => {}
            }
        }
        Ok(attrs)
    }

    fn attribute(&self, d: &'a [u8]) -> Result<(String, Attr)> {
        let mut r = Rd::new(d);
        let version = r.u8()?;
        let flags = r.u8()?;
        let name_size = r.u16()? as usize;
        let datatype_size = r.u16()? as usize;
        let dataspace_size = r.u16()? as usize;
        let padded = match version {
            1 => true,
            2 => false,
            3 => {
                r.skip(1)?; // the name's character set
                false
            }
            v => return Err(Error::unsupported(format!("{}: attribute message version {v}", self.name))),
        };
        let field = |r: &mut Rd<'a>, n: usize| -> Result<&'a [u8]> {
            let s = r.bytes(n)?;
            if padded {
                r.skip(pad8(n) - n)?;
            }
            Ok(s)
        };
        let name = field(&mut r, name_size)?;
        let name = String::from_utf8_lossy(name.split(|&c| c == 0).next().unwrap_or_default()).into_owned();
        let datatype_bytes = field(&mut r, datatype_size)?;
        let dataspace_bytes = field(&mut r, dataspace_size)?;
        if version > 1 && flags & 0x03 != 0 {
            return Ok((name, Attr::Other("a shared datatype or dataspace".into())));
        }
        let datatype = parse_datatype(datatype_bytes)?;
        let elements: u64 = match parse_dataspace(dataspace_bytes)? {
            Some(dims) => dims.iter().product(),
            None => 0,
        };
        if elements != 1 {
            return Ok((name, Attr::Other(format!("{elements} elements of {}", datatype.describe()))));
        }
        let value = r.rest();
        let attr = match &datatype {
            Datatype::Fixed { size, signed, big_endian } if (1..=8).contains(size) => {
                let raw = value.get(..*size).ok_or_else(truncated)?;
                let unsigned = if *big_endian {
                    raw.iter().fold(0u64, |v, &b| (v << 8) | b as u64)
                } else {
                    raw.iter().rev().fold(0u64, |v, &b| (v << 8) | b as u64)
                };
                let shift = 64 - 8 * *size as u32;
                if *signed {
                    Attr::Int(((unsigned << shift) as i64) >> shift)
                } else if unsigned <= i64::MAX as u64 {
                    Attr::Int(unsigned as i64)
                } else {
                    Attr::Other(format!("the unsigned value {unsigned}, which no 64-bit signed integer holds"))
                }
            }
            Datatype::String { size } => {
                let raw = value.get(..*size).ok_or_else(truncated)?;
                let end = raw.iter().position(|&c| c == 0).unwrap_or(raw.len());
                Attr::Str(String::from_utf8_lossy(&raw[..end]).into_owned())
            }
            Datatype::VlenString => {
                let mut v = Rd::new(value);
                let _length = v.u32()?;
                let collection = v.u64()?;
                let index = v.u32()?;
                Attr::Str(String::from_utf8_lossy(self.global_heap_object(collection, index)?).into_owned())
            }
            other => Attr::Other(other.describe()),
        };
        Ok((name, attr))
    }

    /// Object `index` of the global heap collection at `addr` (where variable-length data lives).
    fn global_heap_object(&self, addr: u64, index: u32) -> Result<&'a [u8]> {
        if addr == UNDEFINED || addr == 0 {
            return Ok(&[]);
        }
        let mut r = self.signed(addr, b"GCOL")?;
        r.skip(4)?;
        let size = r.u64()? as usize;
        let mut objects = Rd::new(self.at_len(addr, size as u64)?.get(..size).ok_or_else(truncated)?);
        objects.skip(16)?;
        while objects.rest().len() >= 16 {
            let id = objects.u16()?;
            objects.skip(6)?;
            let len = objects.u64()? as usize;
            if id == 0 {
                break; // the free space that ends a collection
            }
            let data = objects.bytes(len)?;
            if id as u32 == index {
                return Ok(data);
            }
            let padding = pad8(len) - len;
            if objects.rest().len() < padding {
                break;
            }
            objects.skip(padding)?;
        }
        Err(Error::format(format!("{}: no object {index} in the global heap collection at {addr}", self.name)))
    }

    /// Reads the object at `addr` as a group or a dataset.
    fn node(&self, addr: u64, path: &str, depth: usize) -> Result<Node> {
        if depth > MAX_DEPTH {
            return Err(Error::format(format!("{}: groups nested deeper than {MAX_DEPTH} at '{path}' (a cycle?)", self.name)));
        }
        let messages = self.messages(addr)?;
        let attrs = self.attributes(&messages)?;
        let find = |kind: u16| messages.iter().find(|m| m.kind == kind);
        let Some(layout) = find(MSG_LAYOUT) else {
            let mut group = Group { path: path.to_owned(), attrs, ..Group::default() };
            for (name, child) in self.links(&messages)? {
                let child_path = if path == "/" { format!("/{name}") } else { format!("{path}/{name}") };
                match self.node(child, &child_path, depth + 1)? {
                    Node::Group(g) => {
                        group.groups.insert(name, g);
                    }
                    Node::Array(a) => {
                        group.arrays.insert(name, a);
                    }
                }
            }
            return Ok(Node::Group(group));
        };
        let bytes = self.dataset_bytes(layout, find(MSG_DATATYPE), find(MSG_DATASPACE), find(MSG_FILTERS).is_some(), path);
        let typed = self.typed(layout, find(MSG_DATATYPE), find(MSG_DATASPACE), find(MSG_FILTERS), path)?;
        Ok(Node::Array(Array { path: path.to_owned(), attrs, bytes: bytes?, typed }))
    }

    /// The bytes from file address `addr` on, for `len` of them, as a dataset of its own.
    fn region(&self, addr: u64, len: u64, path: &str) -> Result<Data> {
        let start = self.base.checked_add(addr).ok_or_else(truncated)?;
        let end = start.checked_add(len).ok_or_else(truncated)?;
        let data = match &self.src {
            Src::Local { mapped, .. } => mapped.slice(start..end),
            Src::Remote(arena) => Data::remote_range(arena.file.clone(), start..end),
        };
        data.map_err(|_| {
            Error::format(format!(
                "{}: '{path}' has data at bytes {start}..{end} of a file of {} bytes (truncated?)",
                self.name,
                self.len()
            ))
        })
    }

    /// The dataset as a typed array of `/.BG/arrays` (SPEC §7.6c), or why it is not one.
    fn typed(
        &self,
        layout: &Message<'a>,
        datatype: Option<&Message<'a>>,
        dataspace: Option<&Message<'a>>,
        filters: Option<&Message<'a>>,
        path: &str,
    ) -> Result<std::result::Result<TypedArray, String>> {
        let (Some(datatype), Some(dataspace)) = (datatype, dataspace) else {
            return Ok(Err(format!("'{path}' is not a typed array")));
        };
        let ty = match parse_datatype(datatype.data)? {
            Datatype::Float { size: 8 } => ElementType::F64,
            Datatype::Float { size: 4 } => ElementType::F32,
            Datatype::Fixed { size: 8, signed: true, big_endian: false } => ElementType::I64,
            Datatype::Fixed { size: 4, signed: true, big_endian: false } => ElementType::I32,
            Datatype::Fixed { size: 2, signed: false, big_endian: false } => ElementType::U16,
            Datatype::Enum { base } if matches!(*base, Datatype::Fixed { size: 1, .. }) => ElementType::Bool,
            Datatype::VlenString => ElementType::Str,
            other => return Ok(Err(format!("'{path}' holds {}, no element type of a typed array", other.describe()))),
        };
        let shape = parse_dataspace(dataspace.data)?.unwrap_or_default();
        let size = ty.bytes();
        let elements = shape.iter().try_fold(1u64, |n, &d| n.checked_mul(d)).ok_or_else(truncated)?;
        let unsupported = |what: String| Ok(Err(format!("'{path}' is a typed array {what}, which is not read")));
        let storage = match parse_layout(layout.data)? {
            Layout::Contiguous { address, .. } => {
                if filters.is_some() {
                    return unsupported("both contiguous and filtered".into());
                }
                if address == UNDEFINED || elements == 0 {
                    Storage::Contiguous(Data::from_vec(vec![0; (elements * size) as usize]))
                } else {
                    Storage::Contiguous(self.region(address, elements * size, path)?)
                }
            }
            Layout::Chunked => {
                let mut r = Rd::new(layout.data);
                if r.u8()? != 4 {
                    return unsupported("chunked by a version-1 B-tree".into());
                }
                r.skip(1)?; // class
                let flags = r.u8()?;
                let rank = r.u8()? as usize;
                let width = r.u8()? as usize;
                let dims: Vec<u64> = (0..rank).map(|_| r.uint(width)).collect::<Result<_>>()?;
                let chunk = &dims[..rank.saturating_sub(1)];
                if chunk.len() != shape.len() || shape.is_empty() || chunk[1..] != shape[1..] || chunk[0] == 0 {
                    return unsupported(format!("of chunk shape {chunk:?} for its shape {shape:?}"));
                }
                let rows = chunk[0];
                let count = shape[0].div_ceil(rows) as usize;
                let codec = match filters {
                    None => Codec::Raw,
                    Some(m) => match parse_filters(m.data)? {
                        Ok((shuffle, deflate)) => Codec::Hdf5 { shuffle, deflate },
                        Err(why) => return unsupported(why),
                    },
                };
                let chunk_bytes = rows * shape[1..].iter().product::<u64>() * size;
                let index = r.u8()?;
                let entries: Vec<(u64, u64, u32)> = match index {
                    1 => {
                        // A single chunk: its stored size and filter mask when filtered, then its address.
                        let (len, mask) = if flags & 0x02 != 0 { (r.u64()?, r.u32()?) } else { (chunk_bytes, 0) };
                        vec![(r.u64()?, len, mask)]
                    }
                    3 => {
                        let _page_bits = r.u8()?;
                        let header = r.u64()?;
                        if header == UNDEFINED { vec![] } else { self.fixed_array(header, chunk_bytes)? }
                    }
                    other => return unsupported(format!("whose chunks have index type {other}")),
                };
                let mut chunks = Vec::with_capacity(count);
                for i in 0..count {
                    match entries.get(i) {
                        Some(&(address, len, mask)) if address != UNDEFINED => {
                            if mask != 0 {
                                return unsupported("with a chunk that skips its filters".into());
                            }
                            chunks.push(Some(self.region(address, len, path)?));
                        }
                        _ => chunks.push(None),
                    }
                }
                Storage::Chunks { rows, chunks, codec }
            }
            Layout::Compact => return unsupported("in compact layout".into()),
            Layout::Virtual => return unsupported("in virtual layout".into()),
        };
        let heap = if ty == ElementType::Str {
            let all = self.region(0, self.len().saturating_sub(self.base), path)?;
            Some(Arc::new(Heap::new(all)))
        } else {
            None
        };
        Ok(Ok(TypedArray::new(path.to_owned(), ty, shape, None, storage, heap)))
    }

    /// The entries of the fixed-array chunk index at `header`: each chunk's
    /// address, stored size and filter mask (unfiltered: its full size).
    fn fixed_array(&self, header: u64, chunk_bytes: u64) -> Result<Vec<(u64, u64, u32)>> {
        let mut h = self.signed(header, b"FAHD")?;
        let _version = h.u8()?;
        let client = h.u8()?;
        let entry = h.u8()? as usize;
        let page_bits = h.u8()?;
        let cells = h.u64()?;
        let block = h.u64()?;
        let mut d = self.signed(block, b"FADB")?;
        d.skip(2 + 8)?;
        let page = 1u64 << page_bits;
        let read = |d: &mut Rd<'a>| -> Result<(u64, u64, u32)> {
            let address = d.u64()?;
            if client == 1 {
                let len = d.uint(entry - 12)?;
                Ok((address, len, d.u32()?))
            } else {
                Ok((address, chunk_bytes, 0))
            }
        };
        let mut out = Vec::with_capacity(cells.min(1 << 20) as usize);
        if cells <= page {
            for _ in 0..cells {
                out.push(read(&mut d)?);
            }
        } else {
            let pages = cells.div_ceil(page);
            d.skip(pages.div_ceil(8) as usize + 4)?; // the page bitmap and its checksum
            for p in 0..pages {
                for _ in 0..page.min(cells - p * page) {
                    out.push(read(&mut d)?);
                }
                d.skip(4)?;
            }
        }
        Ok(out)
    }

    /// A dataset's bytes when it is in the byte profile (SPEC §3, items 1-3);
    /// else the message a reader of them gets. The outer error is a damaged file.
    fn dataset_bytes(
        &self,
        layout: &Message<'a>,
        datatype: Option<&Message<'a>>,
        dataspace: Option<&Message<'a>>,
        filtered: bool,
        path: &str,
    ) -> Result<std::result::Result<Data, String>> {
        let (Some(datatype), Some(dataspace)) = (datatype, dataspace) else {
            return Err(Error::format(format!("{}: dataset '{path}' has no datatype or no dataspace", self.name)));
        };
        if datatype.flags & 0x02 != 0 {
            return Ok(Err(format!(
                "Dataset '{path}' has a shared (committed) datatype, which a store never uses (SPECIFICATIONS.md §3, item 1)"
            )));
        }
        let datatype = parse_datatype(datatype.data)?;
        let dims = parse_dataspace(dataspace.data)?;
        let (address, size) = match parse_layout(layout.data)? {
            Layout::Contiguous { address, size } => (address, size),
            other => {
                let kind = match other {
                    Layout::Compact => "compact",
                    Layout::Chunked => "chunked",
                    _ => "virtual",
                };
                return Ok(Err(format!(
                    "Dataset '{path}' must use contiguous storage layout (SPECIFICATIONS.md §3, item 2); found a {kind} dataset"
                )));
            }
        };
        if filtered {
            return Ok(Err(format!("Dataset '{path}' must not be filtered (SPECIFICATIONS.md §3, item 3)")));
        }
        let dims = dims.unwrap_or_default();
        if !matches!(datatype, Datatype::Fixed { size: 1, .. }) || dims.len() != 1 {
            return Ok(Err(format!(
                "Dataset '{path}' must be a 1-dimensional array of 8-bit integers (SPECIFICATIONS.md §3, item 1); found {} dimensions of {}",
                dims.len(),
                datatype.describe()
            )));
        }
        let len = dims[0].checked_mul(datatype.size() as u64).ok_or_else(truncated)?;
        if let Some(size) = size {
            if size < len {
                return Err(Error::format(format!("{}: dataset '{path}' declares {len} bytes but its layout holds {size}", self.name)));
            }
        }
        if len == 0 {
            return Ok(Ok(Data::empty()));
        }
        if address == UNDEFINED {
            // Storage never allocated: the dataset reads as its fill value, zeros.
            return Ok(Ok(Data::from_vec(vec![0; len as usize])));
        }
        let start = self.base.checked_add(address).ok_or_else(truncated)?;
        let end = start.checked_add(len).ok_or_else(truncated)?;
        let data = match &self.src {
            Src::Local { mapped, .. } => mapped.slice(start..end),
            Src::Remote(arena) => Data::remote_range(arena.file.clone(), start..end),
        };
        match data {
            Ok(data) => Ok(Ok(data)),
            Err(_) => Err(Error::format(format!(
                "{}: dataset '{path}' lies at bytes {start}..{end} of a file of {} bytes (truncated?)",
                self.name,
                self.len()
            ))),
        }
    }
}

enum Node {
    Group(Group),
    Array(Array),
}

/// A filter pipeline of HDF5's shuffle and deflate filters only: which of the
/// two it has; or why it is not read.
fn parse_filters(d: &[u8]) -> Result<std::result::Result<(bool, bool), String>> {
    let mut r = Rd::new(d);
    let version = r.u8()?;
    let n = r.u8()?;
    if version == 1 {
        r.skip(6)?;
    }
    let (mut shuffle, mut deflate) = (false, false);
    for _ in 0..n {
        let id = r.u16()?;
        let name_len = if version == 1 || id >= 256 { r.u16()? as usize } else { 0 };
        let _flags = r.u16()?;
        let values = r.u16()? as usize;
        r.skip(if version == 1 { pad8(name_len) } else { name_len })?;
        r.skip(4 * values)?;
        if version == 1 && values % 2 == 1 {
            r.skip(4)?;
        }
        match id {
            1 if !shuffle || !deflate => deflate = true,
            2 if !deflate => shuffle = true,
            other => return Ok(Err(format!("filtered by filter {other} (only shuffle, then deflate, are read)"))),
        }
    }
    Ok(Ok((shuffle, deflate)))
}

/// A link message: the name and address of a hard link, `None` for any other kind.
fn parse_link(d: &[u8]) -> Result<Option<(String, u64)>> {
    let mut r = Rd::new(d);
    let version = r.u8()?;
    if version != 1 {
        return Err(Error::unsupported(format!("HDF5 link message version {version}")));
    }
    let flags = r.u8()?;
    let link_type = if flags & 0x08 != 0 { r.u8()? } else { 0 };
    if flags & 0x04 != 0 {
        r.skip(8)?;
    }
    if flags & 0x10 != 0 {
        r.skip(1)?;
    }
    let name_len = r.uint(1 << (flags & 0x03))? as usize;
    let name = String::from_utf8_lossy(r.bytes(name_len)?).into_owned();
    if link_type != 0 {
        return Ok(None); // soft and external links name nothing in this file
    }
    Ok(Some((name, r.u64()?)))
}

/// A fractal heap, where a dense group keeps its link messages.
struct FractalHeap {
    max_managed: u64,
    width: u64,
    start_block: u64,
    max_direct: u64,
    offset_bytes: usize,
    length_bytes: usize,
    root: u64,
    root_rows: u64,
    filtered: bool,
}

impl FractalHeap {
    fn open(file: &File<'_>, addr: u64) -> Result<Self> {
        let mut r = file.signed(addr, b"FRHP")?;
        let _version = r.u8()?;
        let _id_len = r.u16()?;
        let filter_len = r.u16()?;
        let _flags = r.u8()?;
        let max_managed = r.u32()? as u64;
        r.skip(8 * 12)?; // huge-object ids and index, free space, sizes and counts
        let width = r.u16()? as u64;
        let start_block = r.u64()?;
        let max_direct = r.u64()?;
        let max_heap_bits = r.u16()? as usize;
        let _start_rows = r.u16()?;
        let root = r.u64()?;
        let root_rows = r.u16()? as u64;
        if width == 0 || !start_block.is_power_of_two() || !max_direct.is_power_of_two() || max_direct < start_block {
            return Err(Error::format(format!("{}: a fractal heap with a damaged doubling table", file.name)));
        }
        let enc = |x: u64| (x.max(1).ilog2() / 8 + 1) as usize;
        Ok(FractalHeap {
            max_managed,
            width,
            start_block,
            max_direct,
            offset_bytes: max_heap_bits.div_ceil(8),
            length_bytes: enc(max_direct).min(enc(max_managed)),
            root,
            root_rows,
            filtered: filter_len > 0,
        })
    }

    /// The object a heap id names.
    fn object<'a>(&self, file: &File<'a>, id: &[u8]) -> Result<&'a [u8]> {
        let mut r = Rd::new(id);
        let head = r.u8()?;
        if head & 0x30 != 0 {
            return Err(Error::unsupported(format!(
                "{}: a {} object in a fractal heap",
                file.name,
                if head & 0x30 == 0x10 { "huge" } else { "tiny" }
            )));
        }
        if self.filtered {
            return Err(Error::unsupported(format!("{}: a filtered fractal heap", file.name)));
        }
        let offset = r.uint(self.offset_bytes)?;
        let length = r.uint(self.length_bytes)?;
        if length > self.max_managed.max(self.max_direct) {
            return Err(Error::format(format!("{}: a heap object of {length} bytes", file.name)));
        }
        let block = if self.root_rows == 0 {
            file.at_len(self.root, offset.checked_add(length).ok_or_else(truncated)?)?.get(offset as usize..)
        } else {
            self.in_indirect(file, self.root, self.root_rows, offset, length, 0)?
        };
        block.and_then(|b| b.get(..length as usize)).ok_or_else(truncated)
    }

    /// The size of a block in row `row` of the doubling table; `None` past
    /// what 64 bits hold (a damaged table).
    fn row_block_size(&self, row: u64) -> Option<u64> {
        if row == 0 {
            return Some(self.start_block);
        }
        let shift = u32::try_from(row - 1).ok().filter(|s| *s < 64)?;
        let size = self.start_block << shift;
        (size >> shift == self.start_block).then_some(size)
    }

    /// The bytes from heap offset `offset` (relative to the start of the
    /// indirect block at `addr`, which has `rows` rows) on.
    fn in_indirect<'a>(&self, file: &File<'a>, addr: u64, rows: u64, offset: u64, length: u64, depth: usize) -> Result<Option<&'a [u8]>> {
        if depth > 8 {
            return Err(Error::format(format!("{}: fractal heap blocks nested too deep (a cycle?)", file.name)));
        }
        let mut r = file.signed(addr, b"FHIB")?;
        r.skip(1 + 8 + self.offset_bytes)?;
        let direct_rows = (self.max_direct.ilog2() - self.start_block.ilog2()) as u64 + 2;
        let mut covered = 0u64;
        for row in 0..rows {
            let size = self.row_block_size(row).ok_or_else(truncated)?;
            for _ in 0..self.width {
                let child = r.u64()?;
                if offset >= covered && offset - covered < size {
                    if child == UNDEFINED {
                        return Ok(None);
                    }
                    let within = offset - covered;
                    return if row < direct_rows {
                        Ok(file.at_len(child, within.checked_add(length).ok_or_else(truncated)?)?.get(within as usize..))
                    } else {
                        let smallest = self.start_block.checked_mul(self.width).filter(|w| *w > 0 && *w <= size).ok_or_else(truncated)?;
                        let child_rows = (size.ilog2() - smallest.ilog2()) as u64 + 1;
                        self.in_indirect(file, child, child_rows, within, length, depth + 1)
                    };
                }
                covered = covered.checked_add(size).ok_or_else(truncated)?;
            }
        }
        Ok(None)
    }
}

/// Reads the tree of the HDF5 file `mapped`: its root group and, below it,
/// the `.BG` group with everything in it. `name` is the file's, for messages.
pub fn read_tree(mapped: Mapped, name: &str) -> Result<Group> {
    let b = mapped.bytes();
    read_from(Src::Local { mapped: &mapped, b }, name)
}

/// Reads the tree of the HDF5 file `file`, read over HTTP: its metadata by
/// the ranges it lies in, each dataset a region read as it is used.
pub fn read_tree_remote(file: Arc<RemoteFile>, name: &str) -> Result<Group> {
    let arena = Arena { file, first: Piece::default() };
    read_from(Src::Remote(&arena), name)
}

fn read_from(src: Src<'_>, name: &str) -> Result<Group> {
    let len = match &src {
        Src::Local { b, .. } => b.len() as u64,
        Src::Remote(arena) => arena.file.len(),
    };
    let window = |pos: u64, n: u64| -> Result<&[u8]> {
        match &src {
            Src::Local { b, .. } => Ok(b.get(pos as usize..).unwrap_or(&[])),
            Src::Remote(arena) => arena.window(pos, n),
        }
    };
    // The superblock is at byte 0, or at 512, 1024, 2048, ... behind a user block.
    let mut at = 0u64;
    let start = loop {
        if at + 8 <= len && window(at, 8)?.get(..8) == Some(&SIGNATURE[..]) {
            break at;
        }
        at = if at == 0 { 512 } else { at * 2 };
        if at >= len {
            return Err(Error::format(format!("{name}: not an HDF5 file (no superblock signature)")));
        }
    };
    let head = window(start, 256)?;
    let mut r = Rd::new(head);
    r.skip(8)?;
    let version = r.u8()?;
    let (base, root) = match version {
        0 | 1 => {
            r.skip(4)?; // free-space, root-group and shared-header versions, reserved
            let (offsets, lengths) = (r.u8()?, r.u8()?);
            check_sizes(offsets, lengths, name)?;
            r.skip(1 + 2 + 2 + 4)?; // reserved, the two group K values, consistency flags
            if version == 1 {
                r.skip(4)?;
            }
            let base = r.u64()?;
            r.skip(24)?; // free-space address, end of file, driver block
            r.skip(8)?; // the root entry's link name offset
            (base, r.u64()?)
        }
        2 | 3 => {
            let (offsets, lengths) = (r.u8()?, r.u8()?);
            check_sizes(offsets, lengths, name)?;
            r.skip(1)?;
            let base = r.u64()?;
            r.skip(16)?; // superblock extension, end of file
            let root = r.u64()?;
            let stored = r.u32()?;
            if lookup3(&head[..r.pos - 4], 0) != stored {
                return Err(Error::format(format!("{name}: the superblock's checksum does not match (damaged file)")));
            }
            (base, root)
        }
        v => return Err(Error::unsupported(format!("{name}: HDF5 superblock version {v}"))),
    };
    // A base address of 0 in a file with a user block means "relative to the superblock".
    let base = if base == 0 { start } else { base };
    let file = File { src, base, name };
    let messages = file.messages(root)?;
    let mut tree = Group { path: "/".into(), attrs: file.attributes(&messages)?, ..Group::default() };
    if let Some(&store) = file.links(&messages)?.get(STORE_GROUP) {
        match file.node(store, &format!("/{STORE_GROUP}"), 1)? {
            Node::Group(g) => {
                tree.groups.insert(STORE_GROUP.to_owned(), g);
            }
            Node::Array(_) => {
                return Err(Error::format(format!("{name}: '/{STORE_GROUP}' must be a group (SPECIFICATIONS.md §4); found a dataset")));
            }
        }
    }
    Ok(tree)
}

fn check_sizes(offsets: u8, lengths: u8, name: &str) -> Result<()> {
    if offsets != 8 || lengths != 8 {
        return Err(Error::unsupported(format!(
            "{name}: an HDF5 file with {offsets}-byte offsets and {lengths}-byte lengths; only 8-byte ones are read"
        )));
    }
    Ok(())
}
