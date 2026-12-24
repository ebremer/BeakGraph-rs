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

use beakgraph::export::{write_graph_jsonld, write_graph_rdfxml, write_turtle_stream};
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
        if let Ok(expected) = std::fs::read_to_string(testdata(&format!("{name}.rdf"))) {
            assert_eq!(rdfxml(&triples, query), Ok(expected), "{name}.rdf, the RDF/XML of\n{query}");
        }
        checked += 1;
    }
    assert_eq!(checked, 41);
    // Predicates no element name can spell: Jena's writer fails, the reference's endpoint answers 500.
    let refused = text.split("\n----\n").nth(32).unwrap();
    let QueryResults::Graph(answer) = bg.query(refused).unwrap() else { panic!("not a graph") };
    let triples: Vec<(Term, Term, Term)> = answer
        .map(|t| t.unwrap())
        .map(|t| (Term::from_oxrdf(&t.subject.into()), Term::iri(t.predicate.as_str()), Term::from_oxrdf(&t.object)))
        .collect();
    assert!(write_graph_rdfxml(&triples, &prefixes(refused), &mut Vec::new()).is_err());
}

/// The RDF/XML of a graph answer, its lines ended as the files' are.
fn rdfxml(triples: &[(Term, Term, Term)], query: &str) -> Result<String, String> {
    let mut out = Vec::new();
    write_graph_rdfxml(triples, &prefixes(query), &mut out).map_err(|e| e.to_string())?;
    Ok(String::from_utf8(out).unwrap().replace("\r\n", "\n"))
}

#[test]
fn rdfxml_is_written_as_the_reference_writes_it() {
    // A store of what Jena's pretty writer treats apart (rdfxml/rx.trig, built by the reference).
    let bg = BeakGraph::open(testdata("sparql/graphs/rdfxml/rx.h5")).unwrap();
    let text = std::fs::read_to_string(testdata("sparql/graphs/rdfxml/rx.rq")).unwrap().replace("\r\n", "\n");
    let mut checked = 0;
    for (i, query) in text.trim().split("\n----\n").enumerate() {
        let QueryResults::Graph(answer) = bg.query(query).unwrap() else { panic!("not a graph: {query}") };
        let triples: Vec<(Term, Term, Term)> = answer
            .map(|t| t.unwrap())
            .map(|t| (Term::from_oxrdf(&t.subject.into()), Term::iri(t.predicate.as_str()), Term::from_oxrdf(&t.object)))
            .collect();
        let name = format!("sparql/graphs/rdfxml/{:02}.rdf", i + 1);
        let expected = std::fs::read_to_string(testdata(&name)).unwrap();
        assert_eq!(rdfxml(&triples, query), Ok(expected), "{name}, the RDF/XML of\n{query}");
        checked += 1;
    }
    assert_eq!(checked, 15);
}

/// The queries of one fixture of `testdata/sparql/frame`: its store, its
/// queries and the prefix of its answers' names.
const FRAME_SETS: [(&str, &str, &str); 2] = [("fc.h5", "frame.rq", ""), ("halcyon.h5", "halcyon.rq", "h")];

fn frame_queries(file: &str) -> Vec<String> {
    let text = std::fs::read_to_string(testdata(&format!("sparql/frame/{file}"))).unwrap().replace("\r\n", "\n");
    text.split("\n----\n").filter(|q| !q.trim().is_empty()).map(str::to_owned).collect()
}

/// The reference endpoint's answers in the JSON-LD `user-profile` profile
/// (`Accept: application/ld+json;profile=user-profile`): its JSON-LD answer
/// framed as a `geo:FeatureCollection` with `title` and `publisher` terms, byte
/// for byte (`testdata/sparql/frame`): `NN.input.jsonld` is the reference's
/// plain JSON-LD answer to query `NN` of a fixture's queries, `NN.jsonld` its
/// framed one.
#[test]
fn user_profile_frames_are_the_references() {
    let mut checked = 0;
    for (_, queries, prefix) in FRAME_SETS {
        for n in 1..=frame_queries(queries).len() {
            let input = std::fs::read(testdata(&format!("sparql/frame/{prefix}{n:02}.input.jsonld"))).unwrap();
            let framed = String::from_utf8(beakgraph::rdf::jsonld::frame::frame_user_profile(&input).unwrap()).unwrap();
            let expected = std::fs::read_to_string(testdata(&format!("sparql/frame/{prefix}{n:02}.jsonld"))).unwrap();
            assert_eq!(framed, expected, "{prefix}{n:02}.jsonld, the user-profile frame of {prefix}{n:02}.input.jsonld");
            checked += 1;
        }
    }
    assert_eq!(checked, 12);
}

/// The same answers through the store and the JSON-LD writer: the plain answer
/// the reference's (but where a template's blank nodes are labelled, which
/// Jena labels at random), framed as the reference frames it.
#[test]
fn user_profile_frames_through_the_store() {
    for (store, queries, prefix) in FRAME_SETS {
        let bg = BeakGraph::open(testdata(&format!("sparql/frame/{store}"))).unwrap();
        for (i, query) in frame_queries(queries).iter().enumerate() {
            let (n, name) = (i + 1, format!("{prefix}{:02}", i + 1));
            let QueryResults::Graph(answer) = bg.query(query).unwrap() else { panic!("not a graph: {query}") };
            let triples: Vec<(Term, Term, Term)> = answer
                .map(|t| {
                    let t = t.unwrap();
                    let object = sequence_of(&t.object).unwrap_or_else(|| Term::from_oxrdf(&t.object));
                    (Term::from_oxrdf(&t.subject.into()), Term::iri(t.predicate.as_str()), object)
                })
                .collect();
            let mut jsonld = Vec::new();
            write_graph_jsonld(&triples, &prefixes(query), &mut jsonld).unwrap();
            if !(prefix.is_empty() && n == 9) {
                let input = std::fs::read_to_string(testdata(&format!("sparql/frame/{name}.input.jsonld"))).unwrap();
                assert_eq!(String::from_utf8(jsonld.clone()).unwrap(), input, "{name}.input.jsonld, the JSON-LD of\n{query}");
            }
            let framed = String::from_utf8(beakgraph::rdf::jsonld::frame::frame_user_profile(&jsonld).unwrap()).unwrap();
            let expected = std::fs::read_to_string(testdata(&format!("sparql/frame/{name}.jsonld"))).unwrap();
            assert_eq!(framed, expected, "{name}.jsonld, the user-profile frame of\n{query}");
        }
    }
}

/// A graph of many triples is written in no more than its share of time,
/// whatever its shape. Each of these took time with the square of them: here
/// from a minute to hours, and now less than a second.
#[test]
fn large_graphs_are_written_in_time() {
    const N: usize = 60_000;
    const RDF: &str = "http://www.w3.org/1999/02/22-rdf-syntax-ns#";
    let iri = |s: &str| Term::iri(format!("http://e/{s}"));
    let rdf = |s: &str| Term::iri(format!("{RDF}{s}"));
    let blank = |i: usize| Term::Blank(format!("b{i}").into());
    let number = |i: usize| Term::Literal(beakgraph::term::Literal::typed(i.to_string(), "http://www.w3.org/2001/XMLSchema#integer"));
    let list = |last: Term| {
        let mut cells = vec![(iri("s"), iri("p"), blank(0))];
        for i in 0..N / 2 {
            let (first, rest) = if i + 1 < N / 2 { (iri(&format!("o{i}")), blank(i + 1)) } else { (last.clone(), rdf("nil")) };
            cells.extend([(blank(i), rdf("first"), first), (blank(i), rdf("rest"), rest)]);
        }
        cells
    };
    type Triples = Vec<(Term, Term, Term)>;
    let shapes: [(&str, Triples); 8] = [
        ("many values", (0..N).map(|i| (iri("s"), iri("p"), number(i))).collect()),
        (
            "many values of JSON",
            (0..N)
                .map(|i| {
                    (iri("s"), iri("p"), Term::Literal(beakgraph::term::Literal::typed(format!("{{\"a\":{i}}}"), format!("{RDF}JSON"))))
                })
                .collect(),
        ),
        (
            "a hub",
            (0..N)
                .map(|i| if i % 2 == 0 { (iri(&format!("s{i}")), iri("p"), blank(0)) } else { (blank(0), iri("q"), number(i)) })
                .collect(),
        ),
        ("a cycle", (0..N).map(|i| (blank(i), iri("p"), blank((i + 1) % N))).collect()),
        ("a list", list(iri("o"))),
        ("a list that ends in what RDF/XML has none of", list(number(1))),
        ("many properties", (0..N).map(|i| (iri("s"), iri(&format!("p{i}")), number(i))).collect()),
        ("many namespaces", (0..N).map(|i| (iri("s"), iri(&format!("n{i}/p")), number(i))).collect()),
    ];
    let prefixes: Vec<(String, String)> = (0..N).map(|i| (format!("p{i}"), format!("http://p/{i}/"))).collect();
    std::thread::scope(|scope| {
        for (name, triples) in &shapes {
            for (prefixes, with) in [(&prefixes[..1], ""), (&prefixes[..], ", many prefixes")] {
                scope.spawn(move || {
                    let start = std::time::Instant::now();
                    let mut out = Vec::new();
                    write_graph_rdfxml(triples, prefixes, &mut out).unwrap();
                    write_graph_jsonld(triples, prefixes, &mut out).unwrap();
                    let took = start.elapsed();
                    eprintln!("{name}{with}: {took:.1?}, {} bytes", out.len());
                    assert!(out.len() > N && took < std::time::Duration::from_secs(60), "{name}{with}: {took:?}");
                });
            }
        }
    });
}
