//! Writing the HDF5 container, through Multara's writer (`multara-hdf5`) in
//! Falcon's layout, as the reference's library lays a store out, byte for byte
//! where the data are the same: a file for HDF5 1.10 (superblock 3), the
//! datasets' bytes first, each as it is given, then the object headers in the
//! order the nodes were made, each group after what is in it, and the
//! superblock last.
//!
//! The typed arrays of `/.BG/arrays` (SPEC §7.6c) are laid out as Falcon lays
//! them: contiguous, placed at their first rows' write; or chunked by whole
//! rows, each chunk shuffled (but for strings) and deflated at level 6, and
//! indexed by a fixed array. Variable-length strings go to global-heap
//! collections of about 1 MiB, each placed when it fills, when a chunk that
//! refers to it is written, or when the file is completed.

use std::fs::File;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use multara_core::{ErrorKind, SampleType};
use multara_hdf5::writer::{AttributeValue, Compressor, DatasetId, DatasetOptions, FileLayout, Hdf5Writer, WriterOptions};

use crate::container::typed::{ElementType, TypedSpec, TypedValues};
use crate::container::write::{AttrValue, Node, NodeKind, Sink, TypedPlace, publish_file, sibling};
use crate::{Error, Result};

/// A byte array from a file is written this many bytes at a time.
const PIECE: usize = 8 << 20;

/// The typed array being written: its dataset, the elements of a row, and the rows written.
struct OpenTyped {
    id: DatasetId,
    ty: ElementType,
    shape: Vec<u64>,
    rows: u64,
}

/// An HDF5 file being written beside its destination.
pub(crate) struct Hdf5Sink {
    dest: PathBuf,
    tmp: PathBuf,
    /// The file, to force it to disk when it is complete.
    file: Option<File>,
    writer: Option<Hdf5Writer>,
    typed: Option<OpenTyped>,
}

/// Multara's error as this crate's.
fn error(e: multara_core::Error) -> Error {
    let message = e.message().to_owned();
    match e.kind() {
        ErrorKind::Io => Error::Io(std::io::Error::other(message)),
        ErrorKind::InvalidArgument | ErrorKind::OutOfBounds => Error::invalid(message),
        ErrorKind::Unsupported => Error::unsupported(message),
        _ => Error::format(message),
    }
}

impl Hdf5Sink {
    pub(crate) fn create(dest: &Path) -> Result<Self> {
        if dest.is_dir() {
            return Err(Error::invalid(format!("{} is a directory; an HDF5 store is one file", dest.display())));
        }
        let tmp = sibling(dest, ".tmp");
        let file =
            File::create(&tmp).map_err(|e| Error::Io(std::io::Error::new(e.kind(), format!("cannot write {}: {e}", tmp.display()))))?;
        let mut options = WriterOptions::default();
        options.layout = FileLayout::Falcon;
        let writer = Hdf5Writer::with_options(Arc::new(file.try_clone()?), options).map_err(error)?;
        Ok(Hdf5Sink { dest: dest.to_owned(), tmp, file: Some(file), writer: Some(writer), typed: None })
    }

    fn writer(&mut self) -> &mut Hdf5Writer {
        self.writer.as_mut().expect("the file is open until it is finished")
    }

    /// Adds the byte array at `path`, of `len` bytes.
    fn byte_array(&mut self, path: &str, len: u64) -> Result<DatasetId> {
        self.writer().add_dataset(path, DatasetOptions::new([len], SampleType::I8)).map_err(error)
    }
}

/// Rows of a chunk as the reference's writer chunks a compressed typed array:
/// whole rows, about 1 MiB a chunk.
pub(crate) fn row_chunk(spec: &TypedSpec) -> Vec<u64> {
    let mut chunk: Vec<u64> = spec.shape.iter().map(|&d| d.max(1)).collect();
    chunk[0] = (spec.shape[0].max(1)).min((1u64 << 20) / spec.row_bytes().max(1)).max(1);
    chunk
}

/// The options of the dataset of a typed array, as Falcon writes it.
fn typed_options(spec: &TypedSpec) -> DatasetOptions {
    let shape = spec.shape.clone();
    let mut options = match spec.ty {
        ElementType::F64 => DatasetOptions::new(shape, SampleType::F64),
        ElementType::F32 => DatasetOptions::new(shape, SampleType::F32),
        ElementType::I64 => DatasetOptions::new(shape, SampleType::I64),
        ElementType::I32 => DatasetOptions::new(shape, SampleType::I32),
        ElementType::U16 => DatasetOptions::new(shape, SampleType::U16),
        ElementType::Bool => DatasetOptions::booleans(shape),
        ElementType::Str => DatasetOptions::texts(shape),
    };
    if spec.compress && spec.elements() > 0 {
        options.chunk_shape = Some(row_chunk(spec));
        options.compressor = Compressor::Deflate { level: 6 };
        // Falcon shuffles the bytes of every element but a string's (and, in its layout, stores
        // every chunk, through every filter).
        options.shuffle = spec.ty != ElementType::Str;
    }
    options
}

/// The elements of `values` as the writer takes them: in the machine's byte order.
fn native_bytes(values: &TypedValues) -> Vec<u8> {
    match values {
        TypedValues::F64(v) => v.iter().flat_map(|x| x.to_ne_bytes()).collect(),
        TypedValues::F32(v) => v.iter().flat_map(|x| x.to_ne_bytes()).collect(),
        TypedValues::I64(v) => v.iter().flat_map(|x| x.to_ne_bytes()).collect(),
        TypedValues::I32(v) => v.iter().flat_map(|x| x.to_ne_bytes()).collect(),
        TypedValues::U16(v) => v.iter().flat_map(|x| x.to_ne_bytes()).collect(),
        TypedValues::Bool(v) => v.iter().map(|&b| u8::from(b)).collect(),
        TypedValues::Str(_) => unreachable!("strings are texts"),
    }
}

/// An attribute's value as HDF5 keeps it: integers of their width, strings of
/// fixed length padded with zeros, as Falcon writes them.
fn attribute(value: &AttrValue) -> AttributeValue {
    match value {
        AttrValue::I32(v) => AttributeValue::Int32(*v),
        AttrValue::I64(v) => AttributeValue::Int(*v),
        AttrValue::Str(s) => AttributeValue::PaddedText(s.clone()),
    }
}

impl Sink for Hdf5Sink {
    fn group(&mut self, path: &str) -> Result<()> {
        self.writer().add_group(path).map_err(error)
    }

    fn put_array(&mut self, path: &str, bytes: &[u8]) -> Result<u64> {
        let id = self.byte_array(path, bytes.len() as u64)?;
        if !bytes.is_empty() {
            let all = 0..bytes.len() as u64;
            self.writer().write(id, std::slice::from_ref(&all), bytes).map_err(error)?;
        }
        Ok(0)
    }

    fn put_array_file(&mut self, path: &str, file: &Path, len: u64) -> Result<u64> {
        let id = self.byte_array(path, len)?;
        let mut from = File::open(file)?;
        let mut piece = vec![0u8; PIECE.min(len as usize)];
        let mut at = 0u64;
        while at < len {
            let n = (len - at).min(PIECE as u64) as usize;
            from.read_exact(&mut piece[..n])
                .map_err(|e| Error::invalid(format!("{} holds fewer than the {len} bytes written: {e}", file.display())))?;
            let rows = at..at + n as u64;
            self.writer().write(id, std::slice::from_ref(&rows), &piece[..n]).map_err(error)?;
            at += n as u64;
        }
        drop(from);
        let _ = std::fs::remove_file(file);
        Ok(0)
    }

    fn typed_begin(&mut self, path: &str, spec: &TypedSpec) -> Result<()> {
        let id = self.writer().add_dataset(path, typed_options(spec)).map_err(error)?;
        self.typed = Some(OpenTyped { id, ty: spec.ty, shape: spec.shape.clone(), rows: 0 });
        Ok(())
    }

    fn typed_append(&mut self, values: &TypedValues) -> Result<()> {
        if values.is_empty() {
            return Ok(());
        }
        let t = self.typed.as_mut().expect("a typed array is open");
        let per: u64 = t.shape[1..].iter().product();
        let rows = values.len() as u64 / per;
        let mut ranges: Vec<_> = t.shape.iter().map(|&n| 0..n).collect();
        ranges[0] = t.rows..t.rows + rows;
        t.rows += rows;
        let (id, ty) = (t.id, t.ty);
        let writer = self.writer.as_mut().expect("the file is open until it is finished");
        let written = match values {
            TypedValues::Str(strings) => writer.write_texts(id, &ranges, strings),
            other => {
                debug_assert_eq!(other.element_type(), ty);
                writer.write(id, &ranges, &native_bytes(other))
            }
        };
        written.map_err(error)
    }

    fn typed_end(&mut self) -> Result<TypedPlace> {
        self.typed.take().expect("a typed array is open");
        Ok(TypedPlace::Hdf5)
    }

    fn finish(&mut self, nodes: &[Node]) -> Result<()> {
        let writer = self.writer.as_mut().expect("finished once");
        for node in nodes {
            if node.kind == NodeKind::Group && !node.path.is_empty() {
                writer.add_group(&node.path).map_err(error)?;
            }
            for (name, value) in &node.attrs {
                writer.set_attribute(&node.path, name, attribute(value)).map_err(error)?;
            }
        }
        writer.finish().map_err(error)?;
        self.writer = None;
        let file = self.file.take().expect("finished once");
        file.sync_all()?;
        Ok(())
    }

    fn publish(&mut self) -> Result<()> {
        publish_file(&self.tmp, &self.dest)
    }

    fn abort(&mut self) {
        self.typed = None;
        self.writer = None;
        self.file = None;
        let _ = std::fs::remove_file(&self.tmp);
    }
}
