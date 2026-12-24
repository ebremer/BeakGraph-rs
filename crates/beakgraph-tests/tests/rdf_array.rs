//! The rdf-array switch (`-rdfarray true|false`), off unless it is turned on,
//! as the reference's is. Off: a Turtle or TriG collection is an `rdf:first` /
//! `rdf:rest` list and `()` is `rdf:nil`, N-Triples and N-Quads refuse a
//! sequence, a store is stamped format v6 and holds none, and SPARQL reads
//! collections as lists and refuses the rest of SPARQL-array. On: sequences,
//! SPARQL-array and format v7. The sequences a store holds are read either way.
//!
//! What the reference makes of whole documents with the switch off is
//! `syntax_suites.rs`'s to hold, and of the W3C's queries `sparql_suites.rs`'s.

use std::path::{Path, PathBuf};

use beakgraph::arrays::ArrayOptions;
use beakgraph::convert::{BuildOptions, convert_with};
use beakgraph::export::write_lines;
use beakgraph::verify::verify;
use beakgraph::writer::{DiskOptions, DiskStoreBuilder, StoreBuilder};
use beakgraph::{BeakGraph, Container, FORMAT_VERSION, NO_RDF_ARRAY_FORMAT_VERSION, Quad, Term};
use beakgraph_tests::with_sequences;

const RDF: &str = "http://www.w3.org/1999/02/22-rdf-syntax-ns#";

const LISTS: &str = "PREFIX : <http://ex/>\n:a :p ( 1 ( :b ) ) .\n:c :p () .\n";

fn testdata(path: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../testdata").join(path)
}

fn scratch(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join("beakgraph-tests").join(format!("rdf-array-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// Writes `text` to `name` in `dir`, and gives its path.
fn source(dir: &Path, name: &str, text: &str) -> PathBuf {
    let path = dir.join(name);
    std::fs::write(&path, text).unwrap();
    path
}

/// A store of [`LISTS`] built with `options`.
fn lists(dir: &Path, options: &BuildOptions) -> BeakGraph {
    let source = source(dir, "lists.ttl", LISTS);
    let store = dir.join(if options.rdf_array { "on.h5" } else { "off.h5" });
    convert_with(&[&source], None, &store, None, options).unwrap();
    BeakGraph::open(&store).unwrap()
}

fn on_disk(dir: &Path, mut options: BuildOptions) -> BuildOptions {
    options.disk = Some({
        let mut o = DiskOptions::default();
        o.workdir = Some(dir.to_owned());
        o
    });
    options
}

fn nquads(bg: &BeakGraph) -> Vec<String> {
    let mut out = Vec::new();
    write_lines(bg, &mut out, true, Some("http://example.org/base/")).unwrap();
    String::from_utf8(out).unwrap().lines().map(str::to_owned).collect()
}

#[test]
fn off_is_the_default_everywhere() {
    assert!(!BuildOptions::default().rdf_array);
    assert!(!beakgraph::rdf::ReadOptions::default().rdf_array);
    assert!(!BeakGraph::open(testdata("rich/rich.h5")).unwrap().rdf_array());
    #[cfg(feature = "endpoint")]
    assert!(!beakgraph::endpoint::Config::new("data.h5").rdf_array);
}

#[test]
fn a_store_holds_lists_and_is_v6_when_off_and_sequences_and_v7_when_on() {
    let dir = scratch("stores");
    for disk in [false, true] {
        let engine = |o: BuildOptions| if disk { on_disk(&dir, o) } else { o };
        let off = lists(&dir, &engine(BuildOptions::default()));
        assert_eq!((off.format_version(), off.dictionary().num_sequences()), (NO_RDF_ARRAY_FORMAT_VERSION, 0));
        // Two cells of the outer list and one of the inner, two triples each, and the two that name the lists.
        let lines = nquads(&off);
        assert_eq!(lines.len(), 8, "{lines:#?}");
        assert_eq!(lines.iter().filter(|l| l.contains(&format!("<{RDF}first>"))).count(), 3);
        assert_eq!(lines.iter().filter(|l| l.contains(&format!("<{RDF}rest>"))).count(), 3);
        assert!(lines.contains(&format!("<http://ex/c> <http://ex/p> <{RDF}nil> .")), "{lines:#?}");

        let on = lists(&dir, &engine(with_sequences()));
        assert_eq!((on.format_version(), on.dictionary().num_sequences()), (FORMAT_VERSION, 3));
        assert_eq!(
            nquads(&on),
            [
                "<http://ex/a> <http://ex/p> ( \"1\"^^<http://www.w3.org/2001/XMLSchema#integer> ( <http://ex/b> ) ) .",
                "<http://ex/c> <http://ex/p> () ."
            ]
        );
        for store in ["off.h5", "on.h5"] {
            let verdict = verify(&dir.join(store), true);
            assert!(verdict.ok(), "{store}: {:?}", verdict.problems);
        }
    }
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn lists_are_the_same_store_on_every_engine_and_number_of_threads() {
    let dir = scratch("engines");
    let source = source(
        &dir,
        "lists.trig",
        "PREFIX : <http://ex/>\n( :b _:n ) :p :c ; :q ( _:n <rel> ) .\n:a :p ( ( () ) [ :q ( 1 ) ] <<( :s :p :o )>> ) .\n:g { :s :p ( :x ) , ( :x ) . }\n",
    );
    for container in [Container::Hdf5, Container::ZarrZip] {
        let build = |name: &str, options: &BuildOptions| {
            let dest = dir.join(format!("{name}{}", container.suffix()));
            convert_with(&[&source], None, &dest, Some(container), options).unwrap();
            std::fs::read(dest).unwrap()
        };
        let one = build("one", &{
            let mut o = BuildOptions::default();
            o.threads = 1;
            o
        });
        assert!(build("many", &BuildOptions::default()) == one, "{container:?}: in memory, on every processor");
        assert!(build("disk", &on_disk(&dir, BuildOptions::default())) == one, "{container:?}: sorted on disk");
    }
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn without_a_collection_the_stores_differ_in_their_version_alone() {
    let dir = scratch("version");
    let src = testdata("write/appendixA.src.nq");
    let read = |options: &BuildOptions| {
        let dest = dir.join("a.zarr");
        let _ = std::fs::remove_dir_all(&dest);
        convert_with(&[&src], None, &dest, None, options).unwrap();
        std::fs::read_to_string(dest.join("zarr.json")).unwrap()
    };
    let (off, on) = (read(&BuildOptions::default()), read(&with_sequences()));
    assert!(off.contains("\"formatVersion\":6") || off.contains("\"formatVersion\": 6"), "{off}");
    assert_eq!(off.replace("\"formatVersion\":6", "\"formatVersion\":7").replace("\"formatVersion\": 6", "\"formatVersion\": 7"), on);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_sequence_is_refused_when_off() {
    let dir = scratch("refused");
    // In a document: N-Triples and N-Quads have no lists for it to be, and no syntax has `undef`.
    for (name, text) in [
        ("a.nt", "<http://ex/s> <http://ex/p> ( <http://ex/o> ) .\n"),
        ("b.nq", "<http://ex/s> <http://ex/p> () <http://ex/g> .\n"),
        ("c.ttl", "<http://ex/s> <http://ex/p> ( 1 undef ) .\n"),
    ] {
        let source = source(&dir, name, text);
        let dest = dir.join(format!("{name}.h5"));
        for options in [BuildOptions::default(), on_disk(&dir, BuildOptions::default())] {
            let e = convert_with(&[&source], None, &dest, None, &options).unwrap_err().to_string();
            assert!(e.contains("rdf-array is off") && e.contains("line 1"), "{name}: {e}");
            assert!(!dest.exists(), "{name}: a failed build leaves nothing at its destination");
        }
        convert_with(&[&source], None, &dest, None, &with_sequences()).unwrap_or_else(|e| panic!("{name}: {e}"));
    }
    // Among the quads a program gives a builder, at any depth of an object.
    let iri = |i: &str| Term::iri(format!("http://ex/{i}"));
    let quad = Quad {
        graph: Term::iri(beakgraph::term::DEFAULT_GRAPH),
        subject: iri("s"),
        predicate: iri("p"),
        object: Term::Sequence(vec![Some(iri("o")), None]),
    };
    let dest = dir.join("built.h5");
    let memory = |on: bool| {
        let mut b = StoreBuilder::new().rdf_array(on);
        b.add(&quad);
        b.write(&dest)
    };
    let e = memory(false).unwrap_err().to_string();
    assert!(e.contains("rdf-array off") && e.contains("( <http://ex/o> undef )"), "{e}");
    assert!(!dest.exists());
    memory(true).unwrap();
    let disk = |on: bool| DiskStoreBuilder::new(&dir, DiskOptions::default(), false, 1).unwrap().rdf_array(on).add(&quad);
    assert_eq!(disk(false).unwrap_err().to_string(), e);
    disk(true).unwrap();
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn what_is_made_of_sequences_needs_them_on() {
    let dir = scratch("needs");
    let source = source(&dir, "lists.ttl", LISTS);
    let dest = dir.join("a.h5");
    let seqindex = |mut o: BuildOptions| {
        o.sequence_index = true;
        o
    };
    let arrays = |mut o: BuildOptions| {
        o.arrays = Some(ArrayOptions::default());
        o
    };
    for options in [seqindex(BuildOptions::default()), arrays(BuildOptions::default())] {
        for options in [options.clone(), on_disk(&dir, options)] {
            let e = convert_with(&[&source], None, &dest, None, &options).unwrap_err().to_string();
            assert!(e.contains("rdf-array is off"), "{e}");
            assert!(!dest.exists());
        }
    }
    let e = StoreBuilder::new().sequence_index(true).write(&dest).unwrap_err().to_string();
    assert!(e.contains("rdf-array is off"), "{e}");
    for options in [seqindex(with_sequences()), arrays(with_sequences())] {
        convert_with(&[&source], None, &dest, None, &options).unwrap();
    }
    let _ = std::fs::remove_dir_all(&dir);
}

#[cfg(feature = "sparql")]
mod sparql {
    use super::*;
    use beakgraph::sparql::{QueryResults, QueryResultsFormat, write_results};

    fn tsv(bg: &BeakGraph, query: &str) -> String {
        let mut out = Vec::new();
        write_results(bg.query(query).unwrap_or_else(|e| panic!("{query}: {e}")), QueryResultsFormat::Tsv, &mut out).unwrap();
        String::from_utf8(out).unwrap()
    }

    #[test]
    fn a_collection_in_a_query_is_a_list_when_off_and_a_sequence_when_on() {
        let dir = scratch("sparql");
        let query = "PREFIX : <http://ex/> SELECT ?s ?x { ?s :p ( 1 ( ?x ) ) }";
        let empty = "PREFIX : <http://ex/> SELECT ?s { ?s :p () }";
        let (off, on) = (lists(&dir, &BuildOptions::default()), lists(&dir, &with_sequences()));
        let (found, found_empty) = ("?s\t?x\n<http://ex/a>\t<http://ex/b>\n", "?s\n<http://ex/c>\n");
        // Each store is asked in its own terms...
        assert_eq!((tsv(&off, query).as_str(), tsv(&off, empty).as_str()), (found, found_empty));
        let on = on.with_rdf_array(true);
        assert_eq!((tsv(&on, query).as_str(), tsv(&on, empty).as_str()), (found, found_empty));
        // ... and not in the other's.
        let (off, on) = (off.with_rdf_array(true), on.with_rdf_array(false));
        assert_eq!((tsv(&off, query).as_str(), tsv(&off, empty).as_str()), ("?s\t?x\n", "?s\n"));
        assert_eq!((tsv(&on, query).as_str(), tsv(&on, empty).as_str()), ("?s\t?x\n", "?s\n"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_template_s_collection_is_a_list_when_off() {
        let dir = scratch("construct");
        let bg = lists(&dir, &BuildOptions::default());
        let query = "PREFIX : <http://ex/> CONSTRUCT { ?s :q ( ?s :z ) . ( 1 ) :q :w } { ?s :p () }";
        let QueryResults::Graph(triples) = bg.query(query).unwrap() else { panic!("a CONSTRUCT") };
        // As Jena writes them: a triple, then what its object's cells hold.
        let mut labels: Vec<String> = Vec::new();
        let mut spell = |t: String| match t.strip_prefix("_:") {
            Some(label) => {
                let n = labels.iter().position(|l| l == label).unwrap_or_else(|| {
                    labels.push(label.to_owned());
                    labels.len() - 1
                });
                format!("_:{n}")
            }
            None => t.replace(RDF, "rdf:").replace("http://ex/", ":").replace(['<', '>'], ""),
        };
        let got: Vec<String> = triples
            .map(|t| t.unwrap())
            .map(|t| format!("{} {} {}", spell(t.subject.to_string()), spell(t.predicate.to_string()), spell(t.object.to_string())))
            .collect();
        assert_eq!(
            got,
            [
                ":c :q _:0",
                "_:0 rdf:first :c",
                "_:0 rdf:rest _:1",
                "_:1 rdf:first :z",
                "_:1 rdf:rest rdf:nil",
                "_:2 rdf:first \"1\"^^http://www.w3.org/2001/XMLSchema#integer",
                "_:2 rdf:rest rdf:nil",
                "_:2 :q :w",
            ]
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_rest_of_sparql_array_is_refused_when_off() {
        let bg = BeakGraph::open(testdata("rich/rich.h5")).unwrap();
        let on = BeakGraph::open(testdata("rich/rich.h5")).unwrap().with_rdf_array(true);
        for query in [
            "SELECT * { ?s ?p ( 1 ... ) }",
            "SELECT * { ?s ?p ( 1 ...?rest ) }",
            "SELECT * { ?s ?p ( 1 undef ) }",
            "SELECT * { ?s ?p ?o UNNEST(?o AS ?x AT ?i) }",
            "SELECT * { ?s ?p ?o FILTER(isSEQ(?o)) }",
            "SELECT (SEQLEN(?o) AS ?n) { ?s ?p ?o }",
            "SELECT (SEQ(1, 2) AS ?n) {}",
            "SELECT (?o[1] AS ?n) { ?s ?p ?o }",
            "SELECT (?o[1...2] AS ?n) { ?s ?p ?o }",
            "SELECT * { ?s ?p ?o FILTER(1 IN ?o) }",
        ] {
            on.parse_query(query).unwrap_or_else(|e| panic!("{query}: {e}"));
            let e = bg.parse_query(query).unwrap_err().to_string();
            assert!(e.contains("SPARQL-array, and rdf-array is off"), "{query}: {e}");
        }
        // A query that is wrong either way is not blamed on the switch.
        let e = bg.parse_query("SELECT * { ?s ?p ( 1 }").unwrap_err().to_string();
        assert!(!e.contains("rdf-array"), "{e}");
    }

    /// The rows of each group over `SLOTS`, as the reference gives them: the values of its
    /// variables in alphabetical order, `-` for none, the prefix left out.
    fn holds(name: &str, groups: &[(&str, &[&str])]) {
        const SLOTS: &str = "@prefix : <http://ex/> .\n:x :p ( 1 undef 3 ) ; :w 5 .\n:y :p ( 5 3 ) ; :w 3 .\n:z :w 2 .\n";
        let dir = scratch(name);
        let (source, dest) = (source(&dir, "slots.ttl", SLOTS), dir.join("slots.h5"));
        convert_with(&[&source], None, &dest, None, &with_sequences()).unwrap();
        let bg = BeakGraph::open(&dest).unwrap().with_rdf_array(true);
        for (group, expected) in groups {
            let mut variables: Vec<&str> = group.split('?').skip(1).map(|v| &v[..1]).filter(|v| *v != "l").collect();
            variables.sort_unstable();
            variables.dedup();
            let head: String = variables.iter().map(|v| format!("?{v} ")).collect();
            let answer = tsv(&bg, &format!("PREFIX : <http://ex/> SELECT {head}{{ {group} }}"));
            let value = |v: &str| if v.is_empty() { "-".into() } else { v.replace("<http://ex/", "").replace('>', "") };
            let mut rows: Vec<String> =
                answer.lines().skip(1).map(|row| row.split('\t').map(value).collect::<Vec<_>>().join(" ")).collect();
            rows.sort_unstable();
            assert_eq!(rows, *expected, "{group}");
        }
        drop(bg);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_filter_reads_what_the_group_binds_where_a_sequence_has_an_empty_slot() {
        holds(
            "slot-filters",
            &[
                ("?s :p ( ?a ?b ?c ) . ?s :w ?b FILTER(?b = 5)", &["1 5 3 x"]),
                ("?s :p ( ?a ?b ?c ) . ?s :w ?b FILTER(BOUND(?b))", &["1 5 3 x"]),
                ("?s :p ( ?a ?b ?c ) . ?s :w ?b FILTER(?b > ?c)", &["1 5 3 x"]),
                ("?s :p ( ?a ?b ?c ) . ?s :w ?b FILTER(COALESCE(?b, 0) = 5)", &["1 5 3 x"]),
                ("?s :p ( ?a ?b ?c ) . ?s :w ?b FILTER(?a = 1 && ?b = 5)", &["1 5 3 x"]),
                ("?s :p ( ?a ?b ?c ) . ?s :w ?b FILTER(!BOUND(?b))", &[]),
                ("?s :p ( ?a ?b ?c ) FILTER(!BOUND(?b))", &["1 - 3 x"]),
                ("?s :p ( ?a ?b ?c ) OPTIONAL { ?s :w ?b } FILTER(?b = 5)", &["1 5 3 x"]),
                ("?s :p ( ... ?b ) . { ?t :w ?b } UNION { ?t :p ( ?b ... ) } FILTER(?b = 3)", &["3 x y", "3 y y"]),
                ("?s :p ?l UNNEST(?l AS ?m AT ?i) ?t :w ?m FILTER(?m = 5)", &["1 5 y x", "2 5 x x"]),
                ("?s :p ?l UNNEST(?l AS ?m AT ?i) ?t :w ?m FILTER(BOUND(?m) && ?i = 2)", &["2 2 x z", "2 3 x y", "2 3 y y", "2 5 x x"]),
                // A group that is run for each row of what is before it reads that row's values.
                ("?t :w ?m { ?s :p ( ?a ?m ?c ) FILTER(BOUND(?m)) }", &["1 3 2 x z", "1 3 3 x y", "1 3 5 x x"]),
            ],
        );
    }

    #[test]
    fn an_unnest_joins_with_the_value_its_variable_has() {
        holds(
            "unnest-joins",
            &[
                ("VALUES ?m { 3 } ?s :p ?l UNNEST(?l AS ?m AT ?i)", &["2 3 x", "2 3 y", "3 3 x"]),
                ("VALUES ?i { 2 } ?s :p ?l UNNEST(?l AS ?m AT ?i)", &["2 - x", "2 3 y"]),
                ("?t :w ?m . ?s :p ?l UNNEST(?l AS ?m AT ?i)", &["1 5 y x", "2 2 x z", "2 3 x y", "2 3 y y", "2 5 x x", "3 3 x y"]),
                // The value comes from what is written after it too, which may be run first.
                ("?s :p ?l UNNEST(?l AS ?m) VALUES ?m { 5 1 }", &["1 x", "1 x", "5 x", "5 y"]),
                ("?s :p ?l UNNEST(?l AS ?m) ?s :w 3 . VALUES ?m { 1 3 }", &["3 y"]),
                (
                    "?s :p ?l UNNEST(?l AS ?m) UNNEST(?l AS ?m AT ?i)",
                    &["1 1 x", "1 1 x", "1 5 y", "2 - x", "2 1 x", "2 3 x", "2 3 y", "3 3 x", "3 3 x"],
                ),
                // The member and its position under one name: where they are the same.
                ("?s :p ?l UNNEST(?l AS ?m AT ?m)", &["1 x", "2 x", "3 x"]),
                ("?s :w ?m . ?s :p ?l UNNEST(?l AS ?m AT ?m)", &[]),
                // In a group of its own, an OPTIONAL, an EXISTS and a MINUS.
                ("?s :w ?m { ?s :p ?l UNNEST(?l AS ?m) }", &["3 y", "5 x"]),
                ("?s :w ?m OPTIONAL { ?s :p ?l UNNEST(?l AS ?m AT ?i) }", &["- 2 z", "2 3 y", "2 5 x"]),
                ("?s :w ?m FILTER EXISTS { ?s :p ?l UNNEST(?l AS ?m) }", &["3 y", "5 x"]),
                ("?s :w ?m FILTER NOT EXISTS { ?t :p ?l UNNEST(?l AS ?i AT ?m) }", &["- 5 x -"]),
                ("?s :w ?m MINUS { ?s :p ?l UNNEST(?l AS ?m) }", &["2 z"]),
            ],
        );
    }

    #[test]
    fn the_sequences_of_a_store_are_read_either_way() {
        let off = BeakGraph::open(testdata("rich/rich.h5")).unwrap();
        let on = BeakGraph::open(testdata("rich/rich.h5")).unwrap().with_rdf_array(true);
        assert!(off.dictionary().num_sequences() > 0);
        assert_eq!(nquads(&off), nquads(&on));
        for query in ["SELECT * { GRAPH ?g { ?s ?p ?o } } ORDER BY ?o ?s", "SELECT DISTINCT ?o { ?s ?p ?o } ORDER BY ?o"] {
            assert_eq!(tsv(&off, query), tsv(&on, query), "{query}");
        }
        assert!(tsv(&off, "SELECT ?o { ?s ?p ?o }").lines().any(|l| l.starts_with('(')), "a sequence in the results");
    }
}

#[cfg(feature = "endpoint")]
#[test]
fn an_endpoint_reads_queries_as_it_is_told() {
    use std::io::{Read, Write};
    let dir = scratch("endpoint");
    drop((lists(&dir, &BuildOptions::default()), lists(&dir, &with_sequences())));
    let ask = |store: &str, rdf_array: bool, query: &str| -> String {
        let mut config = beakgraph::endpoint::Config::new(dir.join(store));
        (config.port, config.rdf_array) = (0, rdf_array);
        let endpoint = beakgraph::endpoint::Endpoint::start(config).unwrap();
        let mut stream = std::net::TcpStream::connect(("127.0.0.1", endpoint.addr().port())).unwrap();
        write!(
            stream,
            "POST /rdf HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\nAccept: text/csv, text/plain;q=0.5\r\nContent-Type: application/sparql-query\r\nContent-Length: {}\r\n\r\n{query}",
            query.len()
        )
        .unwrap();
        let mut answer = String::new();
        stream.read_to_string(&mut answer).unwrap();
        endpoint.stop();
        answer
    };
    let pattern = "PREFIX : <http://ex/> SELECT ?x { ?s :p ( 1 ( ?x ) ) }";
    for (store, rdf_array, found) in [("off.h5", false, true), ("on.h5", true, true), ("off.h5", true, false), ("on.h5", false, false)] {
        let answer = ask(store, rdf_array, pattern);
        assert!(answer.starts_with("HTTP/1.1 200"), "{answer}");
        assert_eq!(answer.contains("http://ex/b"), found, "{store}, rdf-array {rdf_array}: {answer}");
    }
    let unnest = "SELECT ?x { ?s ?p ?o UNNEST(?o AS ?x) }";
    assert!(ask("on.h5", true, unnest).starts_with("HTTP/1.1 200"));
    let refused = ask("on.h5", false, unnest);
    assert!(refused.starts_with("HTTP/1.1 400") && refused.contains("rdf-array is off"), "{refused}");
    let _ = std::fs::remove_dir_all(&dir);
}
