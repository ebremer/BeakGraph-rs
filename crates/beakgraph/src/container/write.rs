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
use std::time::{Duration, Instant};

use super::typed::{TypedSpec, TypedValues};
use super::{Container, hdf5, zarr};
use crate::{Error, Result};

/// The value of an attribute a writer sets. HDF5 keeps the width (SPEC §3,
/// item 4 lists which attribute has which); Zarr has one number type.
#[derive(Clone, Debug, PartialEq, Eq)]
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
    /// A typed array (SPEC §7.6c), and where the sink put it.
    Typed(Box<(TypedSpec, TypedPlace)>),
}

/// Where a sink put a typed array.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum TypedPlace {
    /// Not yet written.
    Open,
    /// HDF5: where Multara's writer put it, which it describes itself.
    Hdf5,
    /// Zarr: where Multara's writer put it, which it describes itself.
    Zarr,
}

/// One node of the tree being written.
#[derive(Clone, Debug)]
pub(crate) struct Node {
    /// The path below the root, `.BG/dictionary/graphs`; empty for the root.
    pub path: String,
    pub kind: NodeKind,
    /// In the order they were set.
    pub attrs: Vec<(String, AttrValue)>,
    /// Indices of the child nodes, in the order they were created.
    pub children: Vec<usize>,
}

/// Where a container puts what a writer hands over.
pub(crate) trait Sink {
    /// The group at `path` was created: before what is in it, in the order the writer makes them.
    fn group(&mut self, path: &str) -> Result<()> {
        let _ = path;
        Ok(())
    }
    /// Stores the bytes of the array at `path`, and returns the note to keep with the node.
    fn put_array(&mut self, path: &str, bytes: &[u8]) -> Result<u64>;
    /// As [`Sink::put_array`], the bytes the `len` of the file `file`, which
    /// the sink takes over (it is moved or removed).
    fn put_array_file(&mut self, path: &str, file: &Path, len: u64) -> Result<u64>;
    /// Begins the typed array at `path`; its rows follow ([`Sink::typed_append`]).
    fn typed_begin(&mut self, path: &str, spec: &TypedSpec) -> Result<()>;
    /// The next whole rows of the typed array begun last.
    fn typed_append(&mut self, values: &TypedValues) -> Result<()>;
    /// Ends the typed array begun last, every row written, and says where it is.
    fn typed_end(&mut self) -> Result<TypedPlace>;
    /// The zstd level of the compressed typed arrays to come, where the
    /// container compresses them with zstd (Zarr); others keep their own.
    fn zstd_level(&mut self, level: i32) {
        let _ = level;
    }
    /// Writes the metadata of `nodes` (the root first): the store is whole, beside its destination.
    fn finish(&mut self, nodes: &[Node]) -> Result<()>;
    /// Moves the finished store to its destination. One that cannot be moved
    /// stays where it is, and the error says where.
    fn publish(&mut self) -> Result<()>;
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
    /// The typed array being written, if one is: its node and the rows written so far.
    open_typed: Option<(usize, u64)>,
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
        let root = Node { path: String::new(), kind: NodeKind::Group, attrs: Vec::new(), children: Vec::new() };
        Ok(StoreWriter {
            container,
            nodes: vec![root],
            by_path: HashMap::from([(String::new(), 0)]),
            sink,
            finished: false,
            open_typed: None,
        })
    }

    /// The container being written.
    pub fn container(&self) -> Container {
        self.container
    }

    /// The node at `path`, its missing parents created as groups; a new node is of `kind`.
    fn node(&mut self, path: &str, kind: NodeKind) -> Result<usize> {
        let path = path.trim_matches('/');
        if self.open_typed.is_some() {
            return Err(Error::invalid(format!("'/{path}' is written while a typed array is open")));
        }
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
        if kind == NodeKind::Group {
            self.sink.group(path)?;
        }
        self.nodes.push(Node { path: path.to_owned(), kind, attrs: Vec::new(), children: Vec::new() });
        self.nodes[parent].children.push(i);
        self.by_path.insert(path.to_owned(), i);
        Ok(i)
    }

    /// Compresses the typed arrays written from now on at zstd `level`,
    /// where the container compresses them with zstd (Zarr; HDF5 deflates
    /// them); an error unless it is one of [`crate::bits::zstd::LEVELS`].
    pub fn zstd_level(&mut self, level: i32) -> Result<()> {
        crate::bits::zstd::check_level(level)?;
        self.sink.zstd_level(level);
        Ok(())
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

    /// Begins the typed array at `path` (SPEC §7.6c): its rows follow, a whole
    /// number of them at a time ([`TypedArrayWriter::append`]), and
    /// [`TypedArrayWriter::finish`] ends it. Nothing else is written meanwhile.
    pub fn typed_array(&mut self, path: &str, spec: TypedSpec) -> Result<TypedArrayWriter<'_>> {
        if spec.shape.is_empty() || spec.shape[1..].contains(&0) {
            return Err(Error::invalid(format!("typed array '/{path}' of shape {:?}: rows of at least one element", spec.shape)));
        }
        if let Some(dims) = &spec.dims
            && dims.len() != spec.shape.len()
        {
            return Err(Error::invalid(format!("typed array '/{path}': {} dimension names for rank {}", dims.len(), spec.shape.len())));
        }
        let i = self.node(path, NodeKind::Typed(Box::new((spec.clone(), TypedPlace::Open))))?;
        self.sink.typed_begin(&self.nodes[i].path, &spec)?;
        self.open_typed = Some((i, 0));
        Ok(TypedArrayWriter { w: self })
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
    /// it to its destination. A store that is whole and cannot be moved - its
    /// destination open in another program, on Windows - is kept beside it,
    /// under the name the error gives.
    pub fn commit(mut self) -> Result<()> {
        if let Some((i, _)) = self.open_typed {
            return Err(Error::invalid(format!("typed array '/{}' was never finished", self.nodes[i].path)));
        }
        self.finished = true;
        if let Err(e) = self.sink.finish(&self.nodes) {
            self.sink.abort();
            return Err(e);
        }
        self.sink.publish()
    }
}

/// A typed array being written ([`StoreWriter::typed_array`]).
pub struct TypedArrayWriter<'w> {
    w: &'w mut StoreWriter,
}

impl TypedArrayWriter<'_> {
    fn spec(&self) -> (&TypedSpec, u64) {
        let (i, rows) = self.w.open_typed.expect("open until finished");
        match &self.w.nodes[i].kind {
            NodeKind::Typed(t) => (&t.0, rows),
            _ => unreachable!("a typed node"),
        }
    }

    /// Appends the next whole rows, row-major, of the array's element type.
    pub fn append(&mut self, values: &TypedValues) -> Result<()> {
        let (spec, rows) = self.spec();
        let per = spec.row_elements();
        let n = values.len() as u64;
        if values.element_type() != spec.ty || !n.is_multiple_of(per) || rows + n / per > spec.shape[0] {
            return Err(Error::invalid(format!(
                "{n} {:?} elements appended to a typed array of {:?} {:?} after {rows} rows",
                values.element_type(),
                spec.ty,
                spec.shape
            )));
        }
        let added = n / per;
        self.w.sink.typed_append(values)?;
        if let Some((_, r)) = &mut self.w.open_typed {
            *r += added;
        }
        Ok(())
    }

    /// Ends the array: every row must have been appended. Its attributes are set now, in name order.
    pub fn finish(self) -> Result<()> {
        let (spec, rows) = self.spec();
        if rows != spec.shape[0] {
            return Err(Error::invalid(format!("a typed array of {} rows ended after {rows}", spec.shape[0])));
        }
        let mut attrs = spec.attrs.clone();
        attrs.sort_by(|a, b| a.0.encode_utf16().cmp(b.0.encode_utf16()));
        let place = self.w.sink.typed_end()?;
        let (i, _) = self.w.open_typed.take().expect("open");
        let node = &mut self.w.nodes[i];
        if let NodeKind::Typed(t) = &mut node.kind {
            t.1 = place;
        }
        node.attrs = attrs;
        Ok(())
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

/// The error of a finished store, `built`, that could not be moved to `dest`.
pub(crate) fn not_moved(built: &Path, dest: &Path, e: &std::io::Error) -> Error {
    Error::Io(std::io::Error::new(
        e.kind(),
        format!("the finished store could not be moved to {} ({e}); it is kept as {}", dest.display(), built.display()),
    ))
}

/// How long a move that is refused is tried again.
const REFUSED: Duration = Duration::from_secs(5);

/// Does `moving`, and while it is refused does it again for some seconds: on
/// a Windows disk a file another program has open - one that looks through
/// what was just written - is not moved, nor is a directory that holds it.
pub(crate) fn persistently(moving: impl Fn() -> std::io::Result<()>) -> std::io::Result<()> {
    let began = Instant::now();
    let mut wait = Duration::from_millis(20);
    loop {
        match moving() {
            Err(e) if is_refusal(&e) && began.elapsed() < REFUSED => {
                std::thread::sleep(wait);
                wait = (wait * 2).min(Duration::from_millis(500));
            }
            done => return done,
        }
    }
}

fn is_refusal(e: &std::io::Error) -> bool {
    const SHARING_VIOLATION: i32 = 32;
    e.kind() == std::io::ErrorKind::PermissionDenied || (cfg!(windows) && e.raw_os_error() == Some(SHARING_VIOLATION))
}

/// Moves the finished file `built` over `dest`.
pub(crate) fn publish_file(built: &Path, dest: &Path) -> Result<()> {
    persistently(|| std::fs::rename(built, dest)).map_err(|e| not_moved(built, dest, &e))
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

/// A typed array copied as its values: its type, shape, attributes and layout
/// (raw or compressed) as they are, its dimension names those the store's
/// arrays have when the source keeps none (HDF5).
fn copy_typed(
    group: &super::Group,
    name: &str,
    array: &super::Array,
    typed: &super::typed::TypedArray,
    writer: &mut StoreWriter,
) -> Result<()> {
    let mut attrs = Vec::new();
    for (n, value) in array.attrs() {
        match value {
            super::Attr::Int(v) => attrs.push((n.clone(), AttrValue::I64(*v))),
            super::Attr::Str(s) => attrs.push((n.clone(), AttrValue::Str(s.clone()))),
            super::Attr::Other(what) => {
                return Err(Error::unsupported(format!("attribute '{n}' on '{}' is {what}, which a copy cannot carry", array.path())));
            }
        }
    }
    let dims = typed.dimension_names().map(<[String]>::to_vec).or_else(|| crate::arrays::dimension_names(group, name, typed.shape().len()));
    let spec = TypedSpec { ty: typed.element_type(), shape: typed.shape().to_vec(), dims, attrs, compress: typed.compressed() };
    let rows = typed.rows_len();
    let step = (crate::arrays::PIECE_ELEMENTS / typed.row_elements().max(1)).max(1);
    let mut w = writer.typed_array(array.path(), spec)?;
    let mut at = 0;
    while at < rows {
        let n = step.min(rows - at);
        w.append(&typed.rows(at, n)?)?;
        at += n;
    }
    w.finish()
}

fn copy_group(group: &super::Group, writer: &mut StoreWriter) -> Result<()> {
    writer.group(group.path())?;
    copy_attrs(group.attrs(), group.path(), writer)?;
    for (name, array) in group.arrays() {
        if let Some(typed) = array.typed_array() {
            copy_typed(group, name, array, typed, writer)?;
            continue;
        }
        let data = array.data()?;
        writer.array(array.path(), &data.bytes(0..data.len())?)?;
        copy_attrs(array.attrs(), array.path(), writer)?;
    }
    for (_, child) in group.groups() {
        copy_group(child, writer)?;
    }
    Ok(())
}
