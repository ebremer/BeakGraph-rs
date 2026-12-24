//! Writing the Zarr container through Multara's writer (`multara-zarr`), in
//! the layout of Falcon, which the reference writes with: the same documents,
//! the same chunks, and an archive packed as the reference's Java packs it,
//! byte for byte.
//!
//! A store is built as a directory beside its destination and moved there
//! when it is finished; a ZIP archive is packed from that directory, each file
//! removed once it is in the archive.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use multara_zarr::writer::{ArrayId, ArrayOptions, Compressor, Layout, WriterOptions, ZarrWriter};
use multara_zarr::{DataType, PackOptions, ZipLayout, pack_directory};
use serde_json::{Map, Value};

use super::reader::ZARR_JSON;
use crate::container::source::error_of;
use crate::container::typed::{ElementType, TypedSpec, TypedValues};
use crate::container::write::{AttrValue, Node, NodeKind, Sink, TypedPlace, not_moved, persistently, publish_file, sibling};
use crate::io::Mapped;
use crate::{Error, Result};

/// The most bytes one chunk holds: an array of up to this many is one chunk,
/// a longer one the fewest equal chunks of at most this (SPEC §3a, item 3).
pub const CHUNK_MAX: u64 = 1 << 30;

/// A typed array's raw chunk holds at most this many bytes (the reference's 16 MiB).
const TYPED_CHUNK_MAX: u64 = 1 << 24;

/// How an array of `len` bytes is cut: the bytes a chunk holds, and how many chunks.
pub(crate) fn chunking(len: u64, chunk_max: u64) -> (u64, u64) {
    if len == 0 {
        return (1, 0);
    }
    let count = len.div_ceil(chunk_max);
    (len.div_ceil(count), count)
}

/// The chunk shape of a typed array as the reference's writer makes it, and
/// the inner chunk shape when it is sharded (compressed): whole rows; raw, at
/// most 16 MiB a chunk; sharded, inner chunks of about 1 MiB in shards of about 64 MiB.
pub(crate) fn typed_chunking(spec: &TypedSpec, chunk_max: u64) -> (Vec<u64>, Option<Vec<u64>>) {
    let rows = spec.shape[0].max(1);
    let row_bytes = spec.row_bytes().max(1);
    let mut chunk = spec.shape.clone();
    if spec.compress {
        let sub = rows.min((1 << 20) / row_bytes).max(1);
        let shard = sub * (rows.min(((1u64 << 26) / row_bytes).max(1)) / sub).max(1);
        chunk[0] = sub.max(shard);
        let mut inner = chunk.clone();
        inner[0] = sub;
        (chunk, Some(inner))
    } else {
        chunk[0] = rows.min(chunk_max.min(TYPED_CHUNK_MAX) / row_bytes).max(1);
        (chunk, None)
    }
}

/// Zarr's data type of an element type.
fn data_type(ty: ElementType) -> DataType {
    match ty {
        ElementType::F64 => DataType::Float64,
        ElementType::F32 => DataType::Float32,
        ElementType::I64 => DataType::Int64,
        ElementType::I32 => DataType::Int32,
        ElementType::Bool => DataType::Bool,
        ElementType::U16 => DataType::UInt16,
        ElementType::Str => DataType::String,
    }
}

/// An attribute as JSON.
fn json(value: &AttrValue) -> Value {
    match value {
        AttrValue::I32(v) => Value::from(*v),
        AttrValue::I64(v) => Value::from(*v),
        AttrValue::Str(s) => Value::from(s.as_str()),
    }
}

/// The typed array being written: its rows go to Multara as they come.
struct ZarrTyped {
    id: ArrayId,
    spec: TypedSpec,
    rows: u64,
}

/// A Zarr store being written beside its destination: a directory tree, packed
/// into one archive at the end when the destination is a ZIP file.
pub(crate) struct ZarrSink {
    dest: PathBuf,
    /// The directory the tree is built in.
    tree: PathBuf,
    zip: bool,
    chunk_max: u64,
    writer: ZarrWriter,
    /// The arrays, by path.
    arrays: HashMap<String, ArrayId>,
    typed: Option<ZarrTyped>,
    /// The zstd level of compressed typed arrays; 0, as Falcon writes it, for zstd's default.
    level: i32,
}

impl ZarrSink {
    pub(crate) fn create(dest: &Path, zip: bool) -> Result<Self> {
        if zip {
            if dest.is_dir() {
                return Err(Error::invalid(format!("{} is a directory; a Zarr archive is one file", dest.display())));
            }
        } else if dest.exists() && !replaceable(dest)? {
            return Err(Error::invalid(format!(
                "{} exists and is not a Zarr store: a build replaces only a Zarr store or an empty directory",
                dest.display()
            )));
        }
        let tree = sibling(dest, if zip { ".dir.tmp" } else { ".tmp" });
        if tree.exists() {
            std::fs::remove_dir_all(&tree)?;
        }
        let mut options = WriterOptions::default();
        options.layout = Layout::Falcon;
        options.consolidated = true;
        let writer = ZarrWriter::create_path_with(&tree, options).map_err(|e| error_of(&tree.display().to_string(), &e))?;
        Ok(ZarrSink { dest: dest.to_owned(), tree, zip, chunk_max: CHUNK_MAX, writer, arrays: HashMap::new(), typed: None, level: 0 })
    }

    fn error(&self, e: &multara_core::Error) -> Error {
        error_of(&self.dest.display().to_string(), e)
    }

    /// Adds the byte array at `path` of `len` bytes, every chunk stored, zeros
    /// too, and returns it and the bytes of a chunk.
    fn byte_array(&mut self, path: &str, len: u64) -> Result<(ArrayId, u64, u64)> {
        let (chunk_len, count) = chunking(len, self.chunk_max);
        let mut options = ArrayOptions::new([len], [chunk_len], DataType::UInt8).compressor(Compressor::None);
        options.write_empty_chunks = true;
        let id = self.writer.add_array(path, options).map_err(|e| self.error(&e))?;
        self.arrays.insert(path.to_owned(), id);
        Ok((id, chunk_len, count))
    }
}

impl Sink for ZarrSink {
    fn group(&mut self, path: &str) -> Result<()> {
        self.writer.add_group(path, Map::new()).map_err(|e| self.error(&e))
    }

    fn put_array(&mut self, path: &str, bytes: &[u8]) -> Result<u64> {
        let len = bytes.len() as u64;
        let (id, chunk_len, _) = self.byte_array(path, len)?;
        if len > 0 {
            self.writer.write(id, std::slice::from_ref(&(0..len)), bytes).map_err(|e| self.error(&e))?;
        }
        Ok(chunk_len)
    }

    fn put_array_file(&mut self, path: &str, file: &Path, len: u64) -> Result<u64> {
        let (id, chunk_len, count) = self.byte_array(path, len)?;
        if count == 1 && chunk_len == len {
            // One chunk, the file itself: moved in.
            self.writer.write_encoded_chunk_file(id, &[0], file).map_err(|e| self.error(&e))?;
            return Ok(chunk_len);
        }
        if len > 0 {
            let mapped = Mapped::open(file)?;
            if mapped.len() < len {
                return Err(Error::invalid(format!("{} holds fewer bytes than were written", file.display())));
            }
            let all = 0..len;
            self.writer.write(id, std::slice::from_ref(&all), &mapped.bytes()[..len as usize]).map_err(|e| self.error(&e))?;
        }
        let _ = std::fs::remove_file(file);
        Ok(chunk_len)
    }

    fn typed_begin(&mut self, path: &str, spec: &TypedSpec) -> Result<()> {
        let (chunk, inner) = typed_chunking(spec, self.chunk_max);
        let mut options = ArrayOptions::new(spec.shape.clone(), inner.clone().unwrap_or_else(|| chunk.clone()), data_type(spec.ty));
        options.compressor = Compressor::None;
        if inner.is_some() {
            options = options.shards(chunk).compressor(Compressor::Zstd { level: self.level, checksum: false });
        }
        options.dimension_names = spec.dims.as_ref().map(|dims| dims.iter().map(|d| Some(d.clone())).collect());
        let id = self.writer.add_array(path, options).map_err(|e| self.error(&e))?;
        self.arrays.insert(path.to_owned(), id);
        self.typed = Some(ZarrTyped { id, spec: spec.clone(), rows: 0 });
        Ok(())
    }

    fn typed_append(&mut self, values: &TypedValues) -> Result<()> {
        let t = self.typed.as_mut().expect("a typed array is open");
        let rows = values.len() as u64 / t.spec.row_elements().max(1);
        let ranges: Vec<_> = std::iter::once(t.rows..t.rows + rows).chain(t.spec.shape[1..].iter().map(|&n| 0..n)).collect();
        t.rows += rows;
        let id = t.id;
        let written = match values {
            TypedValues::Str(texts) => self.writer.write_strings(id, &ranges, texts),
            other => {
                // Little-endian as stored, in this machine's order as Multara takes them.
                let mut bytes = other.le_bytes();
                multara_io::ByteOrder::Little.to_native_in_place(&mut bytes, other.element_type().bytes() as usize);
                self.writer.write(id, &ranges, &bytes)
            }
        };
        written.map_err(|e| self.error(&e))
    }

    fn zstd_level(&mut self, level: i32) {
        self.level = level;
    }

    fn typed_end(&mut self) -> Result<TypedPlace> {
        self.typed.take().expect("a typed array is open");
        Ok(TypedPlace::Zarr)
    }

    fn finish(&mut self, nodes: &[Node]) -> Result<()> {
        for node in nodes {
            let attributes: Map<String, Value> = node.attrs.iter().map(|(name, value)| (name.clone(), json(value))).collect();
            match node.kind {
                NodeKind::Group => self.writer.add_group(&node.path, attributes),
                NodeKind::Array { .. } | NodeKind::Typed(_) => {
                    attributes.into_iter().try_for_each(|(name, value)| self.writer.set_attribute(&node.path, name, value))
                }
            }
            .map_err(|e| self.error(&e))?;
        }
        self.writer.finish().map_err(|e| self.error(&e))?;
        if self.zip {
            let archive = sibling(&self.dest, ".tmp");
            let mut options = PackOptions::default();
            options.layout = ZipLayout::Java;
            options.remove = true;
            pack_directory(&self.tree, &archive, &options).map_err(|e| self.error(&e))?;
        }
        Ok(())
    }

    fn publish(&mut self) -> Result<()> {
        if self.zip {
            return publish_file(&sibling(&self.dest, ".tmp"), &self.dest);
        }
        replace_directory(&self.tree, &self.dest).map_err(|e| not_moved(&self.tree, &self.dest, &e))
    }

    fn abort(&mut self) {
        let _ = std::fs::remove_dir_all(&self.tree);
        if self.zip {
            let _ = std::fs::remove_file(sibling(&self.dest, ".tmp"));
        }
    }
}

/// Whether a build may take the place of what is at `dest`: only ever of a
/// Zarr store or an empty directory.
fn replaceable(dest: &Path) -> std::io::Result<bool> {
    Ok(dest.is_dir() && (dest.join(ZARR_JSON).is_file() || std::fs::read_dir(dest)?.next().is_none()))
}

/// Moves the directory `new` to `dest`, in the place of the store there. A
/// directory cannot be renamed onto one that holds anything, so the old one is
/// moved aside first and removed last: whenever this is stopped there is a
/// whole store at `dest`, but between the two renames, when both are beside
/// it. Where the new one cannot be moved the old one is put back, and where
/// that was refused for now all of it is tried again.
fn replace_directory(new: &Path, dest: &Path) -> std::io::Result<()> {
    persistently(|| replace_once(new, dest))
}

fn replace_once(new: &Path, dest: &Path) -> std::io::Result<()> {
    if !dest.exists() {
        return std::fs::rename(new, dest);
    }
    // It may have come there since the build began.
    if !replaceable(dest)? {
        return Err(std::io::Error::new(std::io::ErrorKind::AlreadyExists, "what is there is not a Zarr store"));
    }
    let old = aside(dest)?;
    std::fs::rename(dest, &old)?;
    if let Err(e) = std::fs::rename(new, dest) {
        let _ = persistently(|| std::fs::rename(&old, dest));
        return Err(e);
    }
    // The new store is in its place: what is left of the old one is no failure of this.
    let _ = if old.is_dir() && !old.is_symlink() { std::fs::remove_dir_all(&old) } else { std::fs::remove_file(&old) };
    Ok(())
}

/// A name beside `dest` that nothing has: `.old`, or numbered where a run
/// that was stopped left one.
fn aside(dest: &Path) -> std::io::Result<PathBuf> {
    (0..1000)
        .map(|n| sibling(dest, &if n == 0 { ".old".to_owned() } else { format!(".old{n}") }))
        .find(|old| std::fs::symlink_metadata(old).is_err())
        .ok_or_else(|| std::io::Error::new(std::io::ErrorKind::AlreadyExists, "a thousand stores moved aside are beside it"))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A disk that moves nothing out of a directory for a while, as one of
    /// Windows' does while another program reads a file there.
    #[cfg(unix)]
    #[test]
    fn a_move_that_is_refused_is_tried_again() {
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(format!("beakgraph-zarr-refused-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let (new, dest) = (dir.join("s.zarr.tmp"), dir.join("s.zarr"));
        let allow = |mode: u32| std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(mode)).unwrap();
        for there in [false, true] {
            std::fs::create_dir_all(&new).unwrap();
            std::fs::write(new.join(ZARR_JSON), if there { "new" } else { "old" }).unwrap();
            allow(0o555);
            std::thread::scope(|s| {
                s.spawn(|| {
                    std::thread::sleep(std::time::Duration::from_millis(300));
                    allow(0o755);
                });
                replace_directory(&new, &dest).unwrap();
            });
            assert_eq!(std::fs::read_to_string(dest.join(ZARR_JSON)).unwrap(), if there { "new" } else { "old" });
            assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 1);
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_directory_is_replaced_whole_or_not_at_all() {
        let dir = std::env::temp_dir().join(format!("beakgraph-zarr-replace-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let (new, dest) = (dir.join("s.zarr.tmp"), dir.join("s.zarr"));
        let made = |at: &Path, what: &str| {
            std::fs::create_dir_all(at.join("c")).unwrap();
            std::fs::write(at.join("c/0"), what).unwrap();
            std::fs::write(at.join(ZARR_JSON), "{}").unwrap();
        };
        let holds = |at: &Path| std::fs::read_to_string(at.join("c/0")).unwrap();
        let names = || {
            let mut names: Vec<_> = std::fs::read_dir(&dir).unwrap().map(|e| e.unwrap().file_name().into_string().unwrap()).collect();
            names.sort();
            names
        };
        // Nothing there, then a store.
        for what in ["one", "two"] {
            made(&new, what);
            replace_directory(&new, &dest).unwrap();
            assert_eq!((holds(&dest).as_str(), names()), (what, vec!["s.zarr".to_owned()]));
        }
        // The new one cannot be moved: the old one is where it was.
        assert!(replace_directory(&new, &dest).is_err());
        assert_eq!((holds(&dest).as_str(), names()), ("two", vec!["s.zarr".to_owned()]));
        // What a run that was stopped left aside is another's.
        made(&dir.join("s.zarr.old"), "left");
        made(&new, "three");
        replace_directory(&new, &dest).unwrap();
        assert_eq!((holds(&dest).as_str(), holds(&dir.join("s.zarr.old")).as_str()), ("three", "left"));
        assert_eq!(names(), ["s.zarr", "s.zarr.old"]);
        // What is no store is not replaced, nor moved: a directory of something else, a file.
        for file in [false, true] {
            std::fs::remove_dir_all(&dest).unwrap();
            let kept = if file { dest.clone() } else { dest.join("holiday.jpg") };
            std::fs::create_dir_all(kept.parent().unwrap()).unwrap();
            std::fs::write(&kept, "a day").unwrap();
            made(&new, "four");
            let error = replace_directory(&new, &dest).unwrap_err().to_string();
            assert!(error.contains("not a Zarr store"), "{error}");
            assert_eq!((std::fs::read_to_string(&kept).unwrap().as_str(), holds(&new).as_str()), ("a day", "four"));
            assert_eq!(names(), ["s.zarr", "s.zarr.old", "s.zarr.tmp"]);
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn arrays_are_one_chunk_up_to_the_limit_and_the_fewest_equal_chunks_past_it() {
        assert_eq!(chunking(0, CHUNK_MAX), (1, 0));
        assert_eq!(chunking(1, CHUNK_MAX), (1, 1));
        assert_eq!(chunking(CHUNK_MAX, CHUNK_MAX), (CHUNK_MAX, 1));
        assert_eq!(chunking(CHUNK_MAX + 1, CHUNK_MAX), (CHUNK_MAX / 2 + 1, 2));
        assert_eq!(chunking(23, 8), (8, 3));
        assert_eq!(chunking(25, 8), (7, 4));
    }

    #[test]
    fn an_array_from_a_file_is_cut_as_one_from_memory() {
        let dir = std::env::temp_dir().join(format!("beakgraph-zarr-chunks-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let mut sink = ZarrSink::create(&dir.join("s.zarr"), false).unwrap();
        sink.chunk_max = 10;
        for len in [0usize, 1, 9, 10, 11, 25, 30, 31] {
            let bytes: Vec<u8> = (0..len).map(|i| (i * 7 + 1) as u8).collect();
            let a = sink.put_array(&format!("m{len}"), &bytes).unwrap();
            let file = dir.join(format!("f{len}.bin"));
            std::fs::write(&file, &bytes).unwrap();
            let b = sink.put_array_file(&format!("f{len}"), &file, len as u64).unwrap();
            assert_eq!(a, b, "{len}: the same chunk length");
            assert!(!file.exists(), "the file is taken over");
        }
        sink.writer.finish().unwrap();
        for len in [0usize, 1, 9, 10, 11, 25, 30, 31] {
            let (_, count) = chunking(len as u64, 10);
            for i in 0..count {
                let m = std::fs::read(sink.tree.join(format!("m{len}/c/{i}"))).unwrap();
                let f = std::fs::read(sink.tree.join(format!("f{len}/c/{i}"))).unwrap();
                assert_eq!(m, f, "{len}: chunk {i}");
            }
        }
        let _ = std::fs::remove_dir_all(&dir);
    }
}
