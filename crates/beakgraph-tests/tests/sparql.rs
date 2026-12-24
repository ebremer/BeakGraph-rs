//! SPARQL over stores (feature `sparql`): our answers against the reference
//! endpoint's, recorded in `testdata/sparql` (see `make_expected.py` there),
//! and what the reference cannot be asked.

#![cfg(feature = "sparql")]

use std::collections::BTreeMap;
use std::path::PathBuf;

use beakgraph::sparql::{QueryOptions, QueryResults, QueryResultsFormat, write_results};
use beakgraph::term::UNION_GRAPH;
use beakgraph::{BeakGraph, Term};
use serde_json::Value;

fn testdata(path: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../testdata").join(path)
}

/// A query of a set, with what opens its block.
struct Case {
    text: String,
    known: Option<String>,
    /// Rows that come in another order than the reference's, and why.
    known_order: Option<String>,
    reference_fails: bool,
    options: QueryOptions,
}

fn cases(set: &str) -> (Vec<Case>, Option<String>) {
    let text = std::fs::read_to_string(testdata(set)).unwrap().replace("\r\n", "\n");
    let mut base = None;
    let mut cases = Vec::new();
    for block in text.split("\n----\n").filter(|b| !b.trim().is_empty()) {
        let mut case =
            Case { text: block.to_owned(), known: None, known_order: None, reference_fails: false, options: QueryOptions::default() };
        for line in block.lines().map(str::trim) {
            let Some((key, value)) = line.strip_prefix('#').and_then(|l| l.split_once(':')) else { continue };
            let value = value.trim().to_owned();
            match key {
                "known" => case.known = Some(value),
                "known-order" => case.known_order = Some(value),
                "reference-fails" => case.reference_fails = true,
                "default-graph-uri" => case.options.default_graphs.push(value),
                "named-graph-uri" => case.options.named_graphs.push(value),
                "base" => base = Some(value),
                _ => {}
            }
        }
        cases.push(case);
    }
    (cases, base)
}

/// A term of SPARQL JSON results, blank nodes all alike (their labels are the
/// engine's), `xsd:string` written as the plain literal it is.
fn term(v: &Value) -> String {
    let s = |key: &str| v.get(key).and_then(Value::as_str).unwrap_or("");
    match s("type") {
        "uri" => format!("<{}>", s("value")),
        "bnode" => "_:".to_owned(),
        "triple" => {
            let t = &v["value"];
            format!("<<( {} {} {} )>>", term(&t["subject"]), term(&t["predicate"]), term(&t["object"]))
        }
        "seq" => {
            let elements: Vec<String> = v["value"].as_array().unwrap().iter().map(term).collect();
            format!("( {} )", elements.join(" "))
        }
        "undef" => "undef".to_owned(),
        _ => {
            let datatype = match s("datatype") {
                "http://www.w3.org/2001/XMLSchema#string" => "",
                d => d,
            };
            format!("{:?}^^{datatype}@{}--{}", s("value"), s("xml:lang"), s("its:dir"))
        }
    }
}

/// What a query answered: a boolean, or variables and rows - rows sorted
/// unless the query orders them.
#[derive(Debug, PartialEq)]
enum Answer {
    Boolean(bool),
    Rows(Vec<String>, Vec<Vec<String>>),
    Triples(Vec<String>),
}

fn from_srj(srj: &Value, ordered: bool) -> Answer {
    if let Some(b) = srj.get("boolean").and_then(Value::as_bool) {
        return Answer::Boolean(b);
    }
    let vars: Vec<String> =
        srj["head"]["vars"].as_array().map(|a| a.iter().map(|v| v.as_str().unwrap().to_owned()).collect()).unwrap_or_default();
    let mut rows: Vec<Vec<String>> = srj["results"]["bindings"]
        .as_array()
        .unwrap()
        .iter()
        .map(|b| vars.iter().map(|v| b.get(v).map(term).unwrap_or_default()).collect())
        .collect();
    if !ordered {
        rows.sort();
    }
    Answer::Rows(vars, rows)
}

fn from_nt(nt: &str) -> Answer {
    let mut lines: Vec<String> = nt
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .map(|l| {
            // Blank node labels are the engine's.
            let mut out = String::new();
            let mut rest = l;
            while let Some(at) = rest.find("_:") {
                out.push_str(&rest[..at + 2]);
                rest = &rest[at + 2..];
                rest = &rest[rest.find(' ').unwrap_or(rest.len())..];
            }
            out.push_str(rest);
            out
        })
        .collect();
    lines.sort();
    Answer::Triples(lines)
}

fn ours(bg: &BeakGraph, case: &Case) -> beakgraph::Result<Answer> {
    let query = bg.parse_query(&case.text)?;
    let results = bg.evaluate(&query, &case.options)?;
    let graph = matches!(results, QueryResults::Graph(_));
    let mut out = Vec::new();
    write_results(results, QueryResultsFormat::Json, &mut out)?;
    let text = String::from_utf8(out).unwrap();
    Ok(if graph { from_nt(&text) } else { from_srj(&serde_json::from_str(&text).unwrap(), ordered(&case.text)) })
}

fn ordered(query: &str) -> bool {
    query.to_ascii_uppercase().contains("ORDER BY")
}

/// Runs a query set over `store` and compares each answer with the reference's.
fn against_reference(set: &str, store: &str, rdf_array: bool) {
    let (cases, base) = cases(&format!("sparql/{set}.rq"));
    let expected: Vec<Value> =
        serde_json::from_str(&std::fs::read_to_string(testdata(&format!("sparql/{set}.expected.json"))).unwrap()).unwrap();
    assert_eq!(cases.len(), expected.len(), "{set}: one recorded answer a query");
    let mut bg = BeakGraph::open(testdata(store)).unwrap().with_rdf_array(rdf_array);
    bg.set_base(base.as_deref()).unwrap();
    let (mut same, mut known) = (0, 0);
    let mut failures = Vec::new();
    for (i, (case, expected)) in cases.iter().zip(&expected).enumerate() {
        let n = i + 1;
        let got = ours(&bg, case);
        if let Some(error) = expected.get("error") {
            match (case.reference_fails, &got) {
                (true, Ok(_)) | (false, Err(_)) => same += 1,
                (true, Err(e)) => failures.push(format!("{set} #{n}: the reference fails ({error}), and so do we: {e}")),
                (false, Ok(a)) => failures.push(format!("{set} #{n}: the reference refuses it ({error}), we answer {a:?}")),
            }
            continue;
        }
        let got = match got {
            Ok(a) => a,
            Err(e) => {
                failures.push(format!("{set} #{n}: {e}\n{}", case.text));
                continue;
            }
        };
        let want = match (expected.get("srj"), expected.get("nt")) {
            (Some(srj), _) => from_srj(srj, ordered(&case.text)),
            (_, Some(nt)) => from_nt(nt.as_str().unwrap()),
            _ => panic!("{set} #{n}: an entry is srj, nt or error"),
        };
        if let Some(why) = &case.known {
            // A difference that went away is no longer known: the line goes.
            if got == want {
                failures.push(format!("{set} #{n}: known to differ ({why}), and the same as the reference"));
            }
            known += 1;
            continue;
        }
        if got == want {
            same += 1;
        } else {
            failures.push(format!("{set} #{n}:\n{}\nreference: {want:?}\nours:      {got:?}", case.text));
        }
    }
    eprintln!("{set}: {same} as the reference, {known} known to differ, {} not", failures.len());
    assert!(failures.is_empty(), "{}", failures.join("\n\n"));
}

#[test]
fn answers_as_the_reference_gives_them() {
    against_reference("sq", "sparql/sq.h5", false);
}

/// What an expression gives is the term it was given or written with, where it
/// computes nothing, and a triple term may have a sequence as its object.
#[test]
fn expressions_give_the_terms_the_reference_gives() {
    against_reference("terms", "sparql/terms.h5", true);
}

/// Which values are equal, sequences among them, which terms `DISTINCT` tells
/// apart in an aggregate, what `COUNT` passes over, and what a cast makes.
#[test]
fn values_compare_and_are_cast_as_in_the_reference() {
    against_reference("values", "sparql/values.h5", true);
}

/// Integers past 64 bits and decimals past 18 digits after the point, which the
/// evaluator does not hold: computed with, compared, cast, added up, tested.
#[test]
fn numbers_past_those_the_evaluator_holds_are_computed_with_as_in_the_reference() {
    against_reference("wide", "sparql/wide.h5", true);
}

/// What a query computes with a literal written in it: numbers that are none of
/// their type, floats as doubles, durations with numbers, and patterns of
/// `REGEX` and `REPLACE` that look around and back.
#[test]
fn literals_are_computed_with_as_in_the_reference() {
    against_reference("literals", "sparql/literals.h5", true);
}

/// Durations times and by numbers, and by one another: exact, in the datatype
/// they were and in their least form, where the reference has an `xsd:duration`
/// as Java writes it, or fails.
#[test]
fn durations_are_computed_with() {
    let bg = BeakGraph::open(testdata("sparql/literals.h5")).unwrap();
    let day_time =
        |s: &str, expression: &str| (format!("\"{s}\"^^http://www.w3.org/2001/XMLSchema#dayTimeDuration@--"), expression.to_owned());
    let year_month =
        |s: &str, expression: &str| (format!("\"{s}\"^^http://www.w3.org/2001/XMLSchema#yearMonthDuration@--"), expression.to_owned());
    let decimal = |s: &str, expression: &str| (format!("\"{s}\"^^http://www.w3.org/2001/XMLSchema#decimal@--"), expression.to_owned());
    let none = |expression: &str| (String::new(), expression.to_owned());
    for (expected, expression) in [
        day_time("P2D", "'P1D'^^xsd:dayTimeDuration * 2"),
        day_time("P1DT12H", "'P1D'^^xsd:dayTimeDuration * 1.5"),
        day_time("P1DT12H", "'P1D'^^xsd:dayTimeDuration * '1.5'^^xsd:float"),
        day_time("-P1D", "'P1D'^^xsd:dayTimeDuration * -1"),
        day_time("PT0S", "'P1D'^^xsd:dayTimeDuration * 0"),
        day_time("PT8H", "'P1D'^^xsd:dayTimeDuration / 3"),
        day_time("PT3H25M42.857142857142857143S", "'P1D'^^xsd:dayTimeDuration / 7"),
        day_time("PT2H24M", "'P1D'^^xsd:dayTimeDuration * 0.1e0"),
        day_time("P1D", "('2020-01-03T00:00:00Z'^^xsd:dateTime - '2020-01-01T00:00:00Z'^^xsd:dateTime) / 2"),
        day_time("P1DT23H", "'P1D'^^xsd:dayTimeDuration * 2 - 'PT1H'^^xsd:dayTimeDuration"),
        year_month("P6M", "'P1Y'^^xsd:yearMonthDuration / 2"),
        // Half a month is one more.
        year_month("P7M", "'P1Y1M'^^xsd:yearMonthDuration / 2"),
        decimal("2.0", "'P2D'^^xsd:dayTimeDuration / 'P1D'^^xsd:dayTimeDuration"),
        decimal("-2.0", "'-P1D'^^xsd:dayTimeDuration / 'PT12H'^^xsd:dayTimeDuration"),
        decimal("1.5", "'PT1.5S'^^xsd:dayTimeDuration / 'PT1S'^^xsd:dayTimeDuration"),
        decimal("12.0", "'P1Y'^^xsd:yearMonthDuration / 'P1M'^^xsd:yearMonthDuration"),
        none("'P1D'^^xsd:dayTimeDuration / 0"),
        none("'P1D'^^xsd:dayTimeDuration * 'INF'^^xsd:double"),
        none("'P1D'^^xsd:dayTimeDuration * 'NaN'^^xsd:double"),
        none("'P1D'^^xsd:dayTimeDuration * '300'^^xsd:byte"),
        none("'P1D'^^xsd:dayTimeDuration / 'PT0S'^^xsd:dayTimeDuration"),
        none("'P1Y'^^xsd:yearMonthDuration / 'P1D'^^xsd:dayTimeDuration"),
        // A part of a month beside days has no length.
        none("'P1M1D'^^xsd:duration / 2"),
    ] {
        let query = format!("PREFIX xsd: <http://www.w3.org/2001/XMLSchema#> SELECT ({expression} AS ?r) {{}}");
        assert_eq!(rows(&bg, &query), [[expected]], "{expression}");
    }
}

/// A pattern that would go back for as good as ever ends the query with an
/// error that says so, and so does one the engine cannot take: no row is left
/// out for it.
#[test]
fn a_pattern_that_takes_too_long_ends_the_query() {
    let bg = BeakGraph::open(testdata("sparql/literals.h5")).unwrap();
    let failed = |query: &str| {
        let mut out = Vec::new();
        let answer = bg.query(query).and_then(|a| write_results(a, QueryResultsFormat::Json, &mut out));
        answer.err().unwrap_or_else(|| panic!("{query}: {}", String::from_utf8_lossy(&out))).to_string()
    };
    let text = "a".repeat(60);
    let why = failed(&format!("SELECT (REGEX('{text}', '(a|aa)+(?!a|$)b') AS ?r) {{}}"));
    assert!(why.contains("a pattern of REGEX or REPLACE is too much for a text"), "{why}");
    let why = failed("ASK { ?s ?p ?o FILTER(REGEX(STR(?o), '(?=a)+a')) }");
    assert!(why.contains("a pattern of REGEX or REPLACE is not supported"), "{why}");
}

#[test]
fn relative_iris_as_the_reference_serves_them() {
    against_reference("relative", "export/quads.h5", false);
}

/// Our rows of each query of `order.rq` over `store`, in the order they come
/// in, held to the reference's in `expected`, in the order it gave them - but
/// for a query whose block says why they come in another (`#known-order`),
/// which must give the same rows, in another order.
fn in_the_references_order(queries: &str, store: &str, expected: &str) {
    let (cases, _) = cases(queries);
    let expected: Vec<Value> = serde_json::from_str(&std::fs::read_to_string(testdata(expected)).unwrap()).unwrap();
    assert_eq!(cases.len(), expected.len(), "{store}: one recorded answer a query");
    let bg = BeakGraph::open(testdata(store)).unwrap();
    let (mut same, mut known) = (0, 0);
    let mut failures = Vec::new();
    for (i, (case, expected)) in cases.iter().zip(&expected).enumerate() {
        let n = i + 1;
        let want = from_srj(&expected["srj"], true);
        let query = bg.parse_query(&case.text).unwrap();
        let mut out = Vec::new();
        write_results(bg.evaluate(&query, &case.options).unwrap(), QueryResultsFormat::Json, &mut out).unwrap();
        let got = from_srj(&serde_json::from_slice(&out).unwrap(), true);
        let sorted = |a: &Answer| match a {
            Answer::Rows(vars, rows) => {
                let mut rows = rows.clone();
                rows.sort();
                (vars.clone(), rows)
            }
            _ => unreachable!("rows"),
        };
        match (&case.known_order, got == want) {
            (None, true) => same += 1,
            (Some(_), false) if sorted(&got) == sorted(&want) => known += 1,
            (Some(why), true) => failures.push(format!("{store} #{n}: known to come in another order ({why}), and in the reference's")),
            _ => failures.push(format!("{store} #{n}:\n{}\nreference: {want:?}\nours:      {got:?}", case.text)),
        }
    }
    eprintln!("{store}: {same} in the reference's order, {known} known in another, {} not", failures.len());
    assert!(failures.is_empty(), "{}", failures.join("\n\n"));
}

/// Patterns joined as the reference joins them: a store without VoID
/// statistics in the order of Jena's fixed weights, as the reference falls
/// back to them; one with statistics in the order of its counts - each
/// after Jena's optimizer has merged the patterns joined, cut them where
/// a filter is placed, put an equated term in place of its variable, and set
/// what a row before an `OPTIONAL`, a `BIND`, a `VALUES`, a `LATERAL` or (the
/// reference's own `MinusJoin`) a `MINUS` binds. With statistics, a pattern
/// run once a row of what is before it is ordered against the first such
/// row's values (`first.rq`).
#[test]
fn rows_come_in_the_references_order() {
    in_the_references_order("sparql/order.rq", "sparql/sq.h5", "sparql/order.expected.json");
    in_the_references_order("sparql/order.rq", "sparql/sq-void.h5", "sparql/order-void.expected.json");
    in_the_references_order("sparql/first.rq", "sparql/first.h5", "sparql/first.expected.json");
    in_the_references_order("sparql/first.rq", "sparql/first-void.h5", "sparql/first-void.expected.json");
}

fn rows(bg: &BeakGraph, query: &str) -> Vec<Vec<String>> {
    match ours(
        bg,
        &Case { text: query.to_owned(), known: None, known_order: None, reference_fails: false, options: QueryOptions::default() },
    )
    .unwrap()
    {
        Answer::Rows(_, rows) => rows,
        other => panic!("rows expected: {other:?}"),
    }
}

#[test]
fn a_service_is_refused_before_anything_is_evaluated() {
    let bg = BeakGraph::open(testdata("sparql/sq.h5")).unwrap();
    // The query is refused, not its first row: the evaluator would come to the SERVICE after the rest.
    let query = "SELECT * { ?a ?b ?c . ?d ?e ?f . SERVICE <http://example.org/sparql> { ?a ?b ?x } }";
    let refused = bg.query(query).err().expect("refused");
    assert_eq!(refused.to_string(), "The service <http://example.org/sparql> is not supported");
    // In an EXISTS too.
    assert!(bg.query("ASK { ?s ?p ?o FILTER EXISTS { SERVICE <http://example.org/sparql> { ?s ?p ?o } } }").is_err());
    // SILENT: one solution that binds nothing.
    let silent = "SELECT (COUNT(*) AS ?n) { SERVICE SILENT <http://example.org/sparql> { ?s ?p ?o } }";
    assert_eq!(rows(&bg, silent), vec![vec!["\"1\"^^http://www.w3.org/2001/XMLSchema#integer@--".to_owned()]]);
}

#[test]
fn select_star_lists_variables_as_jena_does() {
    let bg = BeakGraph::open(testdata("sparql/sq.h5")).unwrap();
    let vars = |q: &str| match bg.query(q).unwrap() {
        QueryResults::Solutions(s) => s.variables().iter().map(|v| v.as_str().to_owned()).collect::<Vec<_>>(),
        _ => panic!("solutions expected"),
    };
    assert_eq!(vars("SELECT * WHERE { GRAPH ?g { ?s ?p ?o } }"), ["s", "p", "o", "g"]);
    assert_eq!(
        vars("# SELECT ?x\nPREFIX e: <http://ex/select*> SELECT DISTINCT * { ?s ?p ?o BIND(1 AS ?x) ?s a ?t }"),
        ["s", "p", "o", "x", "t"]
    );
    assert_eq!(vars("SELECT * { ?r <http://ex/says> <<( ?a ?b ?c )>> }"), ["r", "a", "b", "c"]);
    // Listed, they stay as listed.
    assert_eq!(vars("SELECT ?o ?g ?s { GRAPH ?g { ?s ?p ?o } }"), ["o", "g", "s"]);
    assert_eq!(vars("SELECT * { { SELECT ?z ?y { ?y ?p ?z } } }"), ["z", "y"]);
    // What an object's [ ... ] or ( ... ) holds comes after the triple, as the reference's endpoint answers.
    assert_eq!(vars("SELECT * { ?s <http://ex/p> [ <http://ex/q> ?r ; <http://ex/k> [ <http://ex/q> ?k ] ] }"), ["s", "r", "k"]);
    assert_eq!(vars("SELECT * { ?s <http://ex/p> ( ?a ( ?b ?c ) ?d ) }"), ["s", "a", "b", "c", "d"]);
    assert_eq!(
        vars("SELECT * { ( ?x ?y ) <http://ex/r> ?z . GRAPH ?g { ?s ?p ( ( ?a ) ?b ) , ?o } }"),
        ["x", "y", "z", "s", "p", "a", "b", "o", "g"]
    );
    assert_eq!(
        vars("SELECT * { ?s <http://ex/q>/<http://ex/r> ( ?x ) . BIND(1 AS ?one) ( ?e ) <http://ex/p> ?f }"),
        ["s", "x", "one", "e", "f"]
    );
    // A blank node the query labels holds nothing.
    assert_eq!(vars("SELECT * { _:b <http://ex/p> ?x . ?s <http://ex/q> _:b }"), ["x", "s"]);
}

#[test]
fn triple_terms_give_back_their_stored_parts() {
    let bg = BeakGraph::open(testdata("rich/rich.h5")).unwrap();
    // The parts of `<<( _:bn ex:b "007"^^xsd:int )>>` are its own: the object
    // keeps its datatype, which a value would not.
    let found = rows(&bg, "SELECT ?o (DATATYPE(?o) AS ?d) WHERE { ?r <http://ex/says> <<( ?s <http://ex/b> ?o )>> FILTER(isLiteral(?o)) }");
    assert_eq!(
        found,
        [
            vec![r#""7"^^http://www.w3.org/2001/XMLSchema#int@--"#, "<http://www.w3.org/2001/XMLSchema#int>"],
            vec![r#""lit"^^@en--rtl"#, "<http://www.w3.org/1999/02/22-rdf-syntax-ns#dirLangString>"],
        ]
    );
    // Taken apart and joined again, a triple term finds itself.
    let again =
        rows(&bg, "SELECT ?t WHERE { ?r <http://ex/says> ?t . ?r <http://ex/says> <<( ?s ?p ?o )>> FILTER(?t = <<( ?s ?p ?o )>>) }");
    assert_eq!(again.len(), 4);
}

#[test]
fn sequences_go_out_as_sequences() {
    let bg = BeakGraph::open(testdata("rich/rich.h5")).unwrap();
    // Counting them reads ids, not terms.
    assert_eq!(
        rows(&bg, "SELECT (COUNT(*) AS ?n) WHERE { <http://ex/q> <http://ex/seq> ?o }"),
        [[r#""5"^^http://www.w3.org/2001/XMLSchema#integer@--"#]]
    );
    // Each one a sequence of SPARQL-array's JSON results, as the store holds it.
    let mut out = Vec::new();
    let results = bg.query("SELECT ?o WHERE { <http://ex/q> <http://ex/seq> ?o }").unwrap();
    assert_eq!(write_results(results, QueryResultsFormat::Json, &mut out).unwrap(), 5);
    let json: Value = serde_json::from_slice(&out).unwrap();
    let bindings = json["results"]["bindings"].as_array().unwrap();
    assert!(bindings.iter().all(|b| b["o"]["type"] == "seq"), "{json}");
    let d = bg.dictionary();
    let stored: std::collections::BTreeSet<String> = (d.first_sequence_id()..=d.num_objects())
        .filter(|&id| {
            bg.quads_matching(None, Some(&Term::iri("http://ex/q")), Some(&Term::iri("http://ex/seq")), Some(&d.object(id).unwrap()))
                .unwrap()
                .next()
                .is_some()
        })
        .map(|id| d.object(id).unwrap().to_string())
        .collect();
    let given: std::collections::BTreeSet<String> = bg
        .query("SELECT ?o WHERE { <http://ex/q> <http://ex/seq> ?o }")
        .map(|r| match r {
            QueryResults::Solutions(s) => {
                s.map(|s| beakgraph::sparql::sequence_of(s.unwrap().get("o").unwrap()).unwrap().to_string()).collect()
            }
            _ => unreachable!(),
        })
        .unwrap();
    assert_eq!(given, stored);
}

#[test]
fn relative_iris_without_a_base_go_out_as_stored() {
    let bg = BeakGraph::open(testdata("export/quads.h5")).unwrap();
    assert_eq!(rows(&bg, "SELECT ?s ?o WHERE { ?s <http://ex/rel> ?o }"), [["<>", "<sib.png>"]]);
}

#[test]
fn the_union_graph_through_find() {
    let bg = BeakGraph::open(testdata("export/named.h5")).unwrap();
    let union = Term::iri(UNION_GRAPH);
    let quads: Vec<String> = bg.quads_matching(Some(&union), None, None, None).unwrap().map(|q| q.unwrap().to_string()).collect();
    assert_eq!(
        quads,
        [
            "<http://ex/s> <http://ex/p> <http://ex/o> <urn:x-arq:UnionGraph> .",
            "<http://ex/s> <http://ex/q> <http://ex/o> <urn:x-arq:UnionGraph> .",
        ]
    );
    assert_eq!(bg.count(Some(&union), None, None, None).unwrap(), 2);
    // Every graph, each quad in its own: three.
    assert_eq!(bg.count(None, None, None, None).unwrap(), 3);
    let p = Term::iri("http://ex/p");
    assert_eq!(bg.count(Some(&union), None, Some(&p), None).unwrap(), 1);
}

#[test]
fn query_options_replace_the_dataset_clauses() {
    let bg = BeakGraph::open(testdata("sparql/sq.h5")).unwrap();
    let query = bg.parse_query("SELECT ?o FROM <http://ex/g1> WHERE { <http://ex/s> <http://ex/p> ?o }").unwrap();
    let count = |options: &QueryOptions| match bg.evaluate(&query, options).unwrap() {
        QueryResults::Solutions(s) => s.count(),
        _ => panic!(),
    };
    assert_eq!(count(&QueryOptions::default()), 1);
    let g2 = {
        let mut o = QueryOptions::default();
        o.default_graphs = vec!["http://ex/g2".into()];
        o
    };
    assert_eq!(count(&g2), 1);
    let both = {
        let mut o = QueryOptions::default();
        o.default_graphs = vec!["http://ex/g1".into(), "http://ex/g3".into()];
        o
    };
    // The same triple in two graphs of the merge: once.
    assert_eq!(count(&both), 1);
    let named_only = {
        let mut o = QueryOptions::default();
        o.named_graphs = vec!["http://ex/g1".into()];
        o
    };
    assert_eq!(count(&named_only), 0);
    let union = bg.parse_query("SELECT ?o WHERE { <http://ex/s> <http://ex/p> ?o }").unwrap();
    let options = {
        let mut o = QueryOptions::default();
        o.union_default_graph = true;
        o
    };
    let QueryResults::Solutions(s) = bg.evaluate(&union, &options).unwrap() else { panic!() };
    // ex:o in g1, g3 and the blank graph, "o"@en-US in g2: two values.
    assert_eq!(s.count(), 2);
}

#[test]
fn results_formats() {
    let bg = BeakGraph::open(testdata("sparql/sq.h5")).unwrap();
    let write = |q: &str, format| {
        let mut out = Vec::new();
        let n = write_results(bg.query(q).unwrap(), format, &mut out).unwrap();
        (n, String::from_utf8(out).unwrap())
    };
    let q = "SELECT ?n WHERE { <http://ex/carol> <http://ex/name> ?n }";
    assert_eq!(write(q, QueryResultsFormat::Tsv), (1, "?n\n\"Carol\"@en-GB\n".to_owned()));
    assert_eq!(write(q, QueryResultsFormat::Csv), (1, "n\r\nCarol\r\n".to_owned()));
    let (_, xml) = write(q, QueryResultsFormat::Xml);
    assert!(xml.contains(r#"<literal xml:lang="en-GB">Carol</literal>"#), "{xml}");
    assert_eq!(write("ASK { ?s ?p ?o }", QueryResultsFormat::Json), (1, r#"{"head":{},"boolean":true}"#.to_owned()));
    let (n, nt) = write(
        "CONSTRUCT { ?s <http://ex/n> ?n } WHERE { <http://ex/carol> <http://ex/name> ?n . BIND(<http://ex/carol> AS ?s) }",
        QueryResultsFormat::Json,
    );
    assert_eq!((n, nt.as_str()), (1, "<http://ex/carol> <http://ex/n> \"Carol\"@en-GB .\n"));
}

#[test]
fn count_of_quads_by_graph_agrees_with_the_index() {
    let bg = BeakGraph::open(testdata("sparql/sq.h5")).unwrap();
    let mut by_graph = BTreeMap::new();
    for row in rows(&bg, "SELECT ?g (COUNT(*) AS ?n) WHERE { GRAPH ?g { ?s ?p ?o } } GROUP BY ?g") {
        by_graph.insert(row[0].clone(), row[1].clone());
    }
    assert_eq!(by_graph.len(), 4);
    let g1 = Term::iri("http://ex/g1");
    assert_eq!(
        by_graph["<http://ex/g1>"],
        format!("{:?}^^http://www.w3.org/2001/XMLSchema#integer@--", bg.count(Some(&g1), None, None, None).unwrap().to_string())
    );
}

/// The results writers, which add sequences to what `sparesults` writes, write
/// every other answer as it does, byte for byte: each query of both sets, in
/// each format.
#[test]
fn the_writers_write_what_sparesults_writes() {
    let mut compared = 0;
    for (set, store) in [("sparql/sq.rq", "sparql/sq.h5"), ("sparql/relative.rq", "export/quads.h5")] {
        let (cases, base) = cases(set);
        let mut bg = BeakGraph::open(testdata(store)).unwrap();
        bg.set_base(base.as_deref()).unwrap();
        for case in &cases {
            let Ok(query) = bg.parse_query(&case.text) else { continue };
            for format in [QueryResultsFormat::Json, QueryResultsFormat::Xml, QueryResultsFormat::Csv, QueryResultsFormat::Tsv] {
                let Ok(QueryResults::Solutions(solutions)) = bg.evaluate(&query, &case.options) else { continue };
                let mut theirs = Vec::new();
                let mut writer = sparesults::QueryResultsSerializer::from_format(format)
                    .serialize_solutions_to_writer(&mut theirs, solutions.variables().to_vec())
                    .unwrap();
                for solution in solutions {
                    writer.serialize(&solution.unwrap()).unwrap();
                }
                writer.finish().unwrap();
                let mut ours = Vec::new();
                write_results(bg.evaluate(&query, &case.options).unwrap(), format, &mut ours).unwrap();
                // CSV is Jena's where sparesults quotes too little (`csv_is_quoted_as_the_reference_quotes_it`).
                if format == QueryResultsFormat::Csv && ours != theirs {
                    let QueryResults::Solutions(solutions) = bg.evaluate(&query, &case.options).unwrap() else { unreachable!() };
                    let apart = |t: &oxrdf::Term| match t {
                        oxrdf::Term::NamedNode(n) => n.as_str().contains(','),
                        oxrdf::Term::Literal(l) => l.value().is_empty(),
                        t => matches!(t, oxrdf::Term::Triple(_)),
                    };
                    let mut rows = solutions.map(std::result::Result::unwrap);
                    assert!(rows.any(|s| s.iter().any(|(_, t)| apart(t))), "{}", case.text);
                    continue;
                }
                assert_eq!(String::from_utf8_lossy(&ours), String::from_utf8_lossy(&theirs), "{format:?}\n{}", case.text);
                compared += 1;
            }
        }
    }
    assert!(compared > 300, "only {compared} answers were compared");
}

/// CSV as the reference's endpoint writes it (0.20.0, over these triples):
/// an IRI with a comma in one field, an empty string not an unbound value,
/// and a triple term as TSV spells it, quoted once.
#[test]
fn csv_is_quoted_as_the_reference_quotes_it() {
    let dir = std::env::temp_dir().join("beakgraph-tests").join(format!("csv-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let (source, store) = (dir.join("csv.ttl"), dir.join("csv.h5"));
    std::fs::write(
        &source,
        r#"@prefix : <http://e/> .
<http://e/Paris,_Texas> :name "a,b" , "plain" , "say \"hi\"" .
:t1 :says <<( :a :b "x,\"y\"" )>> . :t2 :says <<( :a :b 42 )>> . :t3 :says <<( <http://e/c,d> :b "l"@en )>> .
:t4 :says <<( :a :b "z"^^:dt )>> . :t5 :says <<( :a :b 1.5 )>> . :t6 :says <<( :a :b "two\nlines" )>> .
:t7 :says <<( :a :b <<( :c :d true )>> )>> .
"#,
    )
    .unwrap();
    beakgraph::convert::convert(&[source.as_path()], None, &store, None).unwrap();
    let bg = BeakGraph::open(&store).unwrap();
    let csv = |q: &str| {
        let mut out = Vec::new();
        write_results(bg.query(q).unwrap(), QueryResultsFormat::Csv, &mut out).unwrap();
        String::from_utf8(out).unwrap()
    };
    let expected = [
        r#"s,o"#,
        r#""http://e/Paris,_Texas","a,b""#,
        r#""http://e/Paris,_Texas",plain"#,
        r#""http://e/Paris,_Texas","say ""hi""""#,
        r#"http://e/t1,"<<( <http://e/a> <http://e/b> ""x,\""y\"""" )>>""#,
        r#"http://e/t2,<<( <http://e/a> <http://e/b> 42 )>>"#,
        r#"http://e/t3,"<<( <http://e/c,d> <http://e/b> ""l""@en )>>""#,
        r#"http://e/t4,"<<( <http://e/a> <http://e/b> ""z""^^<http://e/dt> )>>""#,
        r#"http://e/t5,<<( <http://e/a> <http://e/b> 1.5 )>>"#,
        r#"http://e/t6,"<<( <http://e/a> <http://e/b> ""two\nlines"" )>>""#,
        r#"http://e/t7,<<( <http://e/a> <http://e/b> <<( <http://e/c> <http://e/d> true )>> )>>"#,
    ];
    let got = csv("PREFIX : <http://e/> SELECT ?s ?o { ?s :name|:says ?o } ORDER BY ?s ?o");
    assert_eq!(got.split_terminator("\r\n").collect::<Vec<_>>(), expected);
    assert_eq!(csv(r#"SELECT ?a ?b ?c { BIND("" AS ?a) BIND("x" AS ?c) }"#), "a,b,c\r\n\"\",,x\r\n");
    let _ = std::fs::remove_dir_all(&dir);
}

/// A prefixed name whose local part holds dots apart (`ex:region.USA.13`),
/// which the grammar allows and spargebra stopped at - 14 of the OKN registry's
/// example queries were refused - names its IRI wherever a name may stand:
/// each query gives what it gives with the full IRIs written out.
#[test]
fn prefixed_names_with_dots_apart() {
    use beakgraph::ingest::Normalizer;
    use beakgraph::writer::StoreBuilder;
    let dir = std::env::temp_dir().join(format!("beakgraph-dotted-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let source = dir.join("dotted.nt");
    std::fs::write(
        &source,
        "<http://ex/town.1> <http://ex/partOf> <http://ex/region.USA.13> .\n\
         <http://ex/region.USA.13> <http://ex/partOf> <http://ex/country.USA> .\n\
         <http://ex/town.1> <http://ex/p.q.r> \"a.b.c\" .\n\
         <http://ex/town.1> <http://ex/x..y.z> <http://ex/a.b.c.d> .\n",
    )
    .unwrap();
    let store = dir.join("dotted.h5");
    let mut normalizer = Normalizer::new();
    let mut builder = StoreBuilder::new();
    beakgraph::rdf::read_file(&source, |st| {
        builder.add(&normalizer.quad(st.graph, st.subject, st.predicate, st.object)?);
        Ok(())
    })
    .unwrap();
    builder.write(&store).unwrap();
    let bg = BeakGraph::open(&store).unwrap();
    let cases = [
        ("SELECT ?t WHERE { ?t ex:partOf ex:region.USA.13 . }", "SELECT ?t WHERE { ?t <http://ex/partOf> <http://ex/region.USA.13> . }"),
        ("SELECT ?t WHERE { ?t (ex:partOf)+ ex:country.USA }", "SELECT ?t WHERE { ?t (<http://ex/partOf>)+ <http://ex/country.USA> }"),
        (
            "SELECT ?o ?v WHERE { ex:town.1 ex:p.q.r ?o ; ex:x..y.z ?v FILTER(?v = ex:a.b.c.d) }",
            "SELECT ?o ?v WHERE { <http://ex/town.1> <http://ex/p.q.r> ?o ; <http://ex/x..y.z> ?v FILTER(?v = <http://ex/a.b.c.d>) }",
        ),
        // An escaped dot stays escaped, the one after it is escaped too.
        ("SELECT ?t WHERE { ?t ex:partOf ex:region\\.USA.13 }", "SELECT ?t WHERE { ?t <http://ex/partOf> <http://ex/region.USA.13> }"),
        ("ASK { ex:town.1 ex:p.q.r \"a.b.c\" }", "ASK { <http://ex/town.1> <http://ex/p.q.r> \"a.b.c\" }"),
        (
            "CONSTRUCT { ex:region.USA.13 ex:has ?t } WHERE { ?t ex:partOf ex:region.USA.13 }",
            "CONSTRUCT { <http://ex/region.USA.13> <http://ex/has> ?t } WHERE { ?t <http://ex/partOf> <http://ex/region.USA.13> }",
        ),
    ];
    for (prefixed, full) in cases {
        let prefixed = format!("PREFIX ex: <http://ex/>\n{prefixed}");
        let case = |text: &str| Case {
            text: text.to_owned(),
            known: None,
            known_order: None,
            reference_fails: false,
            options: QueryOptions::default(),
        };
        let a = ours(&bg, &case(&prefixed)).unwrap_or_else(|e| panic!("{prefixed}: {e}"));
        let b = ours(&bg, &case(full)).unwrap();
        assert_eq!(a, b, "{prefixed}");
        assert!(!matches!(&b, Answer::Rows(_, rows) if rows.is_empty()) && b != Answer::Boolean(false), "{full} answers nothing");
    }
    drop(bg);
    let _ = std::fs::remove_dir_all(&dir);
}

/// The functions the reference's SPARQL engine has (`src/sparql/jena-functions.txt`) - a call of any
/// other is an error in its expression, not a refusal of the query - are those the reference jar has
/// (`testdata/java/ListFunctions.java`).
#[test]
fn the_functions_listed_are_the_references() {
    let Some(jar) = std::env::var_os("BEAKGRAPH_REF_JAR") else {
        eprintln!("BEAKGRAPH_REF_JAR is not set: the function list was not compared");
        return;
    };
    // Where the reference writes its logs.
    let out = std::process::Command::new("java")
        .current_dir(std::env::temp_dir())
        .arg("-cp")
        .arg(&jar)
        .arg(testdata("java/ListFunctions.java"))
        .output()
        .unwrap();
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    let listed =
        std::fs::read_to_string(PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../beakgraph/src/sparql/jena-functions.txt")).unwrap();
    assert_eq!(String::from_utf8(out.stdout).unwrap().replace("\r\n", "\n"), listed);
}

/// A query told to stop while its rows come from workers stops: a group's,
/// which asks for the next row after the error, and one written as its rows
/// come. Each here is a product no computer ends.
#[test]
fn a_query_split_among_workers_stops_when_it_is_told_to() {
    let p = "PREFIX p: <http://example.org/prop/>";
    let product = "?s p:value0 ?v . ?a ?b ?c . ?d ?e ?f . ?g ?h ?i . ?j ?k ?l";
    for query in [
        format!("{p} SELECT (COUNT(*) AS ?n) WHERE {{ {product} FILTER(STRLEN(STR(?v)) > 0) }}"),
        format!("{p} SELECT (SUM(STRLEN(STR(?v)) + STRLEN(STR(?l))) AS ?n) WHERE {{ {product} }}"),
        format!("{p} SELECT ?x (MAX(STRLEN(STR(?l))) AS ?n) WHERE {{ {product} }} GROUP BY (STR(?s) AS ?x)"),
        format!("{p} SELECT * WHERE {{ {product} }}"),
        format!("{p} SELECT * WHERE {{ {product} }} ORDER BY ?l"),
    ] {
        let (done, ended) = std::sync::mpsc::channel();
        let text = query.clone();
        std::thread::spawn(move || {
            let bg = BeakGraph::open(testdata("gen/gen.h5")).unwrap();
            let switch = beakgraph::sparql::Cancellation::new();
            let mut options = QueryOptions::default();
            options.cancellation = Some(switch.clone());
            std::thread::spawn(move || {
                std::thread::sleep(std::time::Duration::from_millis(400));
                switch.cancel();
            });
            let json = QueryResultsFormat::Json;
            let answer =
                bg.evaluate_then(&bg.parse_query(&text).unwrap(), &options, Some(json), |a| a.and_then(|a| a.write(json, std::io::sink())));
            done.send(answer.map_err(|e| e.to_string())).unwrap();
        });
        let answer = ended.recv_timeout(std::time::Duration::from_secs(60)).unwrap_or_else(|_| panic!("not ended: {query}"));
        assert!(answer.as_ref().is_err_and(|e| e.contains("cancelled")), "{query}: {answer:?}");
    }
}
