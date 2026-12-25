//! From RDF documents to a store: what `beakgraph -src ... -dest ...` does.

use std::path::Path;

use crate::Result;
use crate::container::Container;
use crate::ingest::Normalizer;
use crate::iri;
use crate::rdf::{self, ReadOptions};
use crate::term::Quad;
use crate::void::{VOID_DATASET_IRI, VoidMode, VoidStats};
use crate::writer::{DiskOptions, DiskStoreBuilder, StoreBuilder};

pub use crate::arrays::{ArrayOptions, TimeUnit};

/// What a conversion read and wrote.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct Converted {
    /// Statements read from the sources.
    pub source_quads: u64,
    /// The format version of the store (SPEC §4.1): with rdf-array off
    /// [`crate::NO_RDF_ARRAY_FORMAT_VERSION`], with it on [`crate::FORMAT_VERSION`]
    /// or [`crate::ARRAYS_ONLY_FORMAT_VERSION`], and either way
    /// [`crate::TIMELINE_FORMAT_VERSION`], which builds before v9 refuse, for
    /// dates or times of several timezones that no earlier version can hold.
    pub format_version: u32,
}

/// The base IRI a document is parsed against (SPEC §9.2). A build from one
/// document uses the sentinel base. In a merge each document is parsed
/// against the sentinel directory plus its own path below `root` - the
/// sources' common directory when there is none - so that `<>` in `a/x.ttl`
/// is stored as `a/x.ttl` and the documents' equal relative references stay
/// the different resources they are.
#[doc(hidden)]
pub fn parse_base(source: &Path, sources: &[&Path], root: Option<&Path>) -> String {
    if sources.len() <= 1 {
        return iri::sentinel_base();
    }
    let absolute = |p: &Path| std::path::absolute(p).unwrap_or_else(|_| p.to_owned());
    let root = match root {
        Some(r) => absolute(r),
        None => {
            // The deepest directory that holds every source.
            let mut common: Option<std::path::PathBuf> = None;
            for s in sources {
                let dir = absolute(s).parent().map(Path::to_owned).unwrap_or_default();
                common = Some(match common {
                    None => dir,
                    Some(mut c) => {
                        while !dir.starts_with(&c) && c.pop() {}
                        c
                    }
                });
            }
            common.unwrap_or_default()
        }
    };
    let source = absolute(source);
    let relative = source.strip_prefix(&root).unwrap_or_else(|_| Path::new(source.file_name().unwrap_or_default()));
    let segments: Vec<String> = relative.components().map(|c| encode_path_segment(&c.as_os_str().to_string_lossy())).collect();
    format!("{}{}", iri::sentinel_dir(), segments.join("/"))
}

/// A file name as a path segment of an IRI: what a segment may not hold is percent-encoded.
fn encode_path_segment(segment: &str) -> String {
    let mut out = String::with_capacity(segment.len());
    for c in segment.chars() {
        if !c.is_ascii() || c.is_ascii_alphanumeric() || "-._~!$&'()*+,;=:@".contains(c) {
            out.push(c);
        } else {
            out.push_str(&format!("%{:02X}", c as u32));
        }
    }
    out
}

/// Builds one store at `dest` from the documents `sources`: each a document
/// of its own, so that blank node labels of one do not meet another's (SPEC
/// §9.4). `root` is the directory a merge's documents are relative to (the
/// `-src` of the command line). The container is the one `dest`'s name says,
/// unless `container` does.
pub fn convert(sources: &[&Path], root: Option<&Path>, dest: &Path, container: Option<Container>) -> Result<Converted> {
    convert_with(sources, root, dest, container, &BuildOptions::default())
}

/// What a build writes besides the dataset: the reference's optional structures.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct BuildOptions {
    /// Read and store RDF-array sequences (`-rdfarray true`): a collection
    /// `( 1 2 )` of Turtle, TriG, N-Triples or N-Quads is one term, and the
    /// store is format v7 (SPEC §7.6b). Off, the default, a Turtle or TriG
    /// collection is an `rdf:first` / `rdf:rest` list, N-Triples and N-Quads
    /// refuse one, and the store is format v6, which builds before v7 read.
    /// `sequence_index` and `arrays` need it on.
    pub rdf_array: bool,
    /// The element index of the sequences (`-seqindex`, SPEC §7.6d).
    pub sequence_index: bool,
    /// The VoID statistics graph, counted so (`-void`, `-voidsketch`, SPEC §10.1).
    pub void: Option<VoidMode>,
    /// The `sd:Dataset` the statistics describe (`-voidbase`); [`VOID_DATASET_IRI`] when `None`.
    pub void_base: Option<String>,
    /// Threads to build with (`-cores`); 0, the default, for all the
    /// processors. The store is the same, byte for byte, whatever the number.
    pub threads: usize,
    /// Sort on disk, with bounded memory (`-method 1/4/5`), rather than in
    /// memory. The store is the same, byte for byte.
    pub disk: Option<DiskOptions>,
    /// The spatial index of the WKT literals (`-spatial`, SPEC §10.2):
    /// their Hilbert cells, in the graph `urn:x-beakgraph:Spatial`.
    pub spatial: bool,
    /// With `spatial`, the 2-D shape features of each polygon (`-features`,
    /// SPEC §10 (D)), in the default graph: informational.
    pub features: bool,
    /// The native arrays (`-arrays` and its settings, SPEC §7.6c, §7.6e).
    pub arrays: Option<crate::arrays::ArrayOptions>,
    /// The zstd level of the string dictionaries' long fragments (SPEC §5.4)
    /// and, in Zarr, of the compressed typed arrays (`-zstd-level`): 1, the
    /// fastest, to 22, the smallest ([`crate::bits::zstd::LEVELS`]); `None`,
    /// the default, is zstd's default, 3. The store reads the same at any
    /// level; the reference reads it too.
    pub zstd_level: Option<i32>,
}

/// One engine or the other, behind the calls a build makes.
enum Builder {
    Memory(Box<StoreBuilder>),
    Disk(Box<DiskStoreBuilder>),
}

impl Builder {
    fn add(&mut self, quad: &Quad) -> Result<()> {
        match self {
            Builder::Memory(b) => {
                b.add(quad);
                Ok(())
            }
            Builder::Disk(b) => b.add(quad),
        }
    }

    fn add_derived(&mut self, quad: &Quad) -> Result<()> {
        match self {
            Builder::Memory(b) => {
                b.add_derived(quad);
                Ok(())
            }
            Builder::Disk(b) => b.add_derived(quad),
        }
    }

    /// The quads added, but for the derived ones.
    fn source_quads(&self) -> u64 {
        match self {
            Builder::Memory(b) => b.source_quads(),
            Builder::Disk(b) => b.source_quads(),
        }
    }

    /// Writes the store: its format version.
    fn write(self, dest: &Path, container: Container) -> Result<u32> {
        match self {
            Builder::Memory(b) => b.write_versioned(dest, container),
            Builder::Disk(b) => b.write_versioned(dest, container),
        }
    }
}

/// [`convert`], with `options`.
pub fn convert_with(
    sources: &[&Path],
    root: Option<&Path>,
    dest: &Path,
    container: Option<Container>,
    options: &BuildOptions,
) -> Result<Converted> {
    crate::writer::check_rdf_array(options.rdf_array, options.sequence_index, options.arrays.is_some())?;
    options.zstd_level.map(crate::bits::zstd::check_level).transpose()?;
    // On disk, a document's table of blank nodes may go to disk too.
    let mut normalizer = match &options.disk {
        None => Normalizer::new(),
        Some(disk) => {
            let near = dest.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or(Path::new("."));
            std::fs::create_dir_all(near)?;
            Normalizer::spilling(disk.workdir.as_deref().unwrap_or(near), disk.spill_bytes as u64)
        }
    };
    let mut builder = match &options.disk {
        None => Builder::Memory(Box::new(
            StoreBuilder::new()
                .rdf_array(options.rdf_array)
                .sequence_index(options.sequence_index)
                .threads(options.threads)
                .arrays(options.arrays.clone())
                .zstd_level(options.zstd_level),
        )),
        Some(disk) => {
            let near = dest.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or(Path::new("."));
            std::fs::create_dir_all(near)?;
            Builder::Disk(Box::new(
                DiskStoreBuilder::new(near, disk.clone(), options.sequence_index, options.threads)?
                    .rdf_array(options.rdf_array)
                    .arrays(options.arrays.clone())
                    .zstd_level(options.zstd_level),
            ))
        }
    };
    let mut stats = options.void.map(|mode| VoidStats::new(mode, options.void_base.as_deref().unwrap_or(VOID_DATASET_IRI)));
    let mut document = None;
    let read = ReadOptions { rdf_array: options.rdf_array, threads: crate::par::threads(options.threads) };
    read_documents(sources, root, &read, |i, st| {
        if document != Some(i) {
            // Each document's blank node labels are its own (SPEC §9.4).
            normalizer.new_document();
            document = Some(i);
        }
        let quad = normalizer.quad(st.graph, st.subject, st.predicate, st.object)?;
        if let Some(stats) = &mut stats {
            stats.add(&quad);
        }
        builder.add(&quad)?;
        if options.spatial {
            for derived in crate::spatial::index_quads(&quad) {
                builder.add_derived(&derived)?;
            }
            if options.features {
                for derived in crate::spatial::features::feature_quads(&quad) {
                    builder.add_derived(&derived)?;
                }
            }
        }
        Ok(())
    })?;
    let source_quads = builder.source_quads();
    if let Some(stats) = stats {
        for quad in stats.quads() {
            builder.add_derived(&quad)?;
        }
    }
    let format_version = builder.write(dest, container.unwrap_or_else(|| Container::for_destination(dest)))?;
    Ok(Converted { source_quads, format_version })
}

/// Statements a batch, from a document parsed ahead.
const BATCH: usize = 4096;

/// Reads the documents `sources`, in their order, handing `sink` each
/// statement with the index of its document, on this thread, as one thread
/// reading them in turn would. On several threads (`options`) one N-Triples or
/// N-Quads document is parsed in pieces at once ([`rdf::read_file_with`]), and
/// several documents are parsed at once, each a thread, up to a few batches
/// ahead of `sink`; the first error in the documents' order is the one given.
#[doc(hidden)]
pub fn read_documents(
    sources: &[&Path],
    root: Option<&Path>,
    options: &ReadOptions,
    mut sink: impl FnMut(usize, rdf::ntriples::Statement) -> Result<()>,
) -> Result<()> {
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::sync::mpsc::{Receiver, SyncSender, sync_channel};
    let threads = options.threads;
    if threads <= 1 || sources.len() == 1 {
        for (i, source) in sources.iter().enumerate() {
            rdf::read_file_with(source, &parse_base(source, sources, root), options, |st| sink(i, st))?;
        }
        return Ok(());
    }
    // Each document on one thread, of several at once.
    let each = &ReadOptions { threads: 1, ..*options };
    type Batch = Result<Vec<rdf::ntriples::Statement>>;
    type Senders = Vec<Mutex<Option<SyncSender<Batch>>>>;
    let (senders, receivers): (Senders, Vec<Receiver<Batch>>) = sources
        .iter()
        .map(|_| {
            let (tx, rx) = sync_channel::<Batch>(4);
            (Mutex::new(Some(tx)), rx)
        })
        .unzip();
    let (next, stop) = (AtomicUsize::new(0), AtomicBool::new(false));
    std::thread::scope(|scope| {
        for _ in 0..threads.min(sources.len()) {
            scope.spawn(|| {
                while !stop.load(Ordering::Relaxed) {
                    let i = next.fetch_add(1, Ordering::Relaxed);
                    let Some(source) = sources.get(i) else { break };
                    let tx = senders[i].lock().unwrap_or_else(|e| e.into_inner()).take().expect("each document once");
                    let mut batch = Vec::with_capacity(BATCH);
                    let read = rdf::read_file_with(source, &parse_base(source, sources, root), each, |st| {
                        batch.push(st);
                        if batch.len() == BATCH {
                            // `sink` has stopped when no one receives: stop too.
                            tx.send(Ok(std::mem::replace(&mut batch, Vec::with_capacity(BATCH))))
                                .map_err(|_| crate::Error::invalid("stopped"))?;
                        }
                        Ok(())
                    });
                    let last = if batch.is_empty() { None } else { Some(Ok(batch)) };
                    let sent = last.map_or(Ok(()), |b| tx.send(b)).and_then(|()| match read {
                        Err(e) => tx.send(Err(e)),
                        Ok(()) => Ok(()),
                    });
                    if sent.is_err() {
                        break;
                    }
                }
            });
        }
        let outcome = (|| -> Result<()> {
            for (i, rx) in receivers.iter().enumerate() {
                for batch in rx.iter() {
                    for st in batch? {
                        // Named as the reader names what its sink refuses.
                        sink(i, st).map_err(|e| match e {
                            crate::Error::Invalid(m) => crate::Error::Invalid(format!("{}: {m}", sources[i].display())),
                            other => other,
                        })?;
                    }
                }
            }
            Ok(())
        })();
        stop.store(true, Ordering::Relaxed);
        drop(receivers);
        outcome
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_merged_document_is_parsed_against_its_place_in_the_tree() {
        let (a, b) = (Path::new("/data/tree/a/x y.ttl"), Path::new("/data/tree/b/c/z.ttl"));
        let dir = iri::sentinel_dir();
        assert_eq!(parse_base(a, &[a], None), iri::sentinel_base());
        assert_eq!(parse_base(a, &[a, b], Some(Path::new("/data/tree"))), format!("{dir}a/x%20y.ttl"));
        assert_eq!(parse_base(b, &[a, b], Some(Path::new("/data/tree"))), format!("{dir}b/c/z.ttl"));
        // Without a root: the deepest directory that holds them all.
        assert_eq!(parse_base(b, &[a, b], None), format!("{dir}b/c/z.ttl"));
        assert_eq!(parse_base(a, &[a, Path::new("/data/tree/a/w.ttl")], None), format!("{dir}x%20y.ttl"));
    }
}
