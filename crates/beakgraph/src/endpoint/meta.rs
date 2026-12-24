//! The metadata of a served directory, as the reference keeps it
//! (`LWSMetadataGenerator`, `LWSMetadataRefresher`): a model of its files
//! and directories in the LWS vocabulary, under a canonical base the storage
//! rewrites to the one each client reaches, cached in the directory as
//! `beakgraph.ttl.gz`, and refreshed when the tree changes.

use std::collections::{HashMap, HashSet};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use super::http::civil_from_days;
use super::rdfwrite::{Triple, write_turtle};
use crate::term::{Literal, Term, XSD};

/// The base the model's resources are named under; the storage serves them on its own.
pub const CANONICAL_BASE: &str = "http://localhost:8888/HalcyonStorage";
/// The model's cache in the served directory.
pub const CACHE_FILE_NAME: &str = "beakgraph.ttl.gz";
/// The media type a Zarr store is listed and served as: that of its `zarr.json`.
pub const ZARR_STORE_MEDIA_TYPE: &str = "application/json";
/// The media type of an HDF5 file, as The HDF Group registered it with IANA (2026-03-17).
pub const HDF5_MEDIA_TYPE: &str = "application/vnd.hdfgroup.hdf5";
/// The media type of an HDF4 file, registered with it.
pub const HDF4_MEDIA_TYPE: &str = "application/vnd.hdfgroup.hdf4";
/// What HDF files were typed as before: never registered. A cache that still says so is stale.
const RETIRED_MEDIA_TYPES: [&str; 2] = ["application/x-hdf5", "application/x-hdf"];
/// Top-level names the server's own routes take: not indexed, since a GET could not reach them.
pub const RESERVED_ROOT_NAMES: [&str; 5] = ["description", "description.meta", "sparql", "rdf", "HalcyonStorage"];

/// `https://www.w3.org/ns/lws#`
pub const LWS: &str = "https://www.w3.org/ns/lws#";
const RDF_TYPE: &str = "http://www.w3.org/1999/02/22-rdf-syntax-ns#type";
const OWL_SAME_AS: &str = "http://www.w3.org/2002/07/owl#sameAs";
/// `dcterms:format`, a resource's media type.
pub const FORMAT: &str = "http://purl.org/dc/terms/format";
/// `dcterms:modified`.
pub const MODIFIED: &str = "http://purl.org/dc/terms/modified";
/// `schema:size`, in bytes.
pub const SIZE: &str = "https://schema.org/size";
const LEGACY_AS: &str = "https://www.w3.org/ns/activitystreams#";

/// The prefixes the cache is written with.
pub fn prefixes() -> Vec<(String, String)> {
    [
        ("lws", LWS),
        ("dcterms", "http://purl.org/dc/terms/"),
        ("sdo", "https://schema.org/"),
        ("xsd", XSD),
        ("owl", "http://www.w3.org/2002/07/owl#"),
    ]
    .into_iter()
    .map(|(a, b)| (a.to_owned(), b.to_owned()))
    .collect()
}

static GENERATION: AtomicU64 = AtomicU64::new(1);

/// One snapshot of the metadata: never changed, replaced whole.
#[derive(Debug)]
pub struct Model {
    triples: Vec<Triple>,
    by_subject: HashMap<String, Vec<usize>>,
    mentioned: HashSet<String>,
    /// A number of its own, that views computed from it are kept under.
    pub generation: u64,
}

impl Model {
    /// A model of these statements.
    pub fn new(triples: Vec<Triple>) -> Model {
        let mut by_subject: HashMap<String, Vec<usize>> = HashMap::new();
        let mut mentioned = HashSet::new();
        for (i, (s, _, o)) in triples.iter().enumerate() {
            if let Term::Iri(s) = s {
                by_subject.entry(s.to_string()).or_default().push(i);
                mentioned.insert(s.to_string());
            }
            if let Term::Iri(o) = o {
                mentioned.insert(o.to_string());
            }
        }
        Model { triples, by_subject, mentioned, generation: GENERATION.fetch_add(1, Ordering::SeqCst) }
    }

    /// The model of nothing: what a single-store endpoint's storage serves.
    pub fn empty() -> Model {
        Model::new(Vec::new())
    }

    /// Every statement.
    pub fn triples(&self) -> &[Triple] {
        &self.triples
    }

    /// Whether the model mentions `uri`, as a subject or an object (Jena's `containsResource`).
    pub fn contains(&self, uri: &str) -> bool {
        self.mentioned.contains(uri)
    }

    /// The statements about `uri`: (predicate, object).
    pub fn properties<'a>(&'a self, uri: &str) -> impl Iterator<Item = (&'a Term, &'a Term)> + 'a {
        self.by_subject.get(uri).into_iter().flatten().map(|&i| (&self.triples[i].1, &self.triples[i].2))
    }

    /// The objects of `uri`'s statements with `predicate`.
    pub fn values<'a>(&'a self, uri: &str, predicate: &'a str) -> impl Iterator<Item = &'a Term> + 'a {
        self.properties(uri).filter(move |(p, _)| p.as_iri() == Some(predicate)).map(|(_, o)| o)
    }

    /// The text of the first value of `predicate`: a literal's lexical form, an IRI.
    pub fn text(&self, uri: &str, predicate: &str) -> Option<String> {
        self.values(uri, predicate).next().map(|o| match o {
            Term::Literal(l) => l.lexical().to_owned(),
            Term::Iri(i) => i.to_string(),
            other => other.to_string(),
        })
    }

    /// Whether `uri` is a container.
    pub fn is_container(&self, uri: &str) -> bool {
        self.values(uri, RDF_TYPE).any(|t| t.as_iri() == Some(&format!("{LWS}Container")))
    }

    /// Whether `uri` is of type `class`.
    pub fn has_type(&self, uri: &str, class: &str) -> bool {
        self.values(uri, RDF_TYPE).any(|t| t.as_iri() == Some(class))
    }

    /// A container's members, sorted: pages need an order that holds from request to request.
    pub fn items(&self, uri: &str) -> Vec<String> {
        let mut items: Vec<String> = self.values(uri, &format!("{LWS}items")).filter_map(|t| t.as_iri().map(str::to_owned)).collect();
        items.sort();
        items.dedup();
        items
    }

    /// The fingerprint the reference reads off a model (`modelSignature`): what [`tree_signature`] gives for the tree it describes.
    pub fn signature(&self) -> HashSet<String> {
        let mut signature = HashSet::new();
        if self.triples.iter().any(|(_, p, _)| {
            p.as_iri().is_some_and(|p| ["mediaType", "updated", "totalItems"].iter().any(|l| p == format!("{LEGACY_AS}{l}")))
        }) {
            signature.insert("!legacy-vocabulary".to_owned());
        }
        if self
            .triples
            .iter()
            .any(|(_, p, o)| p.as_iri() == Some(FORMAT) && o.as_literal().is_some_and(|l| RETIRED_MEDIA_TYPES.contains(&l.lexical())))
        {
            signature.insert("!retired-media-type".to_owned());
        }
        let prefix = format!("{CANONICAL_BASE}/");
        for uri in self.by_subject.keys() {
            let Some(rel) = uri.strip_prefix(&prefix) else { continue };
            if self.has_type(uri, &format!("{LWS}DataResource")) {
                let size = self.values(uri, SIZE).next().and_then(|t| t.as_literal().map(|l| l.lexical().to_owned())).unwrap_or_default();
                let modified =
                    self.values(uri, MODIFIED).next().and_then(|t| t.as_literal().map(|l| l.lexical().to_owned())).unwrap_or_default();
                signature.insert(format!("{rel}|{size}|{modified}"));
            }
            if self.is_container(uri) {
                signature.insert(format!("{rel}|dir"));
            }
        }
        signature
    }

    /// The model as Turtle, as the reference writes its cache file
    /// (`model.write(out, "TURTLE")`, Jena's pretty writer), the statements put
    /// in Jena's model in the order the reference's generator adds them.
    pub fn turtle(&self) -> Vec<u8> {
        let mut out = Vec::new();
        let mut triples = self.triples.iter().cloned().map(Ok);
        write_turtle(&mut out, &prefixes(), &mut triples).expect("a Vec takes any bytes");
        out
    }
}

/// A modification time as the reference writes it (`DateTimeFormatter.ISO_INSTANT`
/// in UTC): to the second, or with as many groups of three fraction digits as it needs.
pub fn iso_instant(t: SystemTime) -> String {
    let (secs, nanos) = match t.duration_since(UNIX_EPOCH) {
        Ok(d) => (d.as_secs() as i64, d.subsec_nanos()),
        Err(e) => {
            let d = e.duration();
            let (s, n) = (d.as_secs() as i64, d.subsec_nanos());
            if n == 0 { (-s, 0) } else { (-s - 1, 1_000_000_000 - n) }
        }
    };
    let days = secs.div_euclid(86_400);
    let rem = secs.rem_euclid(86_400);
    let (y, m, d) = civil_from_days(days);
    let fraction = if nanos == 0 {
        String::new()
    } else if nanos % 1_000_000 == 0 {
        format!(".{:03}", nanos / 1_000_000)
    } else if nanos % 1000 == 0 {
        format!(".{:06}", nanos / 1000)
    } else {
        format!(".{nanos:09}")
    };
    let year = if (0..=9999).contains(&y) { format!("{y:04}") } else { format!("{y:+05}") };
    format!("{year}-{m:02}-{d:02}T{:02}:{:02}:{:02}{fraction}Z", rem / 3600, rem % 3600 / 60, rem % 60)
}

/// A media type by file extension, as the reference's `CustomFileTypeDetector` gives it.
pub fn probe_content_type(name: &str) -> Option<&'static str> {
    let ext = name.rsplit_once('.')?.1.to_ascii_lowercase();
    Some(match ext.as_str() {
        "h5" | "hdf5" => HDF5_MEDIA_TYPE,
        "h4" | "hdf" => HDF4_MEDIA_TYPE,
        "json" => "application/json",
        "jsonld" => "application/ld+json",
        "avro" => "application/avro",
        "parquet" => "application/vnd.apache.parquet",
        "ttl" => "text/turtle",
        "nt" => "application/n-triples",
        "nq" => "application/n-quads",
        "trig" => "application/trig",
        "rdf" => "application/rdf+xml",
        "xml" => "application/xml",
        "csv" => "text/csv",
        "tsv" => "text/tab-separated-values",
        "txt" => "text/plain",
        "md" => "text/markdown",
        "html" | "htm" => "text/html",
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "svg" => "image/svg+xml",
        "tif" | "tiff" => "image/tiff",
        "pdf" => "application/pdf",
        "zip" => "application/zip",
        "gz" => "application/gzip",
        _ => return None,
    })
}

/// Whether `name` is a store's: `.h5`, `.hdf5`, `.zarr.zip` (a file) or `.zarr` (a directory).
pub fn is_store_name(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    lower.ends_with(".h5") || lower.ends_with(".hdf5") || lower.ends_with(".zarr") || lower.ends_with(".zarr.zip")
}

/// Whether `dir` is a Zarr store: a directory named `*.zarr` that holds a `zarr.json`.
pub fn is_zarr_store_dir(dir: &Path) -> bool {
    dir.file_name().is_some_and(|n| n.to_string_lossy().to_ascii_lowercase().ends_with(".zarr"))
        && dir.is_dir()
        && dir.join("zarr.json").is_file()
}

/// Whether `path` is a store the endpoint answers SPARQL for.
pub fn is_store(path: &Path) -> bool {
    let Some(name) = path.file_name().map(|n| n.to_string_lossy().to_ascii_lowercase()) else { return false };
    if path.is_dir() {
        return is_zarr_store_dir(path);
    }
    path.is_file() && (name.ends_with(".h5") || name.ends_with(".hdf5") || name.ends_with(".zarr.zip"))
}

fn is_hidden(path: &Path, meta: &std::fs::Metadata) -> bool {
    let _ = (path, meta);
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        if meta.file_attributes() & 0x2 != 0 {
            return true;
        }
    }
    false
}

/// What the tree does not publish: the cache, hidden entries, and top-level
/// entries named like a route of the server.
fn excluded(root: &Path, path: &Path, meta: &std::fs::Metadata, directory: bool) -> bool {
    let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    if !directory && (name == CACHE_FILE_NAME || name == format!("{CACHE_FILE_NAME}.tmp")) {
        return true;
    }
    if name.starts_with('.') || is_hidden(path, meta) {
        return true;
    }
    let top = path.parent().is_some_and(|p| p == root);
    if top && RESERVED_ROOT_NAMES.contains(&name.as_str()) {
        eprintln!("{} is shadowed by a fixed route of the server and is not indexed (rename it to serve it)", path.display());
        return true;
    }
    false
}

fn relative(root: &Path, path: &Path) -> String {
    path.strip_prefix(root).unwrap_or(path).components().map(|c| c.as_os_str().to_string_lossy().into_owned()).collect::<Vec<_>>().join("/")
}

/// What the resource at `path` is named in the model of the tree at `root`.
pub(super) fn http_uri(root: &Path, path: &Path) -> String {
    if path == root { CANONICAL_BASE.to_owned() } else { format!("{CANONICAL_BASE}/{}", relative(root, path)) }
}

/// The `owl:sameAs` of a resource: its file, as the reference spells it.
fn file_uri(path: &Path) -> String {
    format!("file:///{}", path.to_string_lossy().replace('\\', "/"))
}

/// What a tree walk meets: a file or a directory, with its attributes.
enum Entry {
    /// A data resource: a file, or a Zarr store with the attributes of its `zarr.json`.
    Data { path: PathBuf, meta: std::fs::Metadata, zarr: bool },
    /// A directory.
    Container { path: PathBuf, meta: std::fs::Metadata },
}

/// Walks the tree as `Files.walkFileTree` does, without following links,
/// skipping what it cannot read and what is excluded, a Zarr store one entry.
fn walk(root: &Path, dir: &Path, visit: &mut dyn FnMut(Entry)) {
    let entries = match std::fs::read_dir(dir) {
        Ok(e) => e,
        Err(e) => {
            eprintln!("Skipping unreadable entry {} while scanning LWS storage: {e}", dir.display());
            return;
        }
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let Ok(meta) = std::fs::symlink_metadata(&path) else { continue };
        if meta.is_dir() {
            if excluded(root, &path, &meta, true) {
                continue;
            }
            if is_zarr_store_dir(&path)
                && let Ok(doc) = std::fs::metadata(path.join("zarr.json"))
            {
                visit(Entry::Data { path, meta: doc, zarr: true });
                continue;
            }
            visit(Entry::Container { path: path.clone(), meta });
            walk(root, &path, visit);
        } else if !excluded(root, &path, &meta, false) {
            visit(Entry::Data { path, meta, zarr: false });
        }
    }
}

/// Whether a scan of the tree at `root` lists `path`, a file or a directory in
/// it, as [`walk`] goes: none of the directories down to it is left out or a
/// store, and neither is it left out itself.
fn lists(root: &Path, path: &Path) -> bool {
    let Ok(inner) = path.strip_prefix(root) else { return false };
    let mut at = root.to_owned();
    let mut parts = inner.components().peekable();
    while let Some(part) = parts.next() {
        at.push(part);
        let Ok(meta) = std::fs::symlink_metadata(&at) else { return false };
        if excluded(root, &at, &meta, meta.is_dir()) || (parts.peek().is_some() && (!meta.is_dir() || is_zarr_store_dir(&at))) {
            return false;
        }
    }
    true
}

fn modified_of(meta: &std::fs::Metadata) -> String {
    iso_instant(meta.modified().unwrap_or(UNIX_EPOCH))
}

/// The model of the tree at `root` (`generateLWSModel`).
pub fn generate(root: &Path) -> Model {
    let iri = |s: &str| Term::iri(s);
    let mut triples: Vec<Triple> = vec![(iri(CANONICAL_BASE), iri(RDF_TYPE), iri(&format!("{LWS}Container")))];
    let mut totals: HashMap<String, u64> = HashMap::new();
    let mut link = |triples: &mut Vec<Triple>, path: &Path| {
        let parent = path.parent().unwrap_or(root);
        let parent = http_uri(root, parent);
        triples.push((iri(&parent), iri(&format!("{LWS}items")), iri(&http_uri(root, path))));
        *totals.entry(parent).or_default() += 1;
    };
    walk(root, root, &mut |entry| match entry {
        Entry::Data { path, meta, zarr } => {
            let uri = iri(&http_uri(root, &path));
            triples.push((uri.clone(), iri(RDF_TYPE), iri(&format!("{LWS}DataResource"))));
            triples.push((uri.clone(), iri(OWL_SAME_AS), iri(&file_uri(&path))));
            triples.push((uri.clone(), iri(MODIFIED), Term::Literal(Literal::typed(modified_of(&meta), format!("{XSD}dateTime")))));
            triples.push((uri.clone(), iri(SIZE), Term::Literal(Literal::typed(meta.len().to_string(), format!("{XSD}integer")))));
            let format = if zarr {
                ZARR_STORE_MEDIA_TYPE
            } else {
                probe_content_type(&path.file_name().unwrap_or_default().to_string_lossy()).unwrap_or("application/octet-stream")
            };
            triples.push((uri, iri(FORMAT), Term::Literal(Literal::simple(format))));
            link(&mut triples, &path);
        }
        Entry::Container { path, meta } => {
            let uri = iri(&http_uri(root, &path));
            triples.push((uri.clone(), iri(RDF_TYPE), iri(&format!("{LWS}Container"))));
            triples.push((uri.clone(), iri(OWL_SAME_AS), iri(&file_uri(&path))));
            triples.push((uri, iri(MODIFIED), Term::Literal(Literal::typed(modified_of(&meta), format!("{XSD}dateTime")))));
            link(&mut triples, &path);
        }
    });
    for (parent, n) in totals {
        triples.push((
            iri(&parent),
            iri(&format!("{LWS}totalItems")),
            Term::Literal(Literal::typed(n.to_string(), format!("{XSD}nonNegativeInteger"))),
        ));
    }
    Model::new(triples)
}

/// The fingerprint of the model the tree would give (`treeSignature`).
pub fn tree_signature(root: &Path) -> HashSet<String> {
    let mut signature = HashSet::new();
    walk(root, root, &mut |entry| match entry {
        Entry::Data { path, meta, .. } => {
            signature.insert(format!("{}|{}|{}", relative(root, &path), meta.len(), modified_of(&meta)));
        }
        Entry::Container { path, .. } => {
            signature.insert(format!("{}|dir", relative(root, &path)));
        }
    });
    signature
}

/// Writes the model to the cache through a temporary file moved into place.
pub fn write_cache(model: &Model, path: &Path) -> io::Result<()> {
    let tmp = path.with_file_name(format!("{CACHE_FILE_NAME}.tmp"));
    {
        let file = std::fs::File::create(&tmp)?;
        let mut gz = flate2::write::GzEncoder::new(file, flate2::Compression::default());
        gz.write_all(&model.turtle())?;
        gz.finish()?.sync_all()?;
    }
    std::fs::rename(&tmp, path)
}

/// Reads a cache back; `None` when it cannot be read.
pub fn read_cache(path: &Path) -> Option<Model> {
    let mut triples = Vec::new();
    let read = crate::rdf::read_file_with(path, CANONICAL_BASE, &Default::default(), |st| {
        triples.push((st.subject, st.predicate, st.object));
        Ok(())
    });
    read.ok().map(|()| Model::new(triples))
}

/// The cache when it loads, else the tree's model (which it then caches, if it can).
pub fn load_or_generate(root: &Path) -> Model {
    let cache = root.join(CACHE_FILE_NAME);
    if cache.exists() {
        match read_cache(&cache) {
            Some(m) => {
                eprintln!("Loaded LWS metadata from {}", cache.display());
                return m;
            }
            None => {
                eprintln!("Cannot load the LWS metadata cache {}; regenerating it from {}", cache.display(), root.display());
                let _ = std::fs::remove_file(&cache);
            }
        }
    } else {
        eprintln!("{CACHE_FILE_NAME} not found - generating LWS metadata from {}", root.display());
    }
    let model = generate(root);
    match write_cache(&model, &cache) {
        Ok(()) => eprintln!("Generated and cached LWS metadata to {}", cache.display()),
        Err(e) => eprintln!("Serving the generated LWS metadata without caching it: cannot write {} ({e})", cache.display()),
    }
    model
}

/// How long no scan is made on demand after one that changed nothing and did not find its file.
const FRUITLESS: Duration = Duration::from_secs(5);

/// Keeps a directory's metadata in step with its files: a new snapshot when
/// the tree's fingerprint differs from the model's, checked at start, every
/// so often, and when a request names a file the snapshot does not know.
#[derive(Debug)]
pub struct Refresher {
    root: PathBuf,
    current: RwLock<Arc<Model>>,
    /// Held by the scan there is: when the last one a request asked for began
    /// that changed nothing and did not find what it was for.
    scanning: Mutex<Option<(Instant, SystemTime)>>,
    stop: AtomicBool,
}

impl Refresher {
    /// A refresher of the tree at `root`, starting from `initial`.
    pub fn new(root: &Path, initial: Model) -> Arc<Refresher> {
        Arc::new(Refresher {
            root: root.to_owned(),
            current: RwLock::new(Arc::new(initial)),
            scanning: Mutex::new(None),
            stop: AtomicBool::new(false),
        })
    }

    /// The snapshot in force.
    pub fn current(&self) -> Arc<Model> {
        self.current.read().unwrap_or_else(|e| e.into_inner()).clone()
    }

    /// Regenerates the model if the tree changed; true when a new snapshot was published.
    pub fn refresh_if_changed(&self) -> bool {
        let _scan = self.scanning.lock().unwrap_or_else(|e| e.into_inner());
        self.scan()
    }

    /// [`Refresher::refresh_if_changed`], for who holds `scanning`.
    fn scan(&self) -> bool {
        let on_disk = tree_signature(&self.root);
        if on_disk == self.current().signature() {
            return false;
        }
        let fresh = generate(&self.root);
        if let Err(e) = write_cache(&fresh, &self.root.join(CACHE_FILE_NAME)) {
            eprintln!("LWS metadata for {} regenerated, but the cache could not be rewritten: {e}", self.root.display());
        }
        *self.current.write().unwrap_or_else(|e| e.into_inner()) = Arc::new(fresh);
        eprintln!("LWS metadata for {} refreshed: {} entries", self.root.display(), on_disk.len());
        true
    }

    /// A scan for `candidate`, a file on disk a request named, of which `known`
    /// says whether a snapshot has it as it is: none where the snapshot in force
    /// has it, or a scan would leave it out. The file's date does not count: one
    /// moved here keeps its own, and its disk's clock may be behind this one. But
    /// for a while after a scan that was asked for in vain - for a file named in
    /// another case, on a disk that takes any - one is made only for a file newer
    /// than that.
    pub fn refresh_on_demand(&self, candidate: &Path, known: impl Fn(&Model) -> bool) -> bool {
        if known(&self.current()) || !lists(&self.root, candidate) {
            return false;
        }
        let mut fruitless = self.scanning.lock().unwrap_or_else(|e| e.into_inner());
        // Another request's scan may have found it meanwhile.
        if known(&self.current()) {
            return false;
        }
        let modified = std::fs::metadata(candidate).and_then(|m| m.modified()).unwrap_or(UNIX_EPOCH);
        if fruitless.is_some_and(|(at, clock)| at.elapsed() < FRUITLESS && modified < clock) {
            return false;
        }
        let began = (Instant::now(), SystemTime::now());
        let changed = self.scan();
        *fruitless = (!changed && !known(&self.current())).then_some(began);
        changed
    }

    /// Scans every `interval` on a thread of its own, until [`Refresher::close`].
    pub fn start(self: &Arc<Self>, interval: Duration) {
        if interval.is_zero() {
            return;
        }
        let me = self.clone();
        let _ = std::thread::Builder::new().name("lws-metadata-refresh".into()).spawn(move || {
            let step = Duration::from_millis(200);
            let mut waited = Duration::ZERO;
            while !me.stop.load(Ordering::SeqCst) {
                std::thread::sleep(step);
                waited += step;
                if waited >= interval {
                    waited = Duration::ZERO;
                    me.refresh_if_changed();
                }
            }
        });
    }

    /// Stops the periodic scan.
    pub fn close(&self) {
        self.stop.store(true, Ordering::SeqCst);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn instants_are_written_as_java_writes_them() {
        let at = |s: u64, n: u32| iso_instant(UNIX_EPOCH + Duration::new(s, n));
        assert_eq!(at(0, 0), "1970-01-01T00:00:00Z");
        assert_eq!(at(1_765_560_000, 640_000_000), "2025-12-12T17:20:00.640Z");
        assert_eq!(at(1_765_560_000, 640_123_000), "2025-12-12T17:20:00.640123Z");
        assert_eq!(at(1_765_560_000, 640_123_400), "2025-12-12T17:20:00.640123400Z");
    }

    #[test]
    fn a_tree_and_its_model_have_one_fingerprint() {
        let dir = std::env::temp_dir().join(format!("beakgraph-meta-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("sub/deeper")).unwrap();
        std::fs::create_dir_all(dir.join(".hidden")).unwrap();
        std::fs::create_dir_all(dir.join("a.zarr/c")).unwrap();
        std::fs::write(dir.join("a.zarr/zarr.json"), "{}").unwrap();
        std::fs::write(dir.join("a.zarr/c/0"), "x").unwrap();
        std::fs::write(dir.join("x.ttl"), "<a> <b> <c> .").unwrap();
        std::fs::write(dir.join("sub/y.h5"), "y").unwrap();
        std::fs::write(dir.join("sparql"), "shadowed").unwrap();
        std::fs::write(dir.join(CACHE_FILE_NAME), "not a cache").unwrap();
        let model = generate(&dir);
        assert_eq!(model.signature(), tree_signature(&dir));
        let root = CANONICAL_BASE;
        assert_eq!(model.items(root), [format!("{root}/a.zarr"), format!("{root}/sub"), format!("{root}/x.ttl")]);
        assert_eq!(model.text(&format!("{root}/x.ttl"), FORMAT).as_deref(), Some("text/turtle"));
        assert_eq!(model.text(&format!("{root}/a.zarr"), FORMAT).as_deref(), Some(ZARR_STORE_MEDIA_TYPE));
        assert_eq!(model.text(&format!("{root}/sub"), &format!("{LWS}totalItems")).as_deref(), Some("2"));
        // The cache reads back to the same fingerprint.
        write_cache(&model, &dir.join(CACHE_FILE_NAME)).unwrap();
        let back = read_cache(&dir.join(CACHE_FILE_NAME)).unwrap();
        assert_eq!(back.signature(), model.signature());
        assert_eq!(back.triples().len(), model.triples().len());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// A file is found whatever its date says, once, and what a scan leaves out asks for none.
    #[test]
    fn a_request_finds_a_file_the_snapshot_does_not_have() {
        let dir = std::env::temp_dir().join(format!("beakgraph-demand-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("sub/a.zarr/c")).unwrap();
        std::fs::write(dir.join("sub/a.zarr/zarr.json"), "{}").unwrap();
        std::fs::write(dir.join("sub/a.zarr/c/0"), "x").unwrap();
        let refresher = Refresher::new(&dir, generate(&dir));
        // As moved here, with the date it had, long before the last scan.
        let moved = |name: &str| {
            let file = std::fs::File::create(dir.join(name)).unwrap();
            file.set_modified(UNIX_EPOCH + Duration::from_secs(1_000_000_000)).unwrap();
        };
        let ask = |name: &str| {
            let path = dir.join(name);
            let uri = http_uri(&dir, &path);
            let scanned = refresher.refresh_on_demand(&path, |m| m.contains(&uri));
            (scanned, refresher.current().contains(&uri))
        };
        for name in ["old.txt", "sub/older.txt"] {
            assert_eq!(ask(name), (false, false), "{name}: not there yet");
            moved(name);
            assert_eq!(ask(name), (true, true), "{name}");
            assert_eq!(ask(name), (false, true), "{name}: known");
        }
        std::fs::create_dir(dir.join("new")).unwrap();
        assert_eq!(ask("new"), (true, true), "a directory");
        // What is not listed: hidden, the cache, a file of a store, a route's name.
        for (name, listed) in [
            (".hidden", false),
            (CACHE_FILE_NAME, false),
            ("rdf", false),
            ("sub/a.zarr/c/0", false),
            ("sub/a.zarr", true),
            ("sub/rdf", true),
        ] {
            if !dir.join(name).exists() {
                std::fs::write(dir.join(name), "x").unwrap();
            }
            assert_eq!(lists(&dir, &dir.join(name)), listed, "{name}");
        }
        assert!(!lists(&dir, &dir.join("none")) && !lists(&dir, Path::new("elsewhere")));
        assert_eq!(ask("sub/rdf"), (true, true));
        // One that changed while it was looked for: the scan was not in vain.
        let vain = || refresher.scanning.lock().unwrap().is_some();
        moved("grows.txt");
        assert!(refresher.refresh_on_demand(&dir.join("grows.txt"), |_| false) && !vain());
        // After one in vain, none for a while but for a newer file, and then again.
        assert!(!refresher.refresh_on_demand(&dir.join("old.txt"), |_| false) && vain());
        moved("late.txt");
        assert_eq!(ask("late.txt"), (false, false));
        let new = std::fs::File::create(dir.join("newer.txt")).unwrap();
        new.set_modified(SystemTime::now() + Duration::from_secs(10)).unwrap();
        assert_eq!(ask("newer.txt"), (true, true));
        assert!(refresher.current().contains(&http_uri(&dir, &dir.join("late.txt"))) && !vain());
        moved("later.txt");
        *refresher.scanning.lock().unwrap() = Instant::now().checked_sub(FRUITLESS).map(|at| (at, SystemTime::now()));
        assert_eq!(ask("later.txt"), (true, true));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_cache_with_a_retired_media_type_is_stale() {
        let dir = std::env::temp_dir().join(format!("beakgraph-meta-types-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        for name in ["a.h5", "B.HDF5", "old.hdf", "old.h4"] {
            std::fs::write(dir.join(name), "x").unwrap();
        }
        let format = |m: &Model, name: &str| m.text(&format!("{CANONICAL_BASE}/{name}"), FORMAT).unwrap();
        let model = generate(&dir);
        assert_eq!((format(&model, "a.h5"), format(&model, "B.HDF5")), (HDF5_MEDIA_TYPE.into(), HDF5_MEDIA_TYPE.into()));
        assert_eq!((format(&model, "old.hdf"), format(&model, "old.h4")), (HDF4_MEDIA_TYPE.into(), HDF4_MEDIA_TYPE.into()));
        // The cache an earlier version wrote: the same tree, its HDF5 files typed as before.
        let before = model.triples().iter().cloned().map(|(s, p, o)| {
            let was = o.as_literal().is_some_and(|l| l.lexical() == HDF5_MEDIA_TYPE);
            (s, p, if was { Term::Literal(Literal::simple("application/x-hdf5")) } else { o })
        });
        let cache = dir.join(CACHE_FILE_NAME);
        write_cache(&Model::new(before.collect()), &cache).unwrap();
        let refresher = Refresher::new(&dir, load_or_generate(&dir));
        assert_eq!(format(&refresher.current(), "a.h5"), "application/x-hdf5");
        assert!(refresher.refresh_if_changed(), "written again, though no file changed");
        assert_eq!(format(&refresher.current(), "a.h5"), HDF5_MEDIA_TYPE);
        assert_eq!(format(&read_cache(&cache).unwrap(), "a.h5"), HDF5_MEDIA_TYPE);
        assert!(!refresher.refresh_if_changed(), "once");
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
