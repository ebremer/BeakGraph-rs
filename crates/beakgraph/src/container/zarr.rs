//! The Zarr container (SPEC §3a): a Zarr v3 hierarchy whose root group holds
//! the `.BG` group, every dataset a 1-dimensional `uint8` array stored
//! uncompressed, so that a chunk's stored value is that part of the dataset's
//! bytes and can be mapped where it lies.

use std::path::{Path, PathBuf};

use serde_json::Value;

use super::write::{AttrValue, Node, NodeKind, Sink, publish_file, sibling};
use super::{Array, Attr, Attrs, Group, STORE_GROUP};
use crate::io::{Data, Mapped};
use crate::{Error, Result};

/// The name of a node's metadata document.
pub const ZARR_JSON: &str = "zarr.json";

/// A Zarr store's keys and their values: a directory tree, or the entries of an archive.
pub trait Keys {
    /// The value of `key`, or `None` when the store does not have it.
    fn get(&self, key: &str) -> Result<Option<Data>>;
    /// The chunk `key` of an array whose chunks hold `len` bytes; a store that
    /// reads chunks lazily (over HTTP) answers without asking. When
    /// `fill_is_zero`, a chunk the store does not hold may read as zeros.
    fn get_chunk(&self, key: &str, len: u64, fill_is_zero: bool) -> Result<Option<Data>> {
        let _ = (len, fill_is_zero);
        self.get(key)
    }
    /// The names directly below the node at `prefix` (no trailing slash) that may be nodes.
    fn children(&self, prefix: &str) -> Result<Vec<String>>;
    /// What the store is, for messages.
    fn describe(&self) -> String;
}

/// A directory store: the key `a/b` is the file `a/b` below the root.
pub struct DirKeys {
    root: PathBuf,
}

impl DirKeys {
    /// The directory store at `root`.
    pub fn new(root: &Path) -> Self {
        DirKeys { root: root.to_owned() }
    }

    fn file(&self, key: &str) -> PathBuf {
        let mut p = self.root.clone();
        p.extend(key.split('/'));
        p
    }
}

impl Keys for DirKeys {
    fn get(&self, key: &str) -> Result<Option<Data>> {
        let file = self.file(key);
        match std::fs::metadata(&file) {
            Ok(m) if m.is_file() => Ok(Some(Mapped::open(&file)?.data())),
            Ok(_) => Ok(None),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(Error::Io(std::io::Error::new(e.kind(), format!("{}: {e}", file.display())))),
        }
    }

    fn children(&self, prefix: &str) -> Result<Vec<String>> {
        let dir = self.file(prefix);
        let mut names = Vec::new();
        for entry in std::fs::read_dir(&dir)? {
            let entry = entry?;
            if entry.file_type()?.is_dir() {
                names.push(entry.file_name().to_string_lossy().into_owned());
            }
        }
        names.sort();
        Ok(names)
    }

    fn describe(&self) -> String {
        self.root.display().to_string()
    }
}

/// Reads the tree of a Zarr store: its root group and, below it, the `.BG`
/// group with everything in it. The rest of the hierarchy is not read.
pub fn read_tree(keys: &dyn Keys) -> Result<Group> {
    let what = keys.describe();
    let Some(root_doc) = keys.get(ZARR_JSON)? else {
        return Err(Error::format(format!("{what}: no {ZARR_JSON} at the root: not a Zarr v3 store (SPECIFICATIONS.md §3a, item 1)")));
    };
    let root_json = parse(&root_doc, &format!("{what}/{ZARR_JSON}"))?;
    expect_node(&root_json, "group", "/")?;
    let mut root = Group { path: "/".into(), attrs: attributes(&root_json), ..Group::default() };

    // The consolidated metadata, when the root carries it, is the whole
    // hierarchy in one document (SPEC §3a, item 7).
    let consolidated = root_json
        .get("consolidated_metadata")
        .filter(|c| c.get("kind").and_then(Value::as_str) == Some("inline"))
        .and_then(|c| c.get("metadata"))
        .and_then(Value::as_object);
    if let Some(metadata) = consolidated {
        if let Some(doc) = metadata.get(STORE_GROUP) {
            let lookup = |path: &str| -> Result<Option<Value>> { Ok(metadata.get(path).cloned()) };
            let children = |path: &str| -> Result<Vec<String>> {
                let below = format!("{path}/");
                Ok(metadata.keys().filter_map(|k| k.strip_prefix(&below)).filter(|rest| !rest.contains('/')).map(str::to_owned).collect())
            };
            let node = read_node(keys, STORE_GROUP, doc.clone(), &lookup, &children)?;
            insert(&mut root, STORE_GROUP, node);
        }
        return Ok(root);
    }

    let lookup = |path: &str| -> Result<Option<Value>> {
        let key = format!("{path}/{ZARR_JSON}");
        match keys.get(&key)? {
            Some(doc) => Ok(Some(parse(&doc, &format!("{what}/{key}"))?)),
            None => Ok(None),
        }
    };
    let children = |path: &str| keys.children(path);
    if let Some(doc) = lookup(STORE_GROUP)? {
        let node = read_node(keys, STORE_GROUP, doc, &lookup, &children)?;
        insert(&mut root, STORE_GROUP, node);
    }
    Ok(root)
}

enum ReadNode {
    Group(Group),
    Array(Array),
}

fn insert(parent: &mut Group, name: &str, node: ReadNode) {
    match node {
        ReadNode::Group(g) => {
            parent.groups.insert(name.to_owned(), g);
        }
        ReadNode::Array(a) => {
            parent.arrays.insert(name.to_owned(), a);
        }
    }
}

fn read_node(
    keys: &dyn Keys,
    path: &str,
    doc: Value,
    lookup: &dyn Fn(&str) -> Result<Option<Value>>,
    children: &dyn Fn(&str) -> Result<Vec<String>>,
) -> Result<ReadNode> {
    let shown = format!("/{path}");
    match doc.get("node_type").and_then(Value::as_str) {
        Some("group") => {
            expect_node(&doc, "group", &shown)?;
            let mut group = Group { path: shown, attrs: attributes(&doc), ..Group::default() };
            for name in children(path)? {
                let child = format!("{path}/{name}");
                // A directory without a zarr.json is not a node (an array's "c" directory, for one).
                if let Some(child_doc) = lookup(&child)? {
                    insert(&mut group, &name, read_node(keys, &child, child_doc, lookup, children)?);
                }
            }
            Ok(ReadNode::Group(group))
        }
        Some("array") => {
            expect_node(&doc, "array", &shown)?;
            let bytes = match byte_array(&doc, &shown) {
                Ok(layout) => Ok(read_chunks(keys, path, &shown, layout)?),
                Err(why) => Err(why),
            };
            Ok(ReadNode::Array(Array { path: shown, attrs: attributes(&doc), bytes }))
        }
        other => {
            Err(Error::format(format!("'{shown}' has node_type {other:?}; a Zarr v3 node is a group or an array (SPECIFICATIONS.md §3a)")))
        }
    }
}

fn parse(doc: &Data, what: &str) -> Result<Value> {
    serde_json::from_slice(&doc.bytes(0..doc.len())?).map_err(|e| Error::format(format!("{what}: not JSON: {e}")))
}

fn expect_node(doc: &Value, node_type: &str, shown: &str) -> Result<()> {
    if doc.get("zarr_format").and_then(Value::as_u64) != Some(3) {
        return Err(Error::format(format!(
            "'{shown}' is not Zarr format 3 (SPECIFICATIONS.md §3a, item 1); found zarr_format {}",
            doc.get("zarr_format").unwrap_or(&Value::Null)
        )));
    }
    if doc.get("node_type").and_then(Value::as_str) != Some(node_type) {
        return Err(Error::format(format!("'{shown}' must be a Zarr {node_type}")));
    }
    Ok(())
}

fn attributes(doc: &Value) -> Attrs {
    let mut attrs = Attrs::new();
    if let Some(map) = doc.get("attributes").and_then(Value::as_object) {
        for (name, value) in map {
            let attr = match value {
                Value::Number(n) if n.is_i64() => Attr::Int(n.as_i64().expect("an i64")),
                Value::String(s) => Attr::Str(s.clone()),
                other => Attr::Other(other.to_string()),
            };
            attrs.insert(name.clone(), attr);
        }
    }
    attrs
}

/// How a byte array is laid out in chunks.
struct ByteLayout {
    len: u64,
    chunk_len: u64,
    separator: String,
    v2_keys: bool,
    fill_is_zero: bool,
}

/// Checks an array's metadata against the byte profile (SPEC §3a, items 2-4).
/// The error is the message a reader of the array's bytes gets.
fn byte_array(doc: &Value, shown: &str) -> std::result::Result<ByteLayout, String> {
    let rule = "(SPECIFICATIONS.md §3a, item 2)";
    let shape = doc.get("shape").and_then(Value::as_array).ok_or_else(|| format!("Array '{shown}' has no shape {rule}"))?;
    let [len] = shape.as_slice() else {
        return Err(format!("Array '{shown}' must be 1-dimensional {rule}; found shape {}", doc["shape"]));
    };
    let len = len.as_u64().ok_or_else(|| format!("Array '{shown}' has shape {} {rule}", doc["shape"]))?;
    match doc.get("data_type").and_then(Value::as_str) {
        Some("uint8" | "int8") => {}
        _ => {
            return Err(format!(
                "Array '{shown}' must hold uint8 elements {rule}; found data_type {}",
                doc.get("data_type").unwrap_or(&Value::Null)
            ));
        }
    }
    let grid = doc.get("chunk_grid").unwrap_or(&Value::Null);
    let chunk_shape = grid.pointer("/configuration/chunk_shape").and_then(Value::as_array);
    let chunk_len = match (grid.get("name").and_then(Value::as_str), chunk_shape.map(Vec::as_slice)) {
        (Some("regular"), Some([c])) => c.as_u64().filter(|&c| c > 0),
        _ => None,
    }
    .ok_or_else(|| format!("Array '{shown}' must have a regular chunk grid of one dimension {rule}; found {grid}"))?;
    let codecs = doc.get("codecs").and_then(Value::as_array).map(Vec::as_slice).unwrap_or(&[]);
    let plain = match codecs {
        [only] => only.get("name").and_then(Value::as_str) == Some("bytes"),
        _ => false,
    };
    if !plain {
        return Err(format!(
            "Array '{shown}' must be stored by the bytes codec alone, uncompressed {rule}; found codecs {}",
            doc.get("codecs").unwrap_or(&Value::Null)
        ));
    }
    let encoding = doc.get("chunk_key_encoding").unwrap_or(&Value::Null);
    let v2_keys = match encoding.get("name").and_then(Value::as_str) {
        Some("default") | None => false,
        Some("v2") => true,
        Some(other) => return Err(format!("Array '{shown}' has chunk_key_encoding '{other}', which is not Zarr v3's default or v2")),
    };
    let separator =
        encoding.pointer("/configuration/separator").and_then(Value::as_str).unwrap_or(if v2_keys { "." } else { "/" }).to_owned();
    let fill_is_zero = match doc.get("fill_value") {
        Some(Value::Number(n)) => n.as_f64() == Some(0.0),
        Some(Value::Bool(b)) => !b,
        _ => false,
    };
    Ok(ByteLayout { len, chunk_len, separator, v2_keys, fill_is_zero })
}

fn read_chunks(keys: &dyn Keys, path: &str, shown: &str, layout: ByteLayout) -> Result<Data> {
    let ByteLayout { len, chunk_len, separator, v2_keys, fill_is_zero } = layout;
    if len == 0 {
        return Ok(Data::empty());
    }
    let count = len.div_ceil(chunk_len);
    let mut chunks = Vec::with_capacity(count as usize);
    for i in 0..count {
        let key = if v2_keys { format!("{path}/{i}") } else { format!("{path}/c{separator}{i}") };
        match keys.get_chunk(&key, chunk_len, fill_is_zero)? {
            Some(chunk) => {
                // Zarr stores every chunk at its full declared length (SPEC §3a, item 3).
                if chunk.len() != chunk_len {
                    return Err(Error::format(format!(
                        "chunk '{key}' of array '{shown}' holds {} bytes where the array declares chunks of {chunk_len} (SPECIFICATIONS.md §3a, item 3)",
                        chunk.len()
                    )));
                }
                chunks.push(chunk);
            }
            None if fill_is_zero => chunks.push(Data::from_vec(vec![0; chunk_len as usize])),
            None => {
                return Err(Error::format(format!(
                    "chunk '{key}' of array '{shown}' is not stored and the array's fill value is not 0 (SPECIFICATIONS.md §3a, item 4)"
                )));
            }
        }
    }
    Data::from_chunks(chunks, chunk_len, len)
}

// ---------------------------------------------------------------------------
// Writing
// ---------------------------------------------------------------------------

/// The most bytes one chunk holds: an array of up to this many is one chunk,
/// a longer one the fewest equal chunks of at most this (SPEC §3a, item 3).
pub const CHUNK_MAX: u64 = 1 << 30;

/// The member the reference writes into a group's document inside the
/// consolidated metadata: its children are listed beside it.
const EMPTY_INLINE: &str = r#"{"kind":"inline","must_understand":false,"metadata":{}}"#;

/// A Zarr store being written beside its destination: a directory tree, packed
/// into one archive at the end when the destination is a ZIP file.
pub(crate) struct ZarrSink {
    dest: PathBuf,
    /// The directory the tree is built in.
    tree: PathBuf,
    zip: bool,
    chunk_max: u64,
}

impl ZarrSink {
    pub(crate) fn create(dest: &Path, zip: bool) -> Result<Self> {
        if zip {
            if dest.is_dir() {
                return Err(Error::invalid(format!("{} is a directory; a Zarr archive is one file", dest.display())));
            }
        } else if dest.exists() {
            // A build only ever replaces a Zarr store or an empty directory.
            let replaceable = dest.is_dir() && (dest.join(ZARR_JSON).is_file() || std::fs::read_dir(dest)?.next().is_none());
            if !replaceable {
                return Err(Error::invalid(format!(
                    "{} exists and is not a Zarr store: a build replaces only a Zarr store or an empty directory",
                    dest.display()
                )));
            }
        }
        let tree = sibling(dest, if zip { ".dir.tmp" } else { ".tmp" });
        if tree.exists() {
            std::fs::remove_dir_all(&tree)?;
        }
        std::fs::create_dir_all(&tree)?;
        Ok(ZarrSink { dest: dest.to_owned(), tree, zip, chunk_max: CHUNK_MAX })
    }

    fn file(&self, key: &str) -> PathBuf {
        let mut p = self.tree.clone();
        p.extend(key.split('/'));
        p
    }

    fn write(&self, key: &str, bytes: &[u8]) -> Result<()> {
        let file = self.file(key);
        if let Some(dir) = file.parent() {
            std::fs::create_dir_all(dir)?;
        }
        std::fs::write(&file, bytes).map_err(|e| Error::Io(std::io::Error::new(e.kind(), format!("{}: {e}", file.display()))))
    }
}

/// How an array of `len` bytes is cut: the bytes a chunk holds, and how many chunks.
pub(crate) fn chunking(len: u64, chunk_max: u64) -> (u64, u64) {
    if len == 0 {
        return (1, 0);
    }
    let count = len.div_ceil(chunk_max);
    (len.div_ceil(count), count)
}

fn json_string(s: &str) -> String {
    serde_json::Value::String(s.to_owned()).to_string()
}

/// A node's `attributes` member: the names in order, as the reference writes them.
fn attributes_json(attrs: &[(String, AttrValue)]) -> String {
    let mut sorted: Vec<&(String, AttrValue)> = attrs.iter().collect();
    sorted.sort_by(|a, b| a.0.encode_utf16().cmp(b.0.encode_utf16()));
    let members: Vec<String> = sorted
        .iter()
        .map(|(name, value)| {
            let value = match value {
                AttrValue::I32(v) => v.to_string(),
                AttrValue::I64(v) => v.to_string(),
                AttrValue::Str(s) => json_string(s),
            };
            format!("{}:{value}", json_string(name))
        })
        .collect();
    format!("{{{}}}", members.join(","))
}

/// A node's `zarr.json`, spelled as the reference's library spells it. A
/// group's document gets `extra` appended as a last member.
fn document(node: &Node, chunk_max: u64, extra: Option<&str>) -> String {
    let attributes = attributes_json(&node.attrs);
    let extra = extra.map(|e| format!(",\"consolidated_metadata\":{e}")).unwrap_or_default();
    match node.kind {
        NodeKind::Group => format!(r#"{{"zarr_format":3,"node_type":"group","attributes":{attributes}{extra}}}"#),
        NodeKind::Array { len, .. } => {
            let (chunk_len, _) = chunking(len, chunk_max);
            format!(
                r#"{{"zarr_format":3,"node_type":"array","shape":[{len}],"data_type":"uint8","chunk_grid":{{"name":"regular","configuration":{{"chunk_shape":[{chunk_len}]}}}},"chunk_key_encoding":{{"name":"default","configuration":{{"separator":"/"}}}},"fill_value":0,"codecs":[{{"name":"bytes"}}],"attributes":{attributes}}}"#
            )
        }
    }
}

/// The order zarr-python, and so the reference, lists paths in its
/// consolidated metadata: by depth, then by the case-folded path, then by the path.
fn consolidated_order(a: &str, b: &str) -> std::cmp::Ordering {
    let depth = |p: &str| p.bytes().filter(|&c| c == b'/').count();
    let fold = |p: &str| p.to_uppercase().to_lowercase();
    depth(a).cmp(&depth(b)).then_with(|| fold(a).cmp(&fold(b))).then_with(|| a.cmp(b))
}

impl Sink for ZarrSink {
    fn put_array(&mut self, path: &str, bytes: &[u8]) -> Result<u64> {
        let (chunk_len, count) = chunking(bytes.len() as u64, self.chunk_max);
        for i in 0..count {
            let start = (i * chunk_len) as usize;
            let end = (start + chunk_len as usize).min(bytes.len());
            let key = format!("{path}/c/{i}");
            if end - start == chunk_len as usize {
                self.write(&key, &bytes[start..end])?;
            } else {
                // Zarr stores every chunk at its full length: the last is padded with zeros.
                let mut padded = bytes[start..end].to_vec();
                padded.resize(chunk_len as usize, 0);
                self.write(&key, &padded)?;
            }
        }
        Ok(chunk_len)
    }

    fn put_array_file(&mut self, path: &str, file: &Path, len: u64) -> Result<u64> {
        use std::io::{Read, Write};
        let (chunk_len, count) = chunking(len, self.chunk_max);
        if count == 1 && chunk_len == len {
            // One chunk, the file itself.
            let target = self.file(&format!("{path}/c/0"));
            if let Some(dir) = target.parent() {
                std::fs::create_dir_all(dir)?;
            }
            if std::fs::rename(file, &target).is_ok() {
                return Ok(chunk_len);
            }
        }
        let mut from = std::io::BufReader::with_capacity(1 << 20, std::fs::File::open(file)?);
        for i in 0..count {
            let target = self.file(&format!("{path}/c/{i}"));
            if let Some(dir) = target.parent() {
                std::fs::create_dir_all(dir)?;
            }
            let mut to = std::io::BufWriter::with_capacity(1 << 20, std::fs::File::create(&target)?);
            let take = chunk_len.min(len - i * chunk_len);
            let copied = std::io::copy(&mut (&mut from).take(take), &mut to)?;
            if copied != take {
                return Err(Error::invalid(format!("{} holds fewer bytes than were written", file.display())));
            }
            // Zarr stores every chunk at its full length: the last is padded with zeros.
            std::io::copy(&mut std::io::repeat(0).take(chunk_len - take), &mut to)?;
            to.flush()?;
        }
        drop(from);
        let _ = std::fs::remove_file(file);
        Ok(chunk_len)
    }

    fn finish(&mut self, nodes: &[Node]) -> Result<()> {
        let mut keys: Vec<String> = Vec::new();
        let mut below_root: Vec<&Node> = nodes.iter().skip(1).collect();
        for node in &below_root {
            let key = format!("{}/{ZARR_JSON}", node.path);
            self.write(&key, document(node, self.chunk_max, None).as_bytes())?;
            keys.push(key);
            if let NodeKind::Array { len, .. } = node.kind {
                let (_, count) = chunking(len, self.chunk_max);
                keys.extend((0..count).map(|i| format!("{}/c/{i}", node.path)));
            }
        }
        // The root's document carries the metadata of the whole hierarchy (SPEC §3a, item 7).
        below_root.sort_by(|a, b| consolidated_order(&a.path, &b.path));
        let members: Vec<String> =
            below_root.iter().map(|n| format!("{}:{}", json_string(&n.path), document(n, self.chunk_max, Some(EMPTY_INLINE)))).collect();
        let consolidated = format!(r#"{{"kind":"inline","must_understand":false,"metadata":{{{}}}}}"#, members.join(","));
        self.write(ZARR_JSON, document(&nodes[0], self.chunk_max, Some(&consolidated)).as_bytes())?;

        if self.zip {
            let archive = sibling(&self.dest, ".tmp");
            keys.sort();
            super::zip::pack(&self.tree, std::iter::once(ZARR_JSON.to_owned()).chain(keys), &archive)?;
            std::fs::remove_dir_all(&self.tree)?;
            publish_file(&archive, &self.dest)
        } else {
            if self.dest.exists() {
                std::fs::remove_dir_all(&self.dest)?;
            }
            std::fs::rename(&self.tree, &self.dest).map_err(|e| {
                Error::Io(std::io::Error::new(
                    e.kind(),
                    format!(
                        "the finished store could not be moved to {} ({e}); it is kept as {}",
                        self.dest.display(),
                        self.tree.display()
                    ),
                ))
            })
        }
    }

    fn abort(&mut self) {
        let _ = std::fs::remove_dir_all(&self.tree);
        if self.zip {
            let _ = std::fs::remove_file(sibling(&self.dest, ".tmp"));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
            let (_, count) = chunking(len as u64, 10);
            for i in 0..count {
                let m = std::fs::read(sink.file(&format!("m{len}/c/{i}"))).unwrap();
                let f = std::fs::read(sink.file(&format!("f{len}/c/{i}"))).unwrap();
                assert_eq!(m, f, "{len}: chunk {i}");
            }
            assert!(!file.exists(), "the file is taken over");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn consolidated_paths_are_listed_by_depth_then_case_folded() {
        let mut paths = vec![
            ".BG/GSPO",
            ".BG/dictionary/langs",
            ".BG",
            ".BG/dictionary",
            ".BG/GPOS",
            ".BG/dictionary/langTags",
            ".BG/dictionary/langDirs",
        ];
        paths.sort_by(|a, b| consolidated_order(a, b));
        assert_eq!(
            paths,
            [".BG", ".BG/dictionary", ".BG/GPOS", ".BG/GSPO", ".BG/dictionary/langDirs", ".BG/dictionary/langs", ".BG/dictionary/langTags"]
        );
    }
}
