//! The VoID statistics graph (`-void`, `-voidsketch`, `-voidbase`, SPEC §10.1),
//! held to the reference's: `testdata/void/*.reference.nt` is the graph
//! BeakGraph 0.20.0 wrote into stores of the same sources, read back out of
//! them. Blank nodes are compared by where they stand - the graph is a tree
//! under the `sd:Dataset` - not by label.

use std::collections::BTreeMap;
use std::io::Write;
use std::path::PathBuf;

use beakgraph::convert::{BuildOptions, convert_with};
use beakgraph::verify::verify;
use beakgraph::void::{VOID_GRAPH, VoidMode};
use beakgraph::{BeakGraph, Term};

fn testdata(path: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../testdata").join(path)
}

fn scratch(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join("beakgraph-tests").join(format!("void-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    dir.join(name)
}

/// A node and what hangs below it: blank nodes replaced by their own description.
#[derive(Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Tree {
    Term(String),
    Node(Vec<(String, Tree)>),
}

/// Statements as `subject predicate object` text, N-Triples as our terms print.
fn tree(lines: &[String]) -> Tree {
    let mut by_subject: BTreeMap<String, Vec<(String, String)>> = BTreeMap::new();
    for line in lines {
        let line = line.trim().strip_suffix(" .").unwrap_or_else(|| panic!("not a statement: {line}"));
        let (s, rest) = line.split_once(' ').unwrap();
        let (p, o) = rest.split_once(' ').unwrap();
        by_subject.entry(s.to_owned()).or_default().push((p.to_owned(), o.to_owned()));
    }
    fn describe(node: &str, by_subject: &BTreeMap<String, Vec<(String, String)>>) -> Tree {
        let mut children: Vec<(String, Tree)> = by_subject
            .get(node)
            .into_iter()
            .flatten()
            .map(|(p, o)| (p.clone(), if o.starts_with("_:") { describe(o, by_subject) } else { Tree::Term(o.clone()) }))
            .collect();
        children.sort();
        Tree::Node(children)
    }
    let roots: Vec<&String> = by_subject.keys().filter(|s| !s.starts_with("_:")).collect();
    assert_eq!(roots.len(), 1, "one sd:Dataset: {roots:?}");
    describe(roots[0], &by_subject)
}

/// The statistics graph of the store at `path`, as N-Triples lines.
fn statistics(path: &std::path::Path) -> Vec<String> {
    let bg = BeakGraph::open(path).unwrap();
    bg.quads_matching(Some(&Term::iri(VOID_GRAPH)), None, None, None)
        .unwrap()
        .map(|q| {
            let q = q.unwrap();
            format!("{} {} {} .", q.subject, q.predicate, q.object)
        })
        .collect()
}

fn reference(name: &str) -> Vec<String> {
    std::fs::read_to_string(testdata(&format!("void/{name}"))).unwrap().lines().filter(|l| !l.is_empty()).map(str::to_owned).collect()
}

fn build(source: &std::path::Path, dest: &str, mode: VoidMode, base: Option<&str>) -> PathBuf {
    let dest = scratch(dest);
    let options = {
        let mut o = BuildOptions::default();
        o.void = Some(mode);
        o.void_base = base.map(str::to_owned);
        o
    };
    let converted = convert_with(&[source], None, &dest, None, &options).unwrap();
    let bg = BeakGraph::open(&dest).unwrap();
    // The statistics are indexed, and not counted as source quads.
    assert_eq!(bg.num_quads() as u64, converted.source_quads);
    assert!(verify(&dest, true).ok(), "{:?}", verify(&dest, true).problems);
    dest
}

#[test]
fn the_statistics_are_the_references() {
    let source = testdata("void/void.trig");
    for (mode, dest) in [(VoidMode::Exact, "exact.h5"), (VoidMode::Sketch, "sketch-small.h5")] {
        let ours = statistics(&build(&source, dest, mode, None));
        assert_eq!(tree(&ours), tree(&reference("void.reference.nt")), "{mode:?}");
    }
}

#[test]
fn voidbase_names_the_dataset() {
    let ours = statistics(&build(&testdata("void/void.trig"), "base.h5", VoidMode::Exact, Some("http://example.org/my-dataset")));
    assert_eq!(tree(&ours), tree(&reference("void-base.reference.nt")));
}

/// 140,000 quads: 70,000 subjects and objects of every kind in the default
/// graph and 70,000 class members in a named graph, past the 65,536 nodes a
/// counter holds exactly - the estimates the reference's sketch gives.
#[test]
fn the_sketch_estimates_as_the_references_does() {
    let source = scratch("sketch.nq");
    let mut out = std::io::BufWriter::new(std::fs::File::create(&source).unwrap());
    let xsd = "http://www.w3.org/2001/XMLSchema#";
    for i in 0..70000 {
        let s = if i < 40000 { format!("<http://example.org/s{i}>") } else { format!("_:n{i}") };
        let o = match i % 6 {
            0 => format!("\"v{i}\""),
            1 => format!("\"x{i}\"@en-gb"),
            2 => format!("\"x{i}\"@ar--rtl"),
            3 => format!("\"{i}\"^^<{xsd}int>"),
            4 => format!("<<( <http://example.org/t> <http://example.org/p> \"o{i}\" )>>"),
            _ => format!("\"\u{1F600}{i}\""),
        };
        writeln!(out, "{s} <http://example.org/p{}> {o} .", i % 7).unwrap();
        writeln!(
            out,
            "<http://example.org/m{i}> <http://www.w3.org/1999/02/22-rdf-syntax-ns#type> <http://example.org/C> <http://example.org/g> ."
        )
        .unwrap();
    }
    drop(out);
    let ours = statistics(&build(&source, "sketch.h5", VoidMode::Sketch, None));
    assert_eq!(tree(&ours), tree(&reference("sketch.reference.nt")));
    // Exact counting says what the estimates estimate.
    let exact = statistics(&build(&source, "sketch-exact.h5", VoidMode::Exact, None));
    assert!(exact.iter().any(|l| l.contains("distinctSubjects> \"70000\"")));
    assert!(!ours.iter().any(|l| l.contains("distinctSubjects> \"70000\"")));
}
