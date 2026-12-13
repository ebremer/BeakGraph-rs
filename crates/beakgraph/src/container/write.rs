//! Writing a store into a container.
//!
//! A writer hands over groups, byte arrays and attributes by path; the bytes
//! of an array go to their place as they are given, and the metadata - object
//! headers in HDF5, `zarr.json` documents in Zarr - is written when the store
//! is committed. A store is built beside its destination and moved into place
//! complete: a build that fails, or is dropped without a commit, leaves the
//! destination as it was.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use super::{Container, hdf5, zarr};
use crate::{Error, Result};

/// The value of an attribute a writer sets. HDF5 keeps the width (SPEC §3,
/// item 4 lists which attribute has which); Zarr has one number type.
#[derive(Clone, Debug, PartialEq)]
pub enum AttrValue {
    /// A 32-bit signed integer.
    I32(i32),
    /// A 64-bit signed integer.
    I64(i64),
    /// A string.
    Str(String),
}

impl From<i32> for AttrValue {
    fn from(v: i32) -> Self {
        AttrValue::I32(v)
    }
}

impl From<i64> for AttrValue {
    fn from(v: i64) -> Self {
        AttrValue::I64(v)
    }
}

impl From<&str> for AttrValue {
    fn from(v: &str) -> Self {
        AttrValue::Str(v.to_owned())
    }
}

/// What a node of the tree being written is.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum NodeKind {
    Group,
    /// A byte array of `len` bytes; `place` is the sink's own note of where it put them.
    Array {
        len: u64,
        place: u64,
    },
}

/// One node of the tree being written.
#[derive(Clone, Debug)]
pub(crate) struct Node {
    /// The path below the root, `.BG/dictionary/graphs`; empty for the root.
    pub path: String,
    /// The last segment of the path.
    pub name: String,
    pub kind: NodeKind,
    /// In the order they were set.
    pub attrs: Vec<(String, AttrValue)>,
    /// Indices of the child nodes, in the order they were created.
    pub children: Vec<usize>,
}

/// Where a container puts what a writer hands over.
pub(crate) trait Sink {
    /// Stores the bytes of the array at `path`, and returns the note to keep with the node.
    fn put_array(&mut self, path: &str, bytes: &[u8]) -> Result<u64>;
    /// As [`Sink::put_array`], the bytes the `len` of the file `file`, which
    /// the sink takes over (it is moved or removed).
    fn put_array_file(&mut self, path: &str, file: &Path, len: u64) -> Result<u64>;
    /// Writes the metadata of `nodes` (the root first) and moves the finished store to its destination.
    fn finish(&mut self, nodes: &[Node]) -> Result<()>;
    /// Removes what was built.
    fn abort(&mut self);
}

/// A store being written.
pub struct StoreWriter {
    container: Container,
    nodes: Vec<Node>,
    by_path: HashMap<String, usize>,
    sink: Box<dyn Sink>,
    finished: bool,
}

impl StoreWriter {
    /// Begins a store at `dest`, in the container its name says: `*.zip` a
    /// Zarr archive, `*.zarr` a Zarr directory store, anything else an HDF5
    /// file. A store already there is replaced when this one is committed.
    pub fn create(dest: &Path) -> Result<Self> {
        Self::create_in(dest, Container::for_destination(dest))
    }

    /// Begins a store at `dest` in `container`, whatever `dest` is called.
    pub fn create_in(dest: &Path, container: Container) -> Result<Self> {
        if let Some(parent) = dest.parent().filter(|p| !p.as_os_str().is_empty()) {
            std::fs::create_dir_all(parent)?;
        }
        let sink: Box<dyn Sink> = match container {
            Container::Hdf5 => Box::new(hdf5::Hdf5Sink::create(dest)?),
            Container::Zarr => Box::new(zarr::ZarrSink::create(dest, false)?),
            Container::ZarrZip => Box::new(zarr::ZarrSink::create(dest, true)?),
        };
        let root = Node { path: String::new(), name: String::new(), kind: NodeKind::Group, attrs: Vec::new(), children: Vec::new() };
        Ok(StoreWriter { container, nodes: vec![root], by_path: HashMap::from([(String::new(), 0)]), sink, finished: false })
    }

    /// The container being written.
    pub fn container(&self) -> Container {
        self.container
    }

    /// The node at `path`, its missing parents created as groups; a new node is of `kind`.
    fn node(&mut self, path: &str, kind: NodeKind) -> Result<usize> {
        let path = path.trim_matches('/');
        if let Some(&i) = self.by_path.get(path) {
            let existing = &self.nodes[i].kind;
            if (*existing == NodeKind::Group) != (kind == NodeKind::Group) || kind != NodeKind::Group {
                return Err(Error::invalid(format!("'/{path}' is written twice")));
            }
            return Ok(i);
        }
        let (parent_path, name) = path.rsplit_once('/').unwrap_or(("", path));
        if name.is_empty() {
            return Err(Error::invalid(format!("'{path}' is not a path a node can have")));
        }
        let parent = self.node(parent_path, NodeKind::Group)?;
        if self.nodes[parent].kind != NodeKind::Group {
            return Err(Error::invalid(format!("'/{parent_path}' is an array and cannot hold '{name}'")));
        }
        let i = self.nodes.len();
        self.nodes.push(Node { path: path.to_owned(), name: name.to_owned(), kind, attrs: Vec::new(), children: Vec::new() });
        self.nodes[parent].children.push(i);
        self.by_path.insert(path.to_owned(), i);
        Ok(i)
    }

    /// Creates the group at `path` (`.BG/dictionary`), and the groups above it that are not there yet.
    pub fn group(&mut self, path: &str) -> Result<()> {
        self.node(path, NodeKind::Group).map(|_| ())
    }

    /// Writes the byte array at `path`.
    pub fn array(&mut self, path: &str, bytes: &[u8]) -> Result<()> {
        let i = self.node(path, NodeKind::Array { len: bytes.len() as u64, place: 0 })?;
        let place = self.sink.put_array(&self.nodes[i].path, bytes)?;
        self.nodes[i].kind = NodeKind::Array { len: bytes.len() as u64, place };
        Ok(())
    }

    /// Writes the byte array at `path` from the `len` bytes of the file
    /// `file`, which the store takes over: a writer's array too large to
    /// hold in memory.
    pub fn array_file(&mut self, path: &str, file: &Path, len: u64) -> Result<()> {
        let i = self.node(path, NodeKind::Array { len, place: 0 })?;
        let place = self.sink.put_array_file(&self.nodes[i].path, file, len)?;
        self.nodes[i].kind = NodeKind::Array { len, place };
        Ok(())
    }

    /// Sets the attribute `name` of the group or array at `path`, which must exist.
    pub fn attr(&mut self, path: &str, name: &str, value: impl Into<AttrValue>) -> Result<()> {
        let path = path.trim_matches('/');
        let Some(&i) = self.by_path.get(path) else {
            return Err(Error::invalid(format!("attribute '{name}' set on '/{path}', which was not written")));
        };
        let attrs = &mut self.nodes[i].attrs;
        let value = value.into();
        match attrs.iter_mut().find(|(n, _)| n == name) {
            Some(slot) => slot.1 = value,
            None => attrs.push((name.to_owned(), value)),
        }
        Ok(())
    }

    /// Completes the store: writes its metadata, forces it to disk, and moves
    /// it to its destination.
    pub fn commit(mut self) -> Result<()> {
        self.finished = true;
        let result = self.sink.finish(&self.nodes);
        if result.is_err() {
            self.sink.abort();
        }
        result
    }
}

impl Drop for StoreWriter {
    fn drop(&mut self) {
        if !self.finished {
            self.sink.abort();
        }
    }
}

/// The path a store is built at before it is moved to `dest`: a sibling, so
/// that the move stays on one file system.
pub(crate) fn sibling(dest: &Path, suffix: &str) -> PathBuf {
    let mut name = dest.file_name().map(|n| n.to_os_string()).unwrap_or_default();
    name.push(suffix);
    dest.with_file_name(name)
}

/// Moves the finished file `built` over `dest`.
pub(crate) fn publish_file(built: &Path, dest: &Path) -> Result<()> {
    std::fs::rename(built, dest).map_err(|e| {
        Error::Io(std::io::Error::new(
            e.kind(),
            format!("the finished store could not be moved to {} ({e}); it is kept as {}", dest.display(), built.display()),
        ))
    })
}

/// The value of the integer attribute `name` as HDF5 holds it: the widths the
/// reference writers emit (SPEC §3, item 4). Zarr has one number type.
pub fn integer_attr(name: &str, value: i64) -> AttrValue {
    match name {
        "formatVersion" | "width" | "blockEntries" | "blockSize" | "compression_threshold" => match i32::try_from(value) {
            Ok(v) => AttrValue::I32(v),
            Err(_) => AttrValue::I64(value),
        },
        _ => AttrValue::I64(value),
    }
}

/// Copies the store in `source` to `dest`, in the container `dest`'s name
/// says (or `container`, when given): dataset by dataset, without decoding
/// anything - the same bytes and the same attribute values (SPEC §3a).
pub fn copy_store(source: &super::Store, dest: &Path, container: Option<Container>) -> Result<()> {
    let mut writer = match container {
        Some(c) => StoreWriter::create_in(dest, c)?,
        None => StoreWriter::create(dest)?,
    };
    copy_group(source.store_group()?, &mut writer)?;
    writer.commit()
}

fn copy_attrs(attrs: &super::Attrs, path: &str, writer: &mut StoreWriter) -> Result<()> {
    for (name, value) in attrs {
        match value {
            super::Attr::Int(v) => writer.attr(path, name, integer_attr(name, *v))?,
            super::Attr::Str(s) => writer.attr(path, name, s.as_str())?,
            super::Attr::Other(what) => {
                return Err(Error::unsupported(format!("attribute '{name}' on '{path}' is {what}, which a copy cannot carry")));
            }
        }
    }
    Ok(())
}

fn copy_group(group: &super::Group, writer: &mut StoreWriter) -> Result<()> {
    writer.group(group.path())?;
    copy_attrs(group.attrs(), group.path(), writer)?;
    for (_, array) in group.arrays() {
        let data = array.data()?;
        writer.array(array.path(), &data.bytes(0..data.len())?)?;
        copy_attrs(array.attrs(), array.path(), writer)?;
    }
    for (_, child) in group.groups() {
        copy_group(child, writer)?;
    }
    Ok(())
}
