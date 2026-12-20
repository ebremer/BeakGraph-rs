//! Turtle and TriG written from a store are the bytes of the reference's own
//! `-export TTL` and `-export TRIG` of it: the same blocks, the same column
//! alignment, the same blank node labels, the same order.
//!
//! The stores under `testdata/export/` were built by the reference from the
//! sources beside them, and the expected files are its exports of them, with
//! and without `-base` (`testdata/export/README.md` says how). Most were made
//! by BeakGraph 0.20.0's main line, format v6, whose export code is the v7
//! reference's but for JSON-LD; those with RDF-array sequences by the v7
//! reference itself.

use std::io::Read;
use std::path::PathBuf;

use beakgraph::BeakGraph;
use beakgraph::export::{Exported, write_turtle};

const BASE: &str = "http://example.org/base/doc";

fn testdata(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../testdata").join(name)
}

fn expected(name: &str) -> String {
    let path = testdata(name);
    let bytes = std::fs::read(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
    if name.ends_with(".gz") {
        let mut text = String::new();
        flate2::read::GzDecoder::new(&bytes[..]).read_to_string(&mut text).unwrap();
        text
    } else {
        String::from_utf8(bytes).unwrap()
    }
}

fn exported(store: &str, quads: bool, base: Option<&str>) -> (String, Exported) {
    let bg = BeakGraph::open(testdata(store)).unwrap_or_else(|e| panic!("{store}: {e}"));
    let mut out = Vec::new();
    let exported = write_turtle(&bg, &mut out, quads, base).unwrap_or_else(|e| panic!("{store}: {e}"));
    (String::from_utf8(out).unwrap(), exported)
}

/// Compares line by line first, so that a difference is shown as one line.
fn assert_same(ours: &str, theirs: &str, what: &str) {
    for (n, (a, b)) in ours.lines().zip(theirs.lines()).enumerate() {
        assert_eq!(a, b, "{what}: line {}", n + 1);
    }
    assert_eq!(ours.lines().count(), theirs.lines().count(), "{what}: line count");
    assert_eq!(ours, theirs, "{what}");
}

#[test]
fn triples_as_turtle_and_trig() {
    // rdf:type, literals written bare and not, subjects and predicates about
    // the columns where the layout changes (counted in UTF-16), blank nodes
    // in triple terms, relative IRIs: kept without a base, resolved with one.
    for (quads, base, file) in [
        (false, None, "export/triples.ttl"),
        (true, None, "export/triples.trig"),
        (false, Some(BASE), "export/triples.base.ttl"),
        (true, Some(BASE), "export/triples.base.trig"),
    ] {
        let (ours, exported) = exported("export/triples.h5", quads, base);
        assert_same(&ours, &expected(file), file);
        assert_eq!(exported.relative_iris, base.is_none(), "{file}");
        assert!(!exported.named_graphs);
        assert_eq!(exported.graphs, 1);
    }
}

#[test]
fn named_graphs_as_trig() {
    // The default graph as a block named <urn:x-arq:DefaultGraph>, a graph
    // named by a blank node, one by a relative IRI, blank nodes across graphs.
    for (base, file) in [(None, "export/quads.trig"), (Some(BASE), "export/quads.base.trig")] {
        let (ours, exported) = exported("export/quads.h5", true, base);
        assert_same(&ours, &expected(file), file);
        assert!(exported.named_graphs);
        assert_eq!((exported.quads, exported.graphs), (16, 5));
    }
    // No default graph at all.
    let (ours, _) = exported("export/named.h5", true, None);
    assert_same(&ours, &expected("export/named.trig"), "export/named.trig");
}

#[test]
fn turtle_writes_the_default_graph_alone() {
    // As the reference's TTL path does (it reads the default graph); its
    // command line writes TriG instead for a store with named graphs.
    let (ours, exported) = exported("export/quads.h5", false, None);
    assert_eq!((exported.quads, exported.graphs, exported.named_graphs), (6, 1, false));
    assert!(!ours.contains('{') && !ours.contains("in-bnode-graph"), "{ours}");
    // One block a subject, a blank line between them.
    assert_eq!(ours.split("\n\n").count(), 4, "{ours}");
    assert!(ours.starts_with("_:b0    <http://ex/q>  \"plain\" .\n\n<>      <http://ex/rel>  <sib.png> .\n"), "{ours}");
}

#[test]
fn empty_store() {
    for quads in [false, true] {
        let (ours, exported) = exported("export/empty.h5", quads, None);
        assert_eq!(ours, expected("export/empty.ttl"));
        assert_eq!(exported, Exported::default());
    }
}

#[test]
fn gen_fixture_as_trig() {
    // 40,000 quads in 12 graphs. The expected file is the reference's export
    // of its own (v6) store from gen.src.nq.gz; this store is the v7 fixture
    // built from the same source: the same ids, so the same document.
    let (ours, exported) = exported("gen/gen.h5", true, None);
    assert_same(&ours, &expected("export/gen.trig.gz"), "gen");
    assert_eq!(exported.graphs, 12);
}

#[test]
fn sequences_as_the_v7_reference_writes_them() {
    // RDF-array sequences - nested, of booleans, doubles, integers and
    // strings, with slots - in Turtle; and the rich fixture's, among triple
    // terms, base directions and named graphs, in TriG, with and without a base.
    let (ours, written) = exported("export/sequences.h5", false, None);
    assert_same(&ours, &expected("export/sequences.ttl"), "export/sequences.ttl");
    assert!(!written.named_graphs);
    for (base, file) in [(None, "export/rich.trig"), (Some(BASE), "export/rich.base.trig")] {
        let (ours, written) = exported("rich/rich.h5", true, base);
        assert_same(&ours, &expected(file), file);
        assert!(written.named_graphs);
    }
}

#[test]
fn rich_fixture_reads_back() {
    // What is written reads back, through the Turtle parser, as the statements of the store.
    let bg = BeakGraph::open(testdata("rich/rich.h5")).unwrap();
    let mut trig = Vec::new();
    write_turtle(&bg, &mut trig, true, Some("http://example.org/base/dir/doc.trig")).unwrap();
    let dir = std::env::temp_dir().join(format!("beakgraph-turtle-export-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let source = dir.join("rich.trig");
    std::fs::write(&source, &trig).unwrap();
    let store = dir.join("rich.h5");
    beakgraph::convert::convert_with(&[source.as_path()], None, &store, None, &beakgraph_tests::with_sequences()).unwrap();
    let back = BeakGraph::open(&store).unwrap();
    let lines = |bg: &BeakGraph| {
        let mut out = Vec::new();
        beakgraph::export::write_lines(bg, &mut out, true, Some("http://example.org/base/dir/doc.trig")).unwrap();
        // Blank nodes are numbered anew by the parse: compare without labels.
        let mut lines: Vec<String> = String::from_utf8(out)
            .unwrap()
            .lines()
            .map(|l| {
                let mut masked = String::new();
                let mut rest = l;
                while let Some(i) = rest.find("_:B") {
                    masked.push_str(&rest[..i + 3]);
                    rest = rest[i + 3..].trim_start_matches(|c: char| c.is_ascii_alphanumeric());
                }
                masked.push_str(rest);
                masked
            })
            .collect();
        lines.sort();
        lines
    };
    let (theirs, ours) = (lines(&bg), lines(&back));
    drop(back);
    let _ = std::fs::remove_dir_all(&dir);
    assert_eq!(ours.len(), 146);
    assert_eq!(ours, theirs);
}
