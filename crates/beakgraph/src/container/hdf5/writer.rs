//! Writing the HDF5 container, as the reference's library (Falcon) lays a
//! store out: a version-3 superblock; the datasets' bytes first, each as it
//! is given; then a version-2 object header for every dataset and group, the
//! groups holding their links as link messages; the superblock completed last.

use std::fs::File;
use std::io::{BufWriter, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

use super::checksum::lookup3;
use super::{SIGNATURE, UNDEFINED};
use crate::container::write::{AttrValue, Node, NodeKind, Sink, publish_file, sibling};
use crate::{Error, Result};

/// Bytes of a version-2/3 superblock with 8-byte offsets and lengths.
const SUPERBLOCK_LEN: u64 = 48;

/// An HDF5 file being written beside its destination.
pub(crate) struct Hdf5Sink {
    dest: PathBuf,
    tmp: PathBuf,
    file: Option<BufWriter<File>>,
    /// Where the next byte goes.
    pos: u64,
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
        Ok(Hdf5Sink { dest: dest.to_owned(), tmp, file: Some(file), pos: SUPERBLOCK_LEN })
    }

    fn out(&mut self) -> &mut BufWriter<File> {
        self.file.as_mut().expect("the file is open until it is finished")
    }

    /// Pads the file to a multiple of 8 bytes, so that what follows is aligned.
    fn align(&mut self) -> Result<()> {
        let pad = (8 - self.pos % 8) % 8;
        self.out().write_all(&[0u8; 8][..pad as usize])?;
        self.pos += pad;
        Ok(())
    }

    /// Writes `bytes` at the next aligned position and returns its address.
    fn append(&mut self, bytes: &[u8]) -> Result<u64> {
        self.align()?;
        let at = self.pos;
        self.out().write_all(bytes)?;
        self.pos += bytes.len() as u64;
        Ok(at)
    }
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
            // A fixed-length, null-terminated UTF-8 string: the value and its terminator.
            let mut d = [0u8; 8];
            d[0] = 0x13; // version 1, class 3 (string)
            d[1] = 0x10; // null-terminated, UTF-8
            d[4..8].copy_from_slice(&(s.len() as u32 + 1).to_le_bytes());
            (d.to_vec(), [s.as_bytes(), &[0]].concat())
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
        self.align()?;
        let at = self.pos;
        let mut from = std::fs::File::open(file)?;
        let copied = std::io::copy(&mut (&mut from).take(len), self.out())?;
        if copied != len {
            return Err(Error::invalid(format!("{} holds {copied} bytes where {len} were written", file.display())));
        }
        self.pos += len;
        drop(from);
        let _ = std::fs::remove_file(file);
        Ok(at)
    }

    fn finish(&mut self, nodes: &[Node]) -> Result<()> {
        // Children before parents: a group's links hold its children's addresses.
        // A node's index is above its parent's, so the reverse order does it.
        let mut addresses = vec![UNDEFINED; nodes.len()];
        for (i, node) in nodes.iter().enumerate().rev() {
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
        self.align()?;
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
        file.seek(SeekFrom::Start(0))?;
        file.write_all(&superblock)?;
        file.sync_all()?;
        drop(file);
        publish_file(&self.tmp, &self.dest)
    }

    fn abort(&mut self) {
        self.file = None;
        let _ = std::fs::remove_file(&self.tmp);
    }
}
