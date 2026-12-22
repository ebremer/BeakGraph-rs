//! The spatial index and `geof:sfIntersects`, against the reference's:
//! `testdata/spatial/geo.h5` is the reference's store of `geo.trig`, built
//! with `-spatial`; `sf.expected.json` its endpoint's answer to each query of
//! `sf.rq` (see that directory's README). `features-geo.tsv` and
//! `features-random.tsv` are the reference's shape features (`-features`) of
//! `geo.trig` and of `features-random.nt`.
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
    built(name, &{
        let mut o = BuildOptions::default();
        o.spatial = spatial;
        o
    })
}

fn built(name: &str, options: &BuildOptions) -> BeakGraph {
    let dir = std::env::temp_dir().join("beakgraph-tests").join(format!("spatial-{name}-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let dest = dir.join("geo.h5");
    let source = testdata("geo.trig");
    convert_with(&[source.as_path()], None, &dest, None, options).unwrap();
    BeakGraph::open(&dest).unwrap()
}

/// What a build says it read is what it read, on either engine: not the
/// spatial index's quads, nor the features', which it derives.
#[test]
fn derived_quads_are_not_counted_as_read() {
    let dir = std::env::temp_dir().join("beakgraph-tests").join(format!("spatial-counted-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let source = testdata("geo.trig");
    let convert = |name: &str, derived: bool, disk: bool| {
        let mut o = BuildOptions::default();
        (o.spatial, o.features) = (derived, derived);
        o.disk = disk.then(beakgraph::writer::DiskOptions::default);
        let dest = dir.join(name);
        let read = convert_with(&[source.as_path()], None, &dest, None, &o).unwrap().source_quads;
        assert_eq!(BeakGraph::open(&dest).unwrap().num_quads(), read as i64, "{name}");
        read
    };
    let read = convert("plain.h5", false, false);
    assert!(read > 0);
    for (name, derived, disk) in [("memory.h5", true, false), ("disk.h5", true, true), ("disk-plain.h5", false, true)] {
        assert_eq!(convert(name, derived, disk), read, "{name}");
    }
    let _ = std::fs::remove_dir_all(&dir);
}

const HAL: &str = "https://halcyon.is/ns/";

/// The reference's features of a fixture: subject (`_:` for a blank node), name, lexical form.
fn reference_features(name: &str) -> Vec<(String, String, String)> {
    let text = std::fs::read_to_string(testdata(name)).unwrap();
    let mut out: Vec<(String, String, String)> = text
        .lines()
        .map(|l| {
            let mut f = l.splitn(3, '\t').map(str::to_owned);
            (f.next().unwrap(), f.next().unwrap(), f.next().unwrap())
        })
        .collect();
    out.sort();
    out
}

/// Measured on pixels, as Java2D draws them: informational (SPEC §10 (D)).
const ON_PIXELS: [&str; 4] = ["PixelSurface", "MajorAxisLength", "MinorAxisLength", "Elongation"];

#[test]
fn the_shape_features_are_the_reference_s() {
    let bg = built("features", &{
        let mut o = BuildOptions::default();
        o.spatial = true;
        o.features = true;
        o
    });
    let query = format!(
        "SELECT ?s ?p ?o WHERE {{ ?s ?p ?o FILTER(STRSTARTS(STR(?p), '{HAL}pyr/') || ?p IN (<{HAL}centroid>, <{HAL}majorAxis>, <{HAL}minorAxis>)) }}"
    );
    let (_, found) = rows(&bg, &query);
    let mut mine: Vec<(String, String, String)> = found
        .into_iter()
        .map(|row| {
            let [s, p, o] = [0, 1, 2].map(|i| row[i].clone().unwrap());
            let subject = if s == "_:" { s } else { s.trim_start_matches('<').trim_end_matches('>').to_owned() };
            let name = p.trim_end_matches('>').rsplit('/').next().unwrap().to_owned();
            let quoted = &o[..o.rfind("^^").unwrap()];
            (subject, name, serde_json::from_str::<String>(quoted).unwrap())
        })
        .collect();
    mine.sort();
    // Every feature, those on pixels too: the fixture's polygons are small and plain.
    assert_eq!(mine, reference_features("features-geo.tsv"));
}

#[test]
fn shape_features_on_polygons_are_the_reference_s_and_on_pixels_near() {
    let text = std::fs::read_to_string(testdata("features-random.nt")).unwrap();
    let mut mine = std::collections::HashMap::new();
    for line in text.lines() {
        let subject = &line[1..line.find('>').unwrap()];
        let wkt = &line[line.find('"').unwrap() + 1..line.find("\"^^").unwrap()];
        let quad = beakgraph::Quad {
            graph: beakgraph::Term::iri("urn:x-arq:DefaultGraph"),
            subject: beakgraph::Term::iri(subject),
            predicate: beakgraph::Term::iri("http://www.opengis.net/ont/geosparql#asWKT"),
            object: beakgraph::Term::Literal(beakgraph::Literal::typed(wkt, beakgraph::spatial::WKT_LITERAL)),
        };
        for q in beakgraph::spatial::features::feature_quads(&quad) {
            let (beakgraph::Term::Iri(p), beakgraph::Term::Literal(o)) = (&q.predicate, &q.object) else { panic!("{q:?}") };
            mine.insert((subject.to_owned(), p.rsplit('/').next().unwrap().to_owned()), o.lexical().to_owned());
        }
    }
    let theirs = reference_features("features-random.tsv");
    assert_eq!(mine.len(), theirs.len());
    let (mut exact, mut worst) = (0, 0.0f64);
    for (s, name, value) in &theirs {
        let got = &mine[&(s.clone(), name.clone())];
        if !ON_PIXELS.contains(&name.as_str()) {
            assert_eq!(got, value, "{s} {name}");
        } else if got == value {
            exact += 1;
        } else {
            let (a, b): (f64, f64) = (value.parse().unwrap(), got.parse().unwrap());
            worst = worst.max((a - b).abs() / a.abs());
        }
    }
    // Measured: 266 of the 1,200 the same, the others within 1.9% (a pixel of a small polygon).
    assert!(exact >= 250 && worst < 0.02, "{exact} the same, worst {worst}");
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
