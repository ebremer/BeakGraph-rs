//! BeakGraph's own query planning - aggregates and `DISTINCT` off the index,
//! range filters as ranges of ids, the join order from the store's counts -
//! gives the answers spareval's planning alone gives (`QueryOptions::plain`).

#![cfg(feature = "sparql")]

use std::path::PathBuf;

use beakgraph::BeakGraph;
use beakgraph::sparql::{QueryOptions, QueryResults};

fn testdata(path: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../testdata").join(path)
}

/// The answer as text: rows sorted unless the query orders them; an error as "error".
fn answer(bg: &BeakGraph, query: &str, plain: bool) -> String {
    let options = QueryOptions { plain, ..Default::default() };
    let run = || -> beakgraph::Result<String> {
        let parsed = bg.parse_query(query)?;
        Ok(match bg.evaluate(&parsed, &options)? {
            QueryResults::Boolean(b) => b.to_string(),
            QueryResults::Solutions(solutions) => {
                let vars: Vec<String> = solutions.variables().iter().map(|v| v.as_str().to_owned()).collect();
                let mut rows = Vec::new();
                for s in solutions {
                    let s = s.map_err(|e| beakgraph::Error::Query(e.to_string()))?;
                    rows.push(
                        vars.iter().map(|v| s.get(v.as_str()).map(|t| t.to_string()).unwrap_or_default()).collect::<Vec<_>>().join("\t"),
                    );
                }
                if !query.to_ascii_uppercase().contains("ORDER BY") {
                    rows.sort();
                }
                format!("{}\n{}", vars.join("\t"), rows.join("\n"))
            }
            QueryResults::Graph(triples) => {
                let mut lines = Vec::new();
                for t in triples {
                    lines.push(t.map_err(|e| beakgraph::Error::Query(e.to_string()))?.to_string());
                }
                lines.sort();
                lines.join("\n")
            }
        })
    };
    run().unwrap_or_else(|_| "error".to_owned())
}

fn same(store: &str, queries: &[String]) {
    let bg = BeakGraph::open(testdata(store)).unwrap();
    let mut failures = Vec::new();
    let mut answered = 0;
    for q in queries {
        let (plain, planned) = (answer(&bg, q, true), answer(&bg, q, false));
        if plain != planned {
            failures.push(format!(
                "{store}: {q}\nplain:   {}\nplanned: {}",
                &plain[..plain.len().min(600)],
                &planned[..planned.len().min(600)]
            ));
        } else if plain != "error" {
            answered += 1;
        }
    }
    eprintln!("{store}: {} queries, {answered} answered alike, {} not", queries.len(), failures.len());
    assert!(failures.is_empty(), "{}", failures.join("\n\n"));
}

const P: &str = "PREFIX p: <http://example.org/prop/> PREFIX xsd: <http://www.w3.org/2001/XMLSchema#> PREFIX ex: <http://ex/> ";

#[test]
fn range_filters_keep_every_row_the_filter_keeps() {
    // Constants of every numeric datatype, on the edges promotion rounds across.
    let constants = [
        "0",
        "-1",
        "1",
        "42",
        "-50000",
        "49999",
        "2147483647",
        "2147483648",
        "999999999999",
        "0.5",
        "-0.25",
        "999.99",
        "1.0E-10",
        "1e3",
        "-1e3",
        "0.1e0",
        "0.30000000000000004e0",
        "1.7976931348623157E308",
        "\"3.5\"^^xsd:float",
        "\"0.1\"^^xsd:float",
        "\"-7\"^^xsd:int",
        "\"1000000\"^^xsd:long",
        "\"12.25\"^^xsd:decimal",
        "\"16777217\"^^xsd:integer",
        "\"9007199254740993\"^^xsd:integer",
    ];
    let mut queries = Vec::new();
    for c in constants {
        for op in [">", ">=", "<", "<="] {
            queries.push(format!("{P}SELECT ?s ?v WHERE {{ ?s p:value0 ?v FILTER(?v {op} {c}) }}"));
            queries.push(format!("{P}SELECT ?g ?s ?v WHERE {{ GRAPH ?g {{ ?s p:score1 ?v }} FILTER(?v {op} {c}) }}"));
        }
        queries.push(format!("{P}SELECT ?s ?v WHERE {{ ?s p:weight2 ?v FILTER({c} < ?v && ?v <= {c} + 1000) }}"));
        queries.push(format!("{P}SELECT ?s ?v ?w WHERE {{ ?s p:value1 ?v OPTIONAL {{ ?s p:name0 ?w }} FILTER(?v >= {c}) }}"));
        queries.push(format!("{P}SELECT (COUNT(*) AS ?n) WHERE {{ GRAPH ?g {{ ?s p:value2 ?v }} FILTER(?v < {c}) }}"));
    }
    queries.push(format!("{P}SELECT ?s ?v WHERE {{ ?s p:value0 ?v FILTER(?v > -0.5 && ?v < 0.5) }}"));
    queries.push(format!("{P}SELECT ?s ?v WHERE {{ {{ ?s p:value0 ?v }} UNION {{ ?s p:value1 ?v }} FILTER(?v > 100) }}"));
    queries.push(format!("{P}SELECT ?s ?v WHERE {{ ?s p:value0 ?v MINUS {{ ?s p:value1 ?w FILTER(?w > 0) }} FILTER(?v > 0) }}"));
    same("gen/gen.h5", &queries);
}

#[test]
fn aggregates_and_distinct_off_the_index() {
    let shapes = [
        "SELECT (COUNT(*) AS ?n) WHERE { ?s ?p ?o }",
        "SELECT (COUNT(*) AS ?n) WHERE { GRAPH ?g { ?s ?p ?o } }",
        "SELECT (COUNT(*) AS ?n) WHERE { GRAPH <urn:x-arq:UnionGraph> { ?s ?p ?o } }",
        "SELECT (COUNT(*) AS ?n) WHERE { GRAPH <urn:x-arq:DefaultGraph> { ?s ?p ?o } }",
        "SELECT (COUNT(?s) AS ?n) WHERE { ?s p:value0 ?o }",
        "SELECT (COUNT(*) AS ?n) WHERE { ?s p:nothing ?o }",
        "SELECT (COUNT(*) AS ?n) WHERE { ?s <http://example.org/prop/link0> <http://example.org/item/00042> }",
        "SELECT (COUNT(*) AS ?n) WHERE { GRAPH ?g { <http://example.org/item/00042> ?p ?o } }",
        "SELECT ?p (COUNT(*) AS ?n) WHERE { ?s ?p ?o } GROUP BY ?p",
        "SELECT ?p (COUNT(*) AS ?n) WHERE { GRAPH ?g { ?s ?p ?o } } GROUP BY ?p HAVING (?n > 3000) ORDER BY DESC(?n) ?p",
        "SELECT ?g (COUNT(*) AS ?n) WHERE { GRAPH ?g { ?s ?p ?o } } GROUP BY ?g ORDER BY ?g",
        "SELECT ?g (COUNT(*) AS ?n) WHERE { GRAPH ?g { ?s p:value0 ?o } } GROUP BY ?g",
        "SELECT ?s (COUNT(*) AS ?n) WHERE { ?s ?p ?o } GROUP BY ?s ORDER BY DESC(?n) ?s LIMIT 20",
        "SELECT ?o (COUNT(*) AS ?n) WHERE { ?s p:tag1 ?o } GROUP BY ?o",
        "SELECT ?o (COUNT(*) AS ?n) WHERE { GRAPH ?g { ?s p:link2 ?o } } GROUP BY ?o ORDER BY DESC(?n) ?o LIMIT 5",
        "SELECT DISTINCT ?p WHERE { ?s ?p ?o }",
        "SELECT DISTINCT ?p WHERE { GRAPH ?g { ?s ?p ?o } }",
        "SELECT DISTINCT ?s WHERE { ?s ?p ?o }",
        "SELECT DISTINCT ?g WHERE { GRAPH ?g { ?s ?p ?o } }",
        "SELECT DISTINCT ?o WHERE { ?s p:tag0 ?o }",
        "SELECT DISTINCT ?p WHERE { <http://example.org/item/00042> ?p ?o }",
        "SELECT REDUCED ?p WHERE { GRAPH <urn:x-arq:UnionGraph> { ?s ?p ?o } }",
        "SELECT (COUNT(DISTINCT ?s) AS ?n) WHERE { ?s ?p ?o }",
        "SELECT (COUNT(DISTINCT ?p) AS ?n) WHERE { GRAPH ?g { ?s ?p ?o } }",
        "SELECT (COUNT(DISTINCT ?g) AS ?n) WHERE { GRAPH ?g { ?s ?p ?o } }",
        "SELECT (COUNT(DISTINCT ?o) AS ?n) WHERE { ?s p:link1 ?o }",
        "SELECT ?n WHERE { { SELECT (COUNT(*) AS ?n) WHERE { ?s ?p ?o } } FILTER(?n > 0) }",
        // Counted and listed by any other place of one pattern, row by row.
        "SELECT ?o (COUNT(*) AS ?n) WHERE { ?s ?p ?o } GROUP BY ?o",
        "SELECT ?o (COUNT(?s) AS ?n) WHERE { ?s ?p ?o } GROUP BY ?o ORDER BY DESC(?n) ?o LIMIT 10",
        "SELECT ?s (COUNT(?o) AS ?n) WHERE { ?s p:link0 ?o } GROUP BY ?s",
        "SELECT ?s (COUNT(*) AS ?n) WHERE { ?s ?p <http://example.org/item/00042> } GROUP BY ?s",
        "SELECT ?p (COUNT(*) AS ?n) WHERE { ?s ?p <http://example.org/item/00042> } GROUP BY ?p",
        "SELECT ?p (COUNT(*) AS ?n) WHERE { <http://example.org/item/00042> ?p ?o } GROUP BY ?p",
        "SELECT ?o (COUNT(*) AS ?n) WHERE { <http://example.org/item/00042> ?p ?o } GROUP BY ?o",
        "SELECT ?o (COUNT(*) AS ?n) WHERE { _:b ?p ?o } GROUP BY ?o",
        "SELECT ?o (COUNT(*) AS ?n) WHERE { GRAPH ?g { ?s ?p ?o } } GROUP BY ?o",
        "SELECT ?s (COUNT(*) AS ?n) WHERE { GRAPH ?g { ?s p:value0 ?o } } GROUP BY ?s HAVING (?n > 1)",
        "SELECT ?o (COUNT(*) AS ?n) WHERE { GRAPH <http://example.org/graph/3> { ?s ?p ?o } } GROUP BY ?o",
        "SELECT ?o (COUNT(*) AS ?n) WHERE { ?s ex:says ?o } GROUP BY ?o",
        "SELECT ?o (COUNT(*) AS ?n) WHERE { ?s ?p ?o } GROUP BY ?o HAVING (?n > 2) ORDER BY ?n ?o",
        "SELECT DISTINCT ?o WHERE { ?s ?p ?o }",
        "SELECT DISTINCT ?o WHERE { GRAPH ?g { ?s ?p ?o } }",
        "SELECT DISTINCT ?s WHERE { ?s p:tag0 ?o }",
        "SELECT DISTINCT ?o WHERE { <http://example.org/item/00042> ?p ?o }",
        "SELECT (COUNT(DISTINCT ?o) AS ?n) WHERE { ?s ?p ?o }",
        "SELECT (COUNT(DISTINCT ?s) AS ?n) WHERE { GRAPH ?g { ?s p:value1 ?o } }",
        "SELECT (COUNT(DISTINCT ?o) AS ?n) WHERE { ?s ex:says ?o }",
        "SELECT ?p ?n (COUNT(*) AS ?pairs) WHERE { ?x p:link0 ?y { SELECT ?p (COUNT(*) AS ?n) WHERE { ?s ?p ?o } GROUP BY ?p } } GROUP BY ?p ?n",
        // Not fast paths: repeated variables, two aggregates, a merged default graph.
        "SELECT (COUNT(*) AS ?n) WHERE { ?s ?p ?s }",
        "SELECT (COUNT(*) AS ?n) (COUNT(DISTINCT ?p) AS ?m) WHERE { ?s ?p ?o }",
        "SELECT (COUNT(*) AS ?n) FROM <http://example.org/graph/3> FROM <http://example.org/graph/4> WHERE { ?s ?p ?o }",
        "SELECT DISTINCT ?p FROM <http://example.org/graph/3> FROM <http://example.org/graph/4> WHERE { ?s ?p ?o }",
        "SELECT ?p (COUNT(*) AS ?n) FROM NAMED <http://example.org/graph/5> WHERE { GRAPH ?g { ?s ?p ?o } } GROUP BY ?p",
        "SELECT ?o (COUNT(*) AS ?n) WHERE { GRAPH <urn:x-arq:UnionGraph> { ?s ?p ?o } } GROUP BY ?o",
        "SELECT ?o (COUNT(*) AS ?n) FROM <http://example.org/graph/3> FROM <http://example.org/graph/4> WHERE { ?s ?p ?o } GROUP BY ?o",
        "SELECT ?o (COUNT(DISTINCT ?s) AS ?n) WHERE { ?s ?p ?o } GROUP BY ?o",
    ];
    let queries: Vec<String> = shapes.iter().map(|q| format!("{P}{q}")).collect();
    same("gen/gen.h5", &queries);
    same("sparql/sq.h5", &queries);
}

#[test]
fn joins_in_the_order_the_counts_favour() {
    let shapes = [
        "SELECT * WHERE { ?s p:link0 ?o . ?o p:name1 ?n }",
        "SELECT * WHERE { ?o p:name1 ?n . ?s p:link0 ?o }",
        "SELECT * WHERE { ?s p:link0 ?o . ?o p:link1 ?x . ?x p:tag2 ?t }",
        "SELECT * WHERE { GRAPH ?g { ?s p:link0 ?o . ?o ?p ?v } }",
        "SELECT ?s WHERE { ?s p:value0 ?v ; p:tag1 ?t ; p:name0 ?n }",
        "SELECT * WHERE { ?s p:link2 _:b . _:b p:name0 ?n }",
        "SELECT * WHERE { ?s p:value1 ?v . ?x p:value1 ?v }",
        "SELECT * WHERE { ?s ?p ?o . ?o p:tag0 ?t }",
        "SELECT (COUNT(*) AS ?n) WHERE { ?s p:tag0 ?t . ?x p:tag2 ?t2 }",
        "SELECT * WHERE { ?s p:tag0 ?t . ?x p:tag2 ?t2 } ORDER BY ?s ?t ?x ?t2 LIMIT 200",
        "SELECT * WHERE { ?s p:link0 ?o OPTIONAL { ?o p:name1 ?n . ?o p:tag0 ?t } }",
        "SELECT * WHERE { ?s p:link0 ?o FILTER EXISTS { ?o p:name1 ?n . ?o p:value2 ?v } }",
        "SELECT * WHERE { ?s p:link1 ?o . ?o p:link1 ?s }",
        "SELECT * WHERE { ex:alice ex:knows ?f . ?f ex:name ?n . ?f a ?type }",
        "SELECT * WHERE { ?p a ex:Person ; ex:age ?a ; ex:name ?n }",
        "SELECT * WHERE { ?r ex:says <<( ?s ?p ?o )>> . ?s ex:name ?n }",
        "SELECT * WHERE { ?s ex:age ?a . ?r ex:says <<( ?x ex:age ?a )>> }",
        "CONSTRUCT { ?s ex:n ?n } WHERE { ?s ex:knows ?f . ?f ex:name ?n }",
        "ASK { ?s ex:knows ?f . ?f ex:knows ?s }",
    ];
    let queries: Vec<String> = shapes.iter().map(|q| format!("{P}{q}")).collect();
    same("gen/gen.h5", &queries);
    same("sparql/sq.h5", &queries);
    same(
        "rich/rich.h5",
        &[format!("{P}SELECT * WHERE {{ ?s ?p ?o . ?o ?q ?r }}"), format!("{P}SELECT (COUNT(*) AS ?n) WHERE {{ ?s ?p ?o }}")],
    );
}
