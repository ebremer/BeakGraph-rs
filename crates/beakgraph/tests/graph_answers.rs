//! `CONSTRUCT` and `DESCRIBE` answers (feature `sparql`) as the reference's
//! endpoint writes them, byte for byte: N-Triples in the order Jena gives the
//! triples, and JSON-LD compacted against the query's prefixes
//! (`testdata/sparql/graphs`, recorded from the reference endpoint over
//! `testdata/sparql/sq.h5`), and Turtle as its streaming writer writes it,
//! with the query's prefixes. Where a template makes blank nodes, which Jena
//! labels at random, the N-Triples are compared with the labels numbered in
//! the order they come, and the JSON-LD (whose order follows the labels) not;
//! the Turtle writer numbers them itself.

#![cfg(feature = "sparql")]

use std::path::PathBuf;

use beakgraph::export::{write_graph_jsonld, write_turtle_stream};
use beakgraph::sparql::{QueryResults, sequence_of};
use beakgraph::{BeakGraph, Term};

fn testdata(path: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../testdata").join(path)
}

/// The `PREFIX` declarations of a query, in order.
fn prefixes(query: &str) -> Vec<(String, String)> {
    let mut out = Vec::new();
    let mut rest = query;
    while let Some(at) = rest.find("PREFIX ") {
        let after = &rest[at + 7..];
        let colon = after.find(':').unwrap();
        let open = after.find('<').unwrap();
        let close = after.find('>').unwrap();
        out.push((after[..colon].trim().to_owned(), after[open + 1..close].to_owned()));
        rest = &after[close + 1..];
    }
    out
}

/// `nt` with its blank node labels `_:b1`, `_:b2`, ... in the order they come.
fn numbered(nt: &str) -> String {
    let mut labels: Vec<String> = Vec::new();
    let mut out = String::new();
    let mut rest = nt;
    while let Some(at) = rest.find("_:") {
        out.push_str(&rest[..at]);
        let after = &rest[at + 2..];
        let end = after.find(|c: char| !c.is_ascii_alphanumeric()).unwrap_or(after.len());
        let label = after[..end].to_owned();
        let n = labels.iter().position(|l| *l == label).unwrap_or_else(|| {
            labels.push(label);
            labels.len() - 1
        });
        out.push_str(&format!("_:b{}", n + 1));
        rest = &after[end..];
    }
    out.push_str(rest);
    out
}

#[test]
fn graphs_are_written_as_the_reference_writes_them() {
    let bg = BeakGraph::open(testdata("sparql/sq.h5")).unwrap();
    let text = std::fs::read_to_string(testdata("sparql/graphs/graphs.rq")).unwrap().replace("\r\n", "\n");
    let mut checked = 0;
    for (i, query) in text.split("\n----\n").enumerate() {
        let QueryResults::Graph(answer) = bg.query(query).unwrap() else { panic!("not a graph: {query}") };
        let triples: Vec<(Term, Term, Term)> = answer
            .map(|t| {
                let t = t.unwrap();
                let object = sequence_of(&t.object).unwrap_or_else(|| Term::from_oxrdf(&t.object));
                (Term::from_oxrdf(&t.subject.into()), Term::iri(t.predicate.as_str()), object)
            })
            .collect();
        let name = format!("sparql/graphs/{:02}", i + 1);
        let nt: String = triples.iter().map(|(s, p, o)| format!("{s} {p} {o} .\n")).collect();
        let expected = std::fs::read_to_string(testdata(&format!("{name}.nt"))).unwrap();
        assert_eq!(numbered(&nt), numbered(&expected), "{name}.nt, the N-Triples of\n{query}");
        let mut turtle = Vec::new();
        write_turtle_stream(&mut turtle, &prefixes(query), &mut triples.iter().cloned().map(Ok)).unwrap();
        let expected = std::fs::read_to_string(testdata(&format!("{name}.ttl"))).unwrap();
        assert_eq!(String::from_utf8(turtle).unwrap(), expected, "{name}.ttl, the Turtle of\n{query}");
        if let Ok(expected) = std::fs::read_to_string(testdata(&format!("{name}.jsonld"))) {
            let mut jsonld = Vec::new();
            write_graph_jsonld(&triples, &prefixes(query), &mut jsonld).unwrap();
            assert_eq!(String::from_utf8(jsonld).unwrap(), expected, "{name}.jsonld, the JSON-LD of\n{query}");
        }
        checked += 1;
    }
    assert_eq!(checked, 41);
}
