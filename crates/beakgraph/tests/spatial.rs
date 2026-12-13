//! The spatial index and `geof:sfIntersects`, against the reference's:
//! `testdata/spatial/geo.h5` is the reference's store of `geo.trig`, built
//! with `-spatial`; `sf.expected.json` its endpoint's answer to each query of
//! `sf.rq` (see that directory's README).
#![cfg(feature = "sparql")]

use std::path::PathBuf;

use beakgraph::BeakGraph;
use beakgraph::convert::{BuildOptions, convert_with};
use beakgraph::sparql::QueryResults;

fn testdata(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../testdata/spatial").join(name)
}

/// Our store of `geo.trig`, with its index or without.
fn ours(name: &str, spatial: bool) -> BeakGraph {
    let dir = std::env::temp_dir().join("beakgraph-tests").join(format!("spatial-{name}-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let dest = dir.join(format!("geo-{spatial}.h5"));
    let source = testdata("geo.trig");
    convert_with(&[source.as_path()], None, &dest, None, &BuildOptions { spatial, ..Default::default() }).unwrap();
    BeakGraph::open(&dest).unwrap()
}

/// The rows of a SELECT, each term as the expected file writes it.
fn rows(bg: &BeakGraph, query: &str) -> (Vec<String>, Vec<Vec<Option<String>>>) {
    let QueryResults::Solutions(solutions) = bg.query(query).unwrap() else { panic!("a SELECT") };
    let vars: Vec<String> = solutions.variables().iter().map(|v| v.as_str().to_owned()).collect();
    let mut out = Vec::new();
    for s in solutions {
        let s = s.unwrap();
        out.push(
            vars.iter()
                .map(|v| {
                    s.get(v.as_str()).map(|t| match t {
                        oxrdf::Term::NamedNode(n) => format!("<{}>", n.as_str()),
                        oxrdf::Term::BlankNode(_) => "_:".to_owned(),
                        oxrdf::Term::Literal(l) => {
                            let value = serde_json::to_string(l.value()).unwrap();
                            if l.datatype().as_str() == "http://www.w3.org/2001/XMLSchema#string" {
                                value
                            } else {
                                format!("{value}^^<{}>", l.datatype().as_str())
                            }
                        }
                        other => other.to_string(),
                    })
                })
                .collect(),
        );
    }
    (vars, out)
}

#[test]
fn the_hilbert_cells_are_the_reference_s() {
    let cells = "SELECT ?s ?p ?o WHERE { GRAPH <urn:x-beakgraph:Spatial> { ?s ?p ?o FILTER(STRSTARTS(STR(?p), 'https://halcyon.is/ns/hilbertCell')) } } ORDER BY ?s ?p ?o";
    let theirs = rows(&BeakGraph::open(testdata("geo.h5")).unwrap(), cells);
    let mine = rows(&ours("cells", true), cells);
    assert!(theirs.1.len() > 200, "the reference's store has its cells: {}", theirs.1.len());
    assert_eq!(mine, theirs);
}

#[test]
fn the_viewer_pyramid_is_the_reference_s_but_where_it_repairs_a_level() {
    let pyramid =
        "SELECT ?g ?s ?p ?o WHERE { GRAPH ?g { ?s ?p ?o FILTER(STRSTARTS(STR(?p), 'https://halcyon.is/ns/asWKT')) } } ORDER BY ?g ?s ?p ?o";
    let (_, theirs) = rows(&BeakGraph::open(testdata("geo.h5")).unwrap(), pyramid);
    let (_, mine) = rows(&ours("pyramid", true), pyramid);
    assert!(theirs.len() > 50_000, "the reference's levels and tiles: {}", theirs.len());
    // Every one of ours is the reference's.
    let theirs_set: std::collections::HashSet<&Vec<Option<String>>> = theirs.iter().collect();
    assert!(mine.iter().all(|q| theirs_set.contains(q)), "ours are the reference's");
    // What the reference has besides: the levels it repairs (JTS's buffer(0)), here the bow tie's
    // two triangles and the holed square's fifth level, where hole and shell meet.
    let mine_set: std::collections::HashSet<&Vec<Option<String>>> = mine.iter().collect();
    let missing: Vec<&Vec<Option<String>>> = theirs.iter().filter(|q| !mine_set.contains(q)).collect();
    assert!(
        missing.iter().all(|q| q[1].as_deref().is_some_and(|s| s.ends_with("/bowtie>") || s.ends_with("/holed>"))),
        "only repaired levels are missing: {missing:?}"
    );
    assert!(missing.len() <= 6, "{}", missing.len());
}

#[test]
fn sf_intersects_answers_as_the_reference() {
    let expected: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(testdata("sf.expected.json")).unwrap()).unwrap();
    let entries = expected.as_array().unwrap();
    assert!(entries.len() >= 15);
    // Seeded from the index, and not: the same answers.
    for bg in [ours("answers", true), ours("answers", false)] {
        for e in entries {
            let query = e["query"].as_str().unwrap();
            let answer = &e["answer"];
            let vars: Vec<String> = answer["vars"].as_array().unwrap().iter().map(|v| v.as_str().unwrap().to_owned()).collect();
            let want: Vec<Vec<Option<String>>> = answer["rows"]
                .as_array()
                .unwrap()
                .iter()
                .map(|r| r.as_array().unwrap().iter().map(|t| t.as_str().map(str::to_owned)).collect())
                .collect();
            assert_eq!(rows(&bg, query), (vars, want), "{query}");
        }
    }
}

#[test]
fn a_seeded_query_reads_the_candidates_not_every_geometry() {
    let bg = ours("seeded", true);
    let q = "PREFIX geo: <http://www.opengis.net/ont/geosparql#> PREFIX geof: <http://www.opengis.net/def/function/geosparql/> \
             SELECT ?s WHERE { ?s geo:asWKT ?w FILTER(geof:sfIntersects(?w, \"POLYGON ((1040 1040, 1060 1040, 1060 1060, 1040 1060, 1040 1040))\"^^geo:wktLiteral)) }";
    let explained = bg.explain(&bg.parse_query(q).unwrap(), &beakgraph::sparql::QueryOptions::default()).unwrap();
    assert!(explained.contains("urn:x-beakgraph:spatial#0"), "the seed is in the plan: {explained}");
}
