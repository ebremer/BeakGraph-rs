//! The parsers against the reference.
//!
//! Two trees of sources, each with an `expected.txt` that records what
//! BeakGraph 0.20.0 did with every one of them: refused it, or built a store,
//! whose N-Quads export is recorded.
//!
//! * `testdata/suites/`: the W3C RDF 1.1 and 1.2 suites for Turtle, TriG,
//!   N-Triples, N-Quads and RDF/XML, the rdf-array suite, and every JSON-LD
//!   document of the W3C JSON-LD 1.1 API suite - 3,628 documents;
//! * `testdata/probes/`: 489 small sources of our own, each made to ask the
//!   reference one question the suites do not: about XML itself (entities,
//!   encodings, the document type declaration), about the ways of Jena's
//!   RDF/XML parser, about JSON numbers and what a JSON-LD processor makes
//!   of them, about contexts loaded from files, about IRIs and language
//!   tags the reference takes or does not, about file names and ZIP
//!   archives.
//!
//! Here every source the reference refuses must be refused, and every other
//! must build a store whose export is the same bytes - the same terms in the
//! same spelling, and the same order of blank nodes, which only a parser that
//! states its triples in the reference's order gives.
//!
//! That is with rdf-array on (`-rdfarray true`), as the reference was when it
//! was recorded. `expected-off.txt` records the sources it treats otherwise
//! with it off, the default: those with a collection, a list then (69 of the
//! suites' documents; none of the probes, which have no such file). The
//! syntaxes that have collections are held to both.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use beakgraph::BeakGraph;
use beakgraph::convert::{BuildOptions, convert_with};
use beakgraph::export::write_lines;
use beakgraph_tests::with_sequences;

const BASE: &str = "http://example.org/base/doc.ttl";

fn testdata(tree: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../testdata").join(tree)
}

/// The record `name` of `tree`: each source's path, what the reference did with it, and its export.
fn recorded(tree: &Path, name: &str) -> BTreeMap<String, (String, String)> {
    let text = std::fs::read_to_string(tree.join(name)).unwrap();
    let entries = text.split("### ").skip(1).map(|entry| {
        let (header, body) = entry.split_once('\n').unwrap_or((entry, ""));
        let (path, status) = header.rsplit_once(' ').expect("a path and a status");
        (path.to_owned(), (status.to_owned(), body.to_owned()))
    });
    entries.collect()
}

/// Holds this implementation to the reference's record of `tree`, but for the
/// sources in `converted_here`: ones the reference refuses and we convert.
/// With rdf-array off, the sources whose syntax has collections. Returns how
/// many sources the reference stored, refused and skipped.
fn check(tree: &Path, rdf_array: bool, converted_here: &[&str]) -> (usize, usize, usize) {
    let mut expected = recorded(tree, "expected.txt");
    let options = if rdf_array { with_sequences() } else { BuildOptions::default() };
    if !rdf_array {
        if tree.join("expected-off.txt").exists() {
            expected.extend(recorded(tree, "expected-off.txt"));
        }
        // RDF/XML and JSON-LD are read the same either way.
        expected.retain(|path, _| ![".rdf", ".jsonld"].iter().any(|e| path.to_ascii_lowercase().contains(e)));
    }
    let convert = |source: &Path, store: &Path| convert_with(&[source], None, store, None, &options);
    let dir = std::env::temp_dir().join("beakgraph-tests").join(format!(
        "suites-{}-{}-{rdf_array}",
        std::process::id(),
        tree.file_name().unwrap().to_string_lossy()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let store = dir.join("one.h5");

    let (mut stores, mut rejected, mut skipped) = (0, 0, 0);
    let mut wrong: Vec<String> = Vec::new();
    for (path, (status, body)) in &expected {
        let (path, body) = (path.as_str(), body.as_str());
        let source = tree.join(path);
        match status.as_str() {
            "SKIPPED" => {
                assert_eq!(std::fs::metadata(&source).unwrap().len(), 0, "{path}: only an empty file is skipped");
                skipped += 1;
            }
            "REJECTED" => {
                rejected += 1;
                match (convert(&source, &store), converted_here.contains(&path)) {
                    (Ok(_), false) => wrong.push(format!("{path}: the reference refuses it, and it was converted")),
                    (Err(e), true) => wrong.push(format!("{path}: it is one we convert where the reference does not, and: {e}")),
                    _ => {}
                }
            }
            "STORE" => {
                stores += 1;
                if let Err(e) = convert(&source, &store) {
                    wrong.push(format!("{path}: the reference converts it, and here: {e}"));
                    continue;
                }
                let bg = BeakGraph::open(&store).unwrap();
                assert_eq!(bg.format_version(), if rdf_array { 7 } else { 6 }, "{path}");
                let mut out = Vec::new();
                write_lines(&bg, &mut out, true, Some(BASE)).unwrap();
                let ours = String::from_utf8(out).unwrap();
                if ours != body {
                    let differing = ours.lines().zip(body.lines()).find(|(a, b)| a != b);
                    wrong.push(match differing {
                        Some((a, b)) => format!("{path}: the stores differ:\n    here      {a}\n    reference {b}"),
                        None => {
                            format!("{path}: {} statements here, {} in the reference's store", ours.lines().count(), body.lines().count())
                        }
                    });
                }
            }
            other => panic!("{path}: unknown status {other}"),
        }
    }
    let _ = std::fs::remove_dir_all(&dir);
    assert!(wrong.is_empty(), "{} of {} sources differ:\n{}", wrong.len(), stores + rejected + skipped, wrong.join("\n"));
    (stores, rejected, skipped)
}

#[test]
fn every_document_as_the_reference_treats_it() {
    assert_eq!(check(&testdata("suites"), true, &[]), (2967, 657, 4));
}

#[test]
fn every_document_as_the_reference_treats_it_with_rdf_array_off() {
    assert_eq!(check(&testdata("suites"), false, &[]), (905, 372, 4));
}

/// The probes the reference refuses for a reason that is not in the document:
/// limits its Java runtime's XML parser has had since JDK 24 (2,500 entity
/// references in a document, 100 elements deep, 200 attributes on an element,
/// 1,000 characters in a name, 100,000 in an entity); an exception in Jena at
/// an `http:` port beyond a Java `int`; and, the last, the stack of the
/// thread its JSON-LD processor runs on, which 5,000 nested arrays overflow.
const REFUSED_BY_THE_RUNTIME: [&str; 7] = [
    "rdfxml/ent-many.rdf",
    "rdfxml/deep-120.rdf",
    "rdfxml/attrs-250.rdf",
    "rdfxml/name-1200.rdf",
    "rdfxml/ent-big-text.rdf",
    "rdfxml/iri-about-bigport.rdf",
    "jsonld/j-deep-5000.jsonld",
];

#[test]
fn every_probe_as_the_reference_treats_it() {
    assert_eq!(check(&testdata("probes"), true, &REFUSED_BY_THE_RUNTIME), (294, 195, 0));
}

#[test]
fn every_probe_as_the_reference_treats_it_with_rdf_array_off() {
    assert_eq!(check(&testdata("probes"), false, &REFUSED_BY_THE_RUNTIME), (18, 20, 0));
}
