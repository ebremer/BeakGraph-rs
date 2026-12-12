//! From RDF documents to a store: what `beakgraph -src ... -dest ...` does.

use std::path::Path;

use crate::Result;
use crate::container::Container;
use crate::ingest::Normalizer;
use crate::iri;
use crate::rdf;
use crate::void::{VOID_DATASET_IRI, VoidMode, VoidStats};
use crate::writer::StoreBuilder;

/// What a conversion read and wrote.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Converted {
    /// Statements read from the sources.
    pub source_quads: u64,
}

/// The base IRI a document is parsed against (SPEC §9.2). A build from one
/// document uses the sentinel base. In a merge each document is parsed
/// against the sentinel directory plus its own path below `root` - the
/// sources' common directory when there is none - so that `<>` in `a/x.ttl`
/// is stored as `a/x.ttl` and the documents' equal relative references stay
/// the different resources they are.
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
pub struct BuildOptions {
    /// The element index of the sequences (`-seqindex`, SPEC §7.6d).
    pub sequence_index: bool,
    /// The VoID statistics graph, counted so (`-void`, `-voidsketch`, SPEC §10.1).
    pub void: Option<VoidMode>,
    /// The `sd:Dataset` the statistics describe (`-voidbase`); [`VOID_DATASET_IRI`] when `None`.
    pub void_base: Option<String>,
}

/// [`convert`], with `options`.
pub fn convert_with(
    sources: &[&Path],
    root: Option<&Path>,
    dest: &Path,
    container: Option<Container>,
    options: &BuildOptions,
) -> Result<Converted> {
    let mut normalizer = Normalizer::new();
    let mut builder = StoreBuilder::new().sequence_index(options.sequence_index);
    let mut stats = options.void.map(|mode| VoidStats::new(mode, options.void_base.as_deref().unwrap_or(VOID_DATASET_IRI)));
    for source in sources {
        normalizer.new_document();
        rdf::read_file_with_base(source, &parse_base(source, sources, root), |st| {
            let quad = normalizer.quad(st.graph, st.subject, st.predicate, st.object)?;
            if let Some(stats) = &mut stats {
                stats.add(&quad);
            }
            builder.add(&quad);
            Ok(())
        })?;
    }
    let converted = Converted { source_quads: builder.len() };
    if let Some(stats) = stats {
        for quad in stats.quads() {
            builder.add_derived(&quad);
        }
    }
    builder.write_in(dest, container.unwrap_or_else(|| Container::for_destination(dest)))?;
    Ok(converted)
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
