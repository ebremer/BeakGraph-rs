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
    let options = {
        let mut o = QueryOptions::default();
        o.plain = plain;
        o
    };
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

/// Joins as the reference evaluates them: what Jena runs once a row of the
/// left side (`JoinClassifier`, `LeftJoinClassifier`) - and what follows a
/// `MINUS` (the reference's `MinusJoin`) - is a `LATERAL` here, the left
/// side's values set in the right; the rest are hash joins, on the variables
/// both sides bind, a group's keys among them. The answers are spareval's.
#[test]
fn joins_run_as_the_reference_runs_them() {
    let looped = [
        // A pattern, then a property path, then a pattern.
        "SELECT * WHERE { ?s p:link0 ?o . ?o p:link1+ ?x . ?x p:name0 ?n }",
        // VALUES before, and after (put first).
        "SELECT * WHERE { VALUES ?s { <http://example.org/node/1> <http://example.org/node/2> } ?s p:link0 ?o . ?o p:name1 ?n }",
        "SELECT * WHERE { ?s p:link0 ?o . ?o p:name1 ?n VALUES ?o { <http://example.org/node/3> } }",
        // OPTIONAL, with a condition on its own variables, and one in a group of its own.
        "SELECT * WHERE { ?s p:link0 ?o OPTIONAL { ?o p:name1 ?n } }",
        "SELECT * WHERE { ?s p:link0 ?o OPTIONAL { ?o p:value0 ?v FILTER(?v > 100) } }",
        "SELECT * WHERE { ?s p:link0 ?o OPTIONAL { { ?o p:name1 ?n } UNION { ?o p:name0 ?n } } }",
        // A UNION, a subquery without modifiers and a GRAPH after a pattern.
        "SELECT * WHERE { ?s p:link0 ?o { ?o p:name1 ?n } UNION { ?o p:tag0 ?n } }",
        "SELECT * WHERE { ?s p:link0 ?o { SELECT ?o ?n WHERE { ?o p:name1 ?n } } }",
        "SELECT * WHERE { ?s p:link0 ?o GRAPH ?g { ?o p:name1 ?n } }",
        // A group, then the pattern its keys lead to (OKN's scales/case-duration).
        "SELECT * WHERE { { SELECT ?o (COUNT(*) AS ?n) WHERE { ?s p:link0 ?o } GROUP BY ?o } ?o p:name1 ?x }",
        // After a MINUS, once a row of what is before it.
        "SELECT * WHERE { ?s p:link0 ?o MINUS { ?s p:tag0 ?t } ?o p:name1 ?n }",
        "SELECT * WHERE { ?s p:link0 ?o . ?s p:value0 ?v FILTER(?v > 10) MINUS { ?s p:tag0 ?t } ?o p:name1 ?n }",
    ];
    let hashed = [
        // A BIND on the right, a group on the right (OKN's scales/booking-to-hearing), a filter on the left's variable.
        "SELECT * WHERE { ?s p:link0 ?o { BIND(1 AS ?one) } }",
        "SELECT * WHERE { ?s p:link0 ?o { SELECT ?o (COUNT(*) AS ?n) WHERE { ?x p:link0 ?o . ?o p:name1 ?y } GROUP BY ?o } }",
        "SELECT * WHERE { ?s p:link0 ?o { ?o p:name1 ?n FILTER(?s != ?o) } }",
        // After a MINUS whose right side shares a variable with what follows it, not bound before it.
        "SELECT * WHERE { ?s p:link0 ?o MINUS { ?s p:tag0 ?t } ?t p:name1 ?n }",
        // Two groups, a filter after them on the second's count: Jena places it into the second once the
        // join is hashed, and it stays hashed (OKN's sockg/greatest_soc_increase).
        "SELECT * WHERE { { SELECT ?o (COUNT(*) AS ?n) WHERE { ?s p:link0 ?o } GROUP BY ?o } \
         { SELECT ?x (COUNT(*) AS ?m) WHERE { ?x p:name1 ?y } GROUP BY ?x } FILTER(?m > 0) }",
    ];
    // Filters placed as Jena places them: through a BIND, along a sequence, into a join's sides, an
    // OPTIONAL's left, a UNION's branches, a subquery, over a VALUES; and disjunctions of equalities.
    let placed = [
        "SELECT * WHERE { ?s p:link0 ?o . BIND(STR(?o) AS ?t) ?o p:value0 ?v FILTER(?v > 100) FILTER(?t != \"x\") }",
        "SELECT * WHERE { ?s p:link0 ?o . ?o p:link1 ?x FILTER(?x != ?s) ?x p:value0 ?v FILTER(?v < 1000) }",
        "SELECT * WHERE { ?s p:link0 ?o OPTIONAL { ?o p:name1 ?n } ?o p:value0 ?v FILTER(?v > 100 && !BOUND(?n)) }",
        "SELECT * WHERE { { ?s p:link0 ?o } UNION { ?s p:link1 ?o } ?o p:value0 ?v FILTER(?v > 100) }",
        "SELECT * WHERE { ?s p:link0 ?o { SELECT ?o ?v WHERE { ?o p:value0 ?v } } FILTER(?v > 100) }",
        "SELECT * WHERE { ?s p:link0 ?o { BIND(1 AS ?one) } FILTER(?one = 1 && ?o != ?s) }",
        "SELECT * WHERE { VALUES ?s { <http://example.org/node/1> <http://example.org/node/7> } ?s p:link0 ?o FILTER(?s != ?o) }",
        "SELECT * WHERE { ?s ?p ?o FILTER(?p = p:link0 || ?p = p:link1) }",
        "SELECT * WHERE { ?s ?p ?o FILTER(?p IN (p:value0, p:link1) && ?o != ?s) }",
        "SELECT * WHERE { ?s ?p ?o FILTER(?p = p:link0 || ?o = <http://example.org/node/3>) }",
        "SELECT * WHERE { ?s p:link0 ?o OPTIONAL { ?o ?p ?v FILTER(?p = p:value0 || ?p = p:name1) } }",
    ];
    let queries: Vec<String> = looped.iter().chain(&hashed).chain(&placed).map(|q| format!("{P}{q}")).collect();
    same("gen/gen.h5", &queries);
    same("sparql/sq.h5", &queries);
    let bg = BeakGraph::open(testdata("gen/gen.h5")).unwrap();
    let plan = |q: &str| bg.explain(&bg.parse_query(&format!("{P}{q}")).unwrap(), &QueryOptions::default()).unwrap();
    for q in looped {
        let plan = plan(q);
        assert!(!plan.contains("HashBuild") || q.contains("MINUS"), "a hash join: {q}\n{plan}");
        assert!(plan.contains("Lateral") || plan.contains("ForLoop"), "not run once a row: {q}\n{plan}");
    }
    // The pattern after a MINUS is looked up once a row, the MINUS a `NOT EXISTS` checked once a row
    // before it ([`a_minus_that_is_a_not_exists_is_looked_up`]).
    let minus = plan(looped[10]);
    assert!(minus.contains("Filter(NOT EXISTS") && !minus.contains("HashBuild"), "{minus}");
    // A group counted on ids is joined on its keys, not as a cross product.
    let grouped = plan(hashed[1]);
    assert!(grouped.contains("urn:x-beakgraph:fast#") && !grouped.contains("keys = )"), "{grouped}");
    // A filter placed into a side of a hashed join leaves it hashed: each group counted once.
    let both = plan(hashed[4]);
    assert!(both.contains("\"Join(HashBuild") && !both.contains("Lateral"), "{both}");
}

/// Grouped counts over joins, `OPTIONAL`s and numeric filters, counted on ids
/// in workers (`sparql/group.rs`): the answers spareval's plan gives, and the
/// plan the store's - its reserved pattern - where the shape is one it counts.
#[test]
fn grouped_counts_over_joins_on_ids() {
    let constants = [
        "0",
        "-1",
        "100",
        "12911",
        "74457.16",
        "195.45728e0",
        "\"3.5\"^^xsd:float",
        "\"1785\"^^xsd:int",
        "\"-723356020332\"^^xsd:long",
        "1e3",
        "0.5",
    ];
    let mut counted = vec![
        "SELECT ?o (COUNT(*) AS ?n) WHERE { ?s p:value1 ?o . ?o p:value0 ?v } GROUP BY ?o".to_owned(),
        "SELECT (COUNT(*) AS ?n) (COUNT(?v) AS ?c) (COUNT(DISTINCT ?v) AS ?d) WHERE { ?s p:value1 ?o . ?o ?p ?v }".to_owned(),
        "SELECT ?p (COUNT(*) AS ?n) WHERE { ?s p:value1 ?o . ?o ?p ?v } GROUP BY ?p".to_owned(),
        "SELECT ?p (COUNT(DISTINCT ?o) AS ?n) WHERE { ?s p:value1 ?o . ?o ?p ?v } GROUP BY ?p HAVING (?n > 3) ORDER BY DESC(?n) ?p".to_owned(),
        "SELECT ?s (COUNT(?w) AS ?n) WHERE { ?s p:value0 ?v OPTIONAL { ?s p:weight0 ?w } } GROUP BY ?s HAVING (?n > 0)".to_owned(),
        "SELECT ?w (COUNT(*) AS ?n) WHERE { ?s p:value0 ?v OPTIONAL { ?s p:weight0 ?w } } GROUP BY ?w".to_owned(),
        "SELECT (COUNT(*) AS ?n) WHERE { ?s p:value0 ?v OPTIONAL { ?s p:weight0 ?w } OPTIONAL { ?s p:name0 ?x } }".to_owned(),
        "SELECT ?x (COUNT(*) AS ?n) WHERE { ?s p:value0 ?v OPTIONAL { ?s p:name0 ?x . ?s p:name1 ?y } } GROUP BY ?x ORDER BY DESC(?n) ?x LIMIT 5".to_owned(),
        "SELECT ?s (COUNT(*) AS ?n) WHERE { ?s p:value1 ?o . ?o p:value1 ?s } GROUP BY ?s".to_owned(),
        "SELECT ?o (COUNT(*) AS ?n) WHERE { _:b p:value1 ?o . ?o p:value0 ?v } GROUP BY ?o".to_owned(),
        "SELECT (COUNT(?nothing) AS ?n) (COUNT(*) AS ?m) WHERE { ?s p:value1 ?o . ?o p:name0 ?v }".to_owned(),
        "SELECT (COUNT(*) AS ?n) WHERE { ?s p:nothing ?o . ?o ?p ?v }".to_owned(),
        "SELECT ?o (COUNT(*) AS ?n) WHERE { ?s p:nothing ?o . ?o ?p ?v } GROUP BY ?o".to_owned(),
        "SELECT ?o WHERE { ?s p:value1 ?o . ?o p:value0 ?v } GROUP BY ?o".to_owned(),
        "SELECT ?v ?w (COUNT(*) AS ?n) WHERE { ?s p:value0 ?v . ?s p:link0 ?w } GROUP BY ?v ?w".to_owned(),
        "SELECT (COUNT(*) AS ?n) WHERE { ?s p:value1 ?o . ?o p:value0 ?v FILTER(?v > 100) FILTER(?v < 1000) }".to_owned(),
    ];
    for c in constants {
        for op in [">", ">=", "<", "<="] {
            counted.push(format!("SELECT (COUNT(*) AS ?n) WHERE {{ ?s p:value0 ?v . ?s ?p ?o FILTER(?v {op} {c}) }}"));
            counted
                .push(format!("SELECT ?p (COUNT(DISTINCT ?s) AS ?n) WHERE {{ ?s ?p ?o . ?s p:note0 ?x FILTER({c} {op} ?x) }} GROUP BY ?p"));
            counted.push(format!(
                "SELECT ?o (COUNT(?w) AS ?n) WHERE {{ ?s p:score0 ?x . ?s p:value1 ?o OPTIONAL {{ ?o p:weight0 ?w }} FILTER(?x {op} {c}) }} GROUP BY ?o"
            ));
        }
    }
    // Shapes left to the evaluator: around them, or inside them, all as before.
    let others = [
        "SELECT * WHERE { { SELECT ?o (COUNT(*) AS ?n) WHERE { ?s p:value1 ?o . ?o p:value0 ?v } GROUP BY ?o } ?o p:value0 ?v2 }",
        "CONSTRUCT { ?o p:count ?n } WHERE { { SELECT ?o (COUNT(*) AS ?n) WHERE { ?s p:value1 ?o . ?o p:value0 ?v } GROUP BY ?o } }",
        "SELECT ?o (SUM(?v) AS ?n) WHERE { ?s p:value1 ?o . ?o p:note0 ?v } GROUP BY ?o",
        "SELECT ?g (COUNT(*) AS ?n) WHERE { GRAPH ?g { ?s p:value1 ?o . ?o ?p ?v } } GROUP BY ?g",
        "SELECT (COUNT(*) AS ?n) WHERE { ?s p:value0 ?v OPTIONAL { ?s p:weight0 ?w } ?s p:name0 ?x }",
        "SELECT (COUNT(*) AS ?n) WHERE { ?s p:value0 ?v OPTIONAL { ?s p:weight0 ?w } FILTER(?w > 3) }",
        "SELECT (COUNT(*) AS ?n) WHERE { ?s p:value0 ?v FILTER(STR(?v) > \"5\") }",
        "SELECT (COUNT(DISTINCT *) AS ?n) WHERE { ?s p:value1 ?o . ?o p:value0 ?v }",
        "SELECT (COUNT(*) AS ?n) FROM <http://example.org/graph/4> FROM <http://example.org/graph/5> WHERE { ?s ?p ?o . ?o ?q ?v }",
    ];
    let queries: Vec<String> =
        counted.iter().chain(others.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>().iter()).map(|q| format!("{P}{q}")).collect();
    same("gen/gen.h5", &queries);
    // The counted shapes take the store's path.
    let bg = BeakGraph::open(testdata("gen/gen.h5")).unwrap();
    for q in &counted {
        let plan = bg.explain(&bg.parse_query(&format!("{P}{q}")).unwrap(), &QueryOptions::default()).unwrap();
        assert!(plan.contains("urn:x-beakgraph:fast#"), "not counted on ids: {q}\n{plan}");
    }
    // And over a store of mixed numeric types, triple terms and named graphs.
    same(
        "sparql/sq.h5",
        &[
            format!("{P}SELECT ?p (COUNT(*) AS ?n) WHERE {{ ?s ex:knows ?o . ?o ?p ?v }} GROUP BY ?p"),
            format!("{P}SELECT ?o (COUNT(?a) AS ?n) WHERE {{ ?s ex:knows ?o OPTIONAL {{ ?o ex:age ?a }} }} GROUP BY ?o"),
            format!("{P}SELECT (COUNT(*) AS ?n) WHERE {{ ?s ex:knows ?o . ?o ex:age ?a FILTER(?a > 30) }}"),
            format!("{P}SELECT (COUNT(*) AS ?n) WHERE {{ ?s ex:knows ?o . ?o ex:age ?a FILTER(?a >= \"7\"^^xsd:int) }}"),
        ],
    );
}

/// A group within the block a count is over is a group of its own: its filter
/// and its `OPTIONAL` do not see a variable only what is around it binds, on
/// either side of the join. The counts were of rows that are not there; these
/// are the reference's, and the rows of `SELECT *`. A group that names only its
/// own variables is still counted on ids.
#[test]
fn a_group_within_a_counted_block_does_not_see_what_is_around_it() {
    let dir = std::env::temp_dir().join("beakgraph-tests").join(format!("counted-scopes-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let (source, store) = (dir.join("scopes.ttl"), dir.join("scopes.h5"));
    std::fs::write(
        &source,
        "@prefix : <http://e/> .\n:x :p 5 . :y :q :x ; :r 7 .\n:x2 :p 6 . :y2 :q :x2 ; :r 6 .\n:x3 :p 8 . :y3 :q :x3 .\n",
    )
    .unwrap();
    beakgraph::convert::convert(&[source.as_path()], None, &store, None).unwrap();
    let bg = BeakGraph::open(&store).unwrap();
    let cases = [
        // The OPTIONAL's ?c is joined with the outer one: 5 is not 7, 6 is 6, and :y3 has none.
        ("{ ?x :p ?c { ?y :q ?x OPTIONAL { ?y :r ?c } } }", 2, false),
        ("{ { ?y :q ?x OPTIONAL { ?y :r ?c } } ?x :p ?c }", 2, false),
        // The filter's ?c is unbound: no row.
        ("{ ?x :p ?c { ?y :q ?x FILTER(?c < 9) } }", 0, false),
        ("{ { ?y :q ?x FILTER(?c < 9) } ?x :p ?c }", 0, false),
        ("{ ?x :p ?c { { ?y :q ?x FILTER(?c < 9) } ?y :r ?d } }", 0, false),
        // Bound within it too, or read outside it: as in one block.
        ("{ ?x :p ?c { ?x :p ?c FILTER(?c < 6) } }", 1, true),
        ("{ ?x :p ?c { ?y :q ?x } FILTER(?c < 9) }", 3, true),
        ("{ ?x :p ?c { ?y :q ?x OPTIONAL { ?y :r ?d } } }", 3, true),
    ];
    let mut failures = Vec::new();
    for (pattern, count, on_ids) in cases {
        let q = format!("PREFIX : <http://e/> SELECT (COUNT(*) AS ?n) {pattern}");
        let expected = format!("n\n\"{count}\"^^<http://www.w3.org/2001/XMLSchema#integer>");
        for plain in [true, false] {
            let got = answer(&bg, &q, plain);
            if got != expected {
                failures.push(format!("plain {plain}: {q}\n{got}"));
            }
        }
        let rows = answer(&bg, &format!("PREFIX : <http://e/> SELECT * {pattern}"), false);
        if rows.lines().skip(1).filter(|l| !l.is_empty()).count() != count {
            failures.push(format!("{pattern}\n{rows}"));
        }
        let plan = bg.explain(&bg.parse_query(&q).unwrap(), &QueryOptions::default()).unwrap();
        if plan.contains("urn:x-beakgraph:fast#") != on_ids {
            failures.push(format!("on ids is not {on_ids}: {q}\n{plan}"));
        }
    }
    let _ = std::fs::remove_dir_all(&dir);
    assert!(failures.is_empty(), "{}", failures.join("\n\n"));
}

/// `SUM`, `AVG`, `MIN` and `MAX` over joins, on ids in workers: the answers
/// spareval's plan gives - exact totals, Jena's averages, the stored term
/// `SUM` of one value and `MIN` and `MAX` give, an unbound value failing the
/// aggregate - and the store's plan where the values let it put them together
/// as the rows would.
#[test]
fn sums_averages_and_extremes_over_joins_on_ids() {
    let mut taken = Vec::new();
    for (agg, var) in [("SUM", "?v"), ("AVG", "?v"), ("MIN", "?v"), ("MAX", "?v")] {
        for p in ["note0", "note2", "score0", "weight0", "value0", "tag0", "link0", "weight2", "value2"] {
            taken.push(format!("SELECT ?o ({agg}({var}) AS ?n) WHERE {{ ?s p:value1 ?o . ?o p:{p} ?v }} GROUP BY ?o"));
            taken.push(format!("SELECT ({agg}({var}) AS ?n) (COUNT(*) AS ?c) WHERE {{ ?s p:value2 ?o . ?o p:{p} ?v }}"));
        }
        taken.push(format!("SELECT ?s ({agg}(?w) AS ?n) WHERE {{ ?s p:score0 ?v OPTIONAL {{ ?s p:weight0 ?w }} }} GROUP BY ?s"));
        taken.push(format!("SELECT ?p ({agg}(?v) AS ?n) WHERE {{ ?s p:value1 ?o . ?o ?p ?v }} GROUP BY ?p"));
        taken.push(format!(
            "SELECT ?o ({agg}(?v) AS ?n) (COUNT(?v) AS ?c) WHERE {{ ?s p:value1 ?o . ?o p:note0 ?v FILTER(?v > 1000) }} GROUP BY ?o HAVING (COUNT(*) > 0)"
        ));
        taken.push(format!("SELECT ({agg}(?v) AS ?n) WHERE {{ ?s p:nothing ?o . ?o p:note0 ?v }}"));
    }
    taken.push("SELECT ?o (SUM(?v) AS ?s) (AVG(?v) AS ?a) (MIN(?v) AS ?lo) (MAX(?v) AS ?hi) (COUNT(DISTINCT ?v) AS ?d) WHERE { ?s p:value1 ?o . ?o ?p ?v } GROUP BY ?o".to_owned());
    taken.push("SELECT (MIN(?o) AS ?lo) (MAX(?o) AS ?hi) WHERE { ?s p:value1 ?o . ?o p:value1 ?x }".to_owned());
    let queries: Vec<String> = taken.iter().map(|q| format!("{P}{q}")).collect();
    same("gen/gen.h5", &queries);
    // Which the store's plan answers: an exact total or average, or an extreme the order chooses alone.
    let bg = BeakGraph::open(testdata("gen/gen.h5")).unwrap();
    let on_ids = taken
        .iter()
        .filter(|q| {
            bg.explain(&bg.parse_query(&format!("{P}{q}")).unwrap(), &QueryOptions::default()).unwrap().contains("urn:x-beakgraph:fast#")
        })
        .count();
    eprintln!("{on_ids} of {} on ids", taken.len());
    assert!(on_ids * 2 > taken.len(), "only {on_ids} of {} on ids", taken.len());
}

/// Sums and averages of doubles over many rows, read in several chunks: the
/// store's plan adds them in the order the evaluator adds them under it - the
/// planner's chain of lookups, the rows in their order - so the totals are
/// the same to the last digit. (The evaluator's own plan, `plain`, may read
/// the rows in another order, and a floating-point total depends on it.) The
/// baseline is the query with a `BIND` inside, which the planner chains alike
/// and the store's plan of aggregates leaves to the evaluator.
#[test]
fn double_sums_over_many_rows_add_in_the_rows_order() {
    use beakgraph::ingest::Normalizer;
    use beakgraph::writer::StoreBuilder;
    let dir = std::env::temp_dir().join(format!("beakgraph-sums-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let mut nt = String::new();
    let mut x: u64 = 0x2545_f491_4f6c_dd1d;
    for i in 0..20_000u32 {
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        let v = (x % 1_000_000_007) as f64 / 7919.0 - 50.0;
        nt.push_str(&format!("<http://ex/i{i}> <http://ex/group> <http://ex/g{}> .\n", i % 3));
        let value = match i % 97 {
            // A group of exact values among the doubles.
            0 => format!("\"{}\"^^<http://www.w3.org/2001/XMLSchema#integer>", x % 1000),
            1 => format!("\"{}.25\"^^<http://www.w3.org/2001/XMLSchema#decimal>", x % 1000),
            _ => format!("\"{v:e}\"^^<http://www.w3.org/2001/XMLSchema#double>"),
        };
        let p = if i % 2 == 0 { "measure" } else { "other" };
        nt.push_str(&format!("<http://ex/i{i}> <http://ex/{p}> {value} .\n"));
        nt.push_str(&format!("<http://ex/i{i}> <http://ex/plain> \"{v:e}\"^^<http://www.w3.org/2001/XMLSchema#double> .\n"));
    }
    let source = dir.join("sums.nt");
    std::fs::write(&source, nt).unwrap();
    let store = dir.join("sums.h5");
    let mut normalizer = Normalizer::new();
    let mut builder = StoreBuilder::new();
    beakgraph::rdf::read_file(&source, |st| {
        builder.add(&normalizer.quad(st.graph, st.subject, st.predicate, st.object)?);
        Ok(())
    })
    .unwrap();
    builder.write(&store).unwrap();
    let bg = BeakGraph::open(&store).unwrap();
    let queries = [
        "SELECT ?g (SUM(?m) AS ?s) (AVG(?m) AS ?a) WHERE { ?i <http://ex/group> ?g ; <http://ex/plain> ?m } GROUP BY ?g",
        "SELECT ?g (SUM(?m) AS ?s) (AVG(?m) AS ?a) WHERE { ?i <http://ex/plain> ?m ; <http://ex/group> ?g } GROUP BY ?g",
        "SELECT (SUM(?m) AS ?s) (AVG(?m) AS ?a) WHERE { ?i <http://ex/group> ?g ; <http://ex/plain> ?m FILTER(?m > 0) }",
        "SELECT ?g (SUM(?m) AS ?s) (AVG(?m) AS ?a) (MIN(?m) AS ?lo) (MAX(?m) AS ?hi) WHERE { ?i <http://ex/group> ?g ; <http://ex/measure> ?m } GROUP BY ?g",
    ];
    let mut on_ids = 0;
    for q in queries {
        let evaluated = q.replacen(" }", " BIND(1 AS ?unused) }", 1);
        let (baseline, planned) = (answer(&bg, &evaluated, false), answer(&bg, q, false));
        assert_eq!(baseline, planned, "{q}");
        assert!(!bg.explain(&bg.parse_query(&evaluated).unwrap(), &QueryOptions::default()).unwrap().contains("urn:x-beakgraph:fast#"));
        on_ids += usize::from(bg.explain(&bg.parse_query(q).unwrap(), &QueryOptions::default()).unwrap().contains("urn:x-beakgraph:fast#"));
    }
    eprintln!("{on_ids} of {} on ids", queries.len());
    assert!(on_ids >= 3, "{on_ids} on ids");
    drop(bg);
    let _ = std::fs::remove_dir_all(&dir);
}

/// `GROUP_CONCAT` of `STR` of a variable on ids, `DISTINCT` or not, and
/// filters that a value's string begin with a constant's (OKN's
/// `sockg/location`): the strings in the order of the rows, each distinct
/// string once - an IRI's, a string's, a tagged string's, a number's lexical
/// form as written - over rows read in several chunks by several threads;
/// and `SAMPLE`, the first value in that order, as stored (OKN's
/// `sockg/avg_temp_increase`). Blank nodes' strings, which are the labels they
/// go out with, and a `GROUP_CONCAT` or `SAMPLE` with an `OPTIONAL`, whose rows
/// come in another order, are left to the evaluator. The answers are those the
/// evaluator gives under the same planner (a `BIND` keeps the query from the
/// store's plan of aggregates).
#[test]
fn concatenations_on_ids_in_the_rows_order() {
    use beakgraph::ingest::Normalizer;
    use beakgraph::writer::StoreBuilder;
    let dir = std::env::temp_dir().join(format!("beakgraph-concat-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let mut nt = String::new();
    for i in 0..20_000u32 {
        let item = format!("<http://ex/i{i}>");
        nt.push_str(&format!("{item} <http://ex/group> <http://ex/g{}> .\n", i % 5));
        nt.push_str(&format!("{item} <http://ex/link> <http://ex/x{}> .\n", (i * 7) % 37));
        let name = if i % 13 == 0 { format!("\"n{}\"@en", i % 11) } else { format!("\"n{}\"", i % 11) };
        nt.push_str(&format!("{item} <http://ex/name> {name} .\n"));
        let cell = if i % 3 == 0 { format!("<http://ex/other/{}>", i % 7) } else { format!("<http://ex/s2/{}>", i % 23) };
        nt.push_str(&format!("{item} <http://ex/cell> {cell} .\n"));
        let odd = if i % 1000 == 5 { format!("_:b{i}") } else { format!("<http://ex/o{}>", i % 4) };
        nt.push_str(&format!("{item} <http://ex/odd> {odd} .\n"));
        // "05" and "5": one value, two strings.
        let zero = if i % 2 == 0 { "0" } else { "" };
        nt.push_str(&format!("{item} <http://ex/num> \"{zero}{}\"^^<http://www.w3.org/2001/XMLSchema#integer> .\n", i % 9));
    }
    let source = dir.join("concat.nt");
    std::fs::write(&source, nt).unwrap();
    let store = dir.join("concat.h5");
    let mut normalizer = Normalizer::new();
    let mut builder = StoreBuilder::new();
    beakgraph::rdf::read_file(&source, |st| {
        builder.add(&normalizer.quad(st.graph, st.subject, st.predicate, st.object)?);
        Ok(())
    })
    .unwrap();
    builder.write(&store).unwrap();
    let bg = BeakGraph::open(&store).unwrap();
    let on_ids = [
        "SELECT ?g (GROUP_CONCAT(DISTINCT ?x; separator=\", \") AS ?xs) WHERE { ?i <http://ex/group> ?g ; <http://ex/link> ?x } GROUP BY ?g",
        "SELECT ?g (GROUP_CONCAT(?n) AS ?ns) WHERE { ?i <http://ex/group> ?g ; <http://ex/name> ?n } GROUP BY ?g",
        "SELECT ?g (GROUP_CONCAT(DISTINCT ?n; separator=\"|\") AS ?ns) WHERE { ?i <http://ex/group> ?g ; <http://ex/name> ?n } GROUP BY ?g",
        "SELECT ?g (GROUP_CONCAT(DISTINCT ?c) AS ?cs) (COUNT(*) AS ?k) WHERE { ?i <http://ex/group> ?g ; <http://ex/cell> ?c FILTER strstarts(str(?c), str(<http://ex/s2>)) } GROUP BY ?g",
        "SELECT (GROUP_CONCAT(DISTINCT ?c) AS ?cs) WHERE { ?i <http://ex/group> ?g ; <http://ex/cell> ?c FILTER strstarts(str(?c), \"http://ex/oth\") }",
        "SELECT DISTINCT ?g (GROUP_CONCAT(DISTINCT ?x; separator=\", \") AS ?xs) (GROUP_CONCAT(DISTINCT ?n) AS ?ns) (GROUP_CONCAT(DISTINCT ?c) AS ?cs) WHERE { ?i <http://ex/group> ?g ; <http://ex/link> ?x ; <http://ex/name> ?n ; <http://ex/cell> ?c FILTER strstarts(str(?c), str(<http://ex/s2>)) } GROUP BY ?g ORDER BY ?g LIMIT 3",
        "SELECT ?g (GROUP_CONCAT(DISTINCT ?v) AS ?vs) WHERE { ?i <http://ex/group> ?g ; <http://ex/num> ?v } GROUP BY ?g",
        "SELECT ?g (COUNT(*) AS ?k) WHERE { ?i <http://ex/group> ?g ; <http://ex/num> ?v FILTER strstarts(str(?v), \"0\") } GROUP BY ?g",
        // SAMPLE: the first value in the rows' order, as stored ("05" or "5").
        "SELECT ?g (SAMPLE(?n) AS ?s) WHERE { ?i <http://ex/group> ?g ; <http://ex/name> ?n } GROUP BY ?g",
        "SELECT ?g (SAMPLE(?v) AS ?s) (MIN(?v) AS ?least) (COUNT(*) AS ?k) WHERE { ?i <http://ex/group> ?g ; <http://ex/num> ?v } GROUP BY ?g",
        "SELECT ?x (SAMPLE(?c) AS ?s) WHERE { ?i <http://ex/link> ?x ; <http://ex/cell> ?c FILTER strstarts(str(?c), str(<http://ex/s2>)) } GROUP BY ?x",
        "SELECT ?g (SAMPLE(?o) AS ?s) WHERE { ?i <http://ex/group> ?g ; <http://ex/odd> ?o } GROUP BY ?g",
    ];
    let evaluated = [
        "SELECT ?g (GROUP_CONCAT(DISTINCT ?o) AS ?os) WHERE { ?i <http://ex/group> ?g ; <http://ex/odd> ?o } GROUP BY ?g",
        "SELECT ?g (COUNT(*) AS ?k) WHERE { ?i <http://ex/group> ?g ; <http://ex/odd> ?o FILTER strstarts(str(?o), \"_\") } GROUP BY ?g",
        "SELECT ?g (GROUP_CONCAT(DISTINCT ?x) AS ?xs) WHERE { ?i <http://ex/group> ?g OPTIONAL { ?i <http://ex/link> ?x } } GROUP BY ?g",
        "SELECT ?g (SAMPLE(?x) AS ?s) WHERE { ?i <http://ex/group> ?g OPTIONAL { ?i <http://ex/link> ?x } } GROUP BY ?g",
    ];
    let plan = |q: &str| bg.explain(&bg.parse_query(q).unwrap(), &QueryOptions::default()).unwrap();
    for (i, q) in on_ids.iter().chain(&evaluated).enumerate() {
        let baseline = q.replacen(" }", " BIND(1 AS ?unused) }", 1);
        assert!(!plan(&baseline).contains("urn:x-beakgraph:fast#"), "{baseline}");
        let (expected, planned) = (answer(&bg, &baseline, false), answer(&bg, q, false));
        assert_ne!(expected, "error", "{q}");
        assert_eq!(expected, planned, "{q}");
        assert_eq!(plan(q).contains("urn:x-beakgraph:fast#"), i < on_ids.len(), "{q}\n{}", plan(q));
    }
    drop(bg);
    let _ = std::fs::remove_dir_all(&dir);
}

/// A grouped subquery joined on all its keys with a block that binds them:
/// only the groups the block's rows join are made, their rows begun at the
/// values one key takes there (OKN's `scales/booking-to-hearing`). The
/// answers are those of the group made whole, in the same order; where an
/// aggregate's value could depend on the order of its rows (`SUM`,
/// `GROUP_CONCAT`), or a key is not joined, the group is made whole.
#[test]
fn a_group_joined_on_its_keys_is_made_for_the_rows_it_joins() {
    use beakgraph::ingest::Normalizer;
    use beakgraph::writer::StoreBuilder;
    let dir = std::env::temp_dir().join(format!("beakgraph-seeded-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let ex = "http://ex/";
    let mut nt = String::new();
    for c in 0..20_000u32 {
        for k in 0..4u32 {
            let action = format!("<{ex}r{c}_{k}>");
            nt.push_str(&format!("<{ex}c{c}> <{ex}action> {action} .\n"));
            nt.push_str(&format!("<{ex}p{}> <{ex}action> {action} .\n", (c * 7 + k * 3) % 3000));
            let day = 1 + (c * 3 + k * 11) % 28;
            nt.push_str(&format!("{action} <{ex}date> \"2020-01-{day:02}\"^^<http://www.w3.org/2001/XMLSchema#date> .\n"));
            nt.push_str(&format!("{action} <{ex}weight> \"{}.5e0\"^^<http://www.w3.org/2001/XMLSchema#double> .\n", (c + k) % 7));
        }
    }
    for p in 0..3000u32 {
        nt.push_str(&format!("<{ex}p{p}> <{ex}entity> <{ex}s{}> .\n", p % 1000));
    }
    for i in 0..400u32 {
        let c = (i * 37) % 20_000;
        // A party of the case's actions, or another.
        let p = if i % 5 == 0 { (i * 11) % 3000 } else { (c * 7 + (i % 4) * 3) % 3000 };
        nt.push_str(&format!("<{ex}ch{i}> <{ex}case> <{ex}c{c}> .\n"));
        nt.push_str(&format!("<{ex}ch{i}> <{ex}subject> <{ex}p{p}> .\n"));
        nt.push_str(&format!("<{ex}ch{i}> <{ex}booking> <{ex}b{i}> .\n"));
        nt.push_str(&format!("<{ex}b{i}> <{ex}start> \"2020-01-{:02}\"^^<http://www.w3.org/2001/XMLSchema#date> .\n", 1 + i % 28));
    }
    let source = dir.join("seeded.nt");
    std::fs::write(&source, nt).unwrap();
    let store = dir.join("seeded.h5");
    let mut normalizer = Normalizer::new();
    let mut builder = StoreBuilder::new();
    beakgraph::rdf::read_file(&source, |st| {
        builder.add(&normalizer.quad(st.graph, st.subject, st.predicate, st.object)?);
        Ok(())
    })
    .unwrap();
    builder.write(&store).unwrap();
    let bg = BeakGraph::open(&store).unwrap();
    let outer = "?charge <http://ex/booking> ?booking ; <http://ex/subject> ?party ; <http://ex/case> ?case . \
                 ?booking <http://ex/start> ?bookingDate . ?party <http://ex/entity> ?spid";
    let inner = "?case <http://ex/action> ?a . ?other <http://ex/entity> ?spid ; <http://ex/action> ?a . ?a <http://ex/date> ?d";
    let weighed = "?case <http://ex/action> ?a . ?other <http://ex/entity> ?spid ; <http://ex/action> ?a . ?a <http://ex/weight> ?d";
    let query = |aggregates: &str, block: &str, keys: &str, after: &str| {
        format!("SELECT DISTINCT * WHERE {{ {outer} {{ SELECT {keys} {aggregates} WHERE {{ {block} }} GROUP BY {keys} }} {after} }}")
    };
    let seeded = [
        query("(MIN(?d) AS ?first)", inner, "?case ?spid", "FILTER(?first >= ?bookingDate)"),
        query("(MAX(?d) AS ?last) (COUNT(*) AS ?n) (COUNT(DISTINCT ?a) AS ?k)", inner, "?case ?spid", ""),
        format!(
            "SELECT * WHERE {{ {outer} {{ SELECT ?case ?spid (COUNT(*) AS ?n) WHERE {{ {inner} }} GROUP BY ?case ?spid HAVING (COUNT(*) < 2) }} }}"
        ),
    ];
    let whole = [
        query("(SUM(?d) AS ?total)", weighed, "?case ?spid", ""),
        query("(GROUP_CONCAT(?d) AS ?all)", inner, "?case ?spid", ""),
        // ?spid not joined: a key of the group that the outer rows do not share.
        format!("SELECT * WHERE {{ {outer} {{ SELECT ?case (MIN(?d) AS ?first) WHERE {{ {inner} }} GROUP BY ?case ?spid }} }}"),
    ];
    // The rows as the endpoint gives them, in order.
    let rows = |q: &str| -> Vec<String> {
        let parsed = bg.parse_query(q).unwrap();
        let QueryResults::Solutions(solutions) = bg.evaluate(&parsed, &QueryOptions::default()).unwrap() else { panic!("solutions") };
        let vars: Vec<String> = solutions.variables().iter().map(|v| v.as_str().to_owned()).collect();
        solutions
            .map(|s| {
                let s = s.unwrap();
                vars.iter().map(|v| s.get(v.as_str()).map(|t| t.to_string()).unwrap_or_default()).collect::<Vec<_>>().join("\t")
            })
            .collect()
    };
    // The groups the reserved pattern gives, as the plan counts them.
    let groups = |q: &str| -> Option<usize> {
        let plan = bg.explain(&bg.parse_query(q).unwrap(), &QueryOptions::default()).unwrap();
        let at = plan.find("<urn:x-beakgraph:fast#")?;
        let tail = &plan[at..];
        let n = tail.find("number of results: ")? + "number of results: ".len();
        tail[n..].split(|c: char| !c.is_ascii_digit()).next()?.parse().ok()
    };
    let all_groups = groups(&format!("SELECT ?case ?spid (MIN(?d) AS ?first) WHERE {{ {inner} }} GROUP BY ?case ?spid")).unwrap();
    for (i, q) in seeded.iter().chain(&whole).enumerate() {
        // The group made by the evaluator, whole: a BIND keeps it from the store's plan of aggregates.
        let baseline = q.replacen("?a <http://ex/date> ?d", "?a <http://ex/date> ?d BIND(1 AS ?unused)", 1).replacen(
            "?a <http://ex/weight> ?d",
            "?a <http://ex/weight> ?d BIND(1 AS ?unused)",
            1,
        );
        assert_ne!(&baseline, q);
        let (mut expected, mut got) = (rows(&baseline), rows(q));
        assert!(!expected.is_empty(), "{q}");
        if i >= seeded.len() {
            // A row joined with several groups: they come in the order the evaluator's table gives them.
            expected.sort();
            got.sort();
        }
        assert_eq!(expected, got, "{q}");
        let made = groups(q);
        if i < seeded.len() {
            assert!(made.is_some_and(|n| n * 10 < all_groups), "{q}: {made:?} of {all_groups} groups made");
        } else {
            assert!(made.is_none_or(|n| n == all_groups), "{q}: {made:?} of {all_groups} groups made");
        }
    }
    drop(bg);
    let _ = std::fs::remove_dir_all(&dir);
}

/// A block whose order is cut by a cross product, the order of the answer
/// free: what is after the cut is run once and hash-joined, not run again
/// for each row before it (OKN's `prokn/lincs_kinase_perturbations`). Where
/// the answer keeps the order of the rows, or the block is joined
/// throughout, it is a chain as before. The answers are the evaluator's.
#[test]
fn a_cross_product_in_a_block_runs_each_side_once() {
    use beakgraph::ingest::Normalizer;
    use beakgraph::writer::StoreBuilder;
    let dir = std::env::temp_dir().join(format!("beakgraph-apart-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let ex = "http://ex/";
    let mut nt = String::new();
    for i in 0..12u32 {
        nt.push_str(&format!("<{ex}p{i}> <{ex}kind> <{ex}P> .\n<{ex}p{i}> <{ex}src> \"L\" .\n<{ex}p{i}> <{ex}ref> <{ex}u{}> .\n", i % 25));
    }
    for i in 0..3000u32 {
        nt.push_str(&format!("<{ex}c{i}> <{ex}src> \"D\" .\n<{ex}c{i}> <{ex}label> \"l{}\" .\n", i % 50));
        if i % 3 == 0 {
            nt.push_str(&format!("<{ex}c{i}> <{ex}kind> <{ex}C> .\n"));
        }
        if i % 7 == 0 {
            nt.push_str(&format!("<{ex}c{i}> <{ex}match> <{ex}u{}> .\n", i % 25));
        }
        nt.push_str(&format!("<{ex}c{i}> <{ex}gene> <{ex}g{}> .\n<{ex}g{}> <{ex}kind> <{ex}G> .\n", i % 8, i % 8));
    }
    let source = dir.join("apart.nt");
    std::fs::write(&source, nt).unwrap();
    let store = dir.join("apart.h5");
    let mut normalizer = Normalizer::new();
    let mut builder = StoreBuilder::new();
    beakgraph::rdf::read_file(&source, |st| {
        builder.add(&normalizer.quad(st.graph, st.subject, st.predicate, st.object)?);
        Ok(())
    })
    .unwrap();
    builder.write(&store).unwrap();
    let bg = BeakGraph::open(&store).unwrap();
    let pert = "?p <http://ex/kind> <http://ex/P> ; <http://ex/src> \"L\" ; <http://ex/ref> ?u .";
    let comp = "?c <http://ex/src> \"D\" ; <http://ex/kind> <http://ex/C> ; <http://ex/label> ?l .";
    let apart = [
        format!("SELECT DISTINCT ?l ?u WHERE {{ {pert} {comp} }} ORDER BY ?l ?u"),
        format!(
            "SELECT DISTINCT ?l ?u ?m WHERE {{ {pert} {comp} OPTIONAL {{ ?c <http://ex/match> ?m FILTER(?m = ?u) }} }} ORDER BY ?l ?u ?m"
        ),
        format!(
            "SELECT DISTINCT ?l ?u WHERE {{ {pert} {comp} OPTIONAL {{ ?c <http://ex/match> ?u }} \
             {{ ?c <http://ex/gene> ?g }} UNION {{ ?c <http://ex/label> \"l3\" BIND(?c AS ?g) }} }} ORDER BY ?l ?u LIMIT 100"
        ),
        // Three parts.
        format!("SELECT DISTINCT ?l ?u ?g WHERE {{ {pert} {comp} ?g <http://ex/kind> <http://ex/G> }} ORDER BY ?g ?l ?u LIMIT 500"),
    ];
    let chained = [
        // The answer in the order of the rows.
        format!("SELECT ?l ?u WHERE {{ {pert} {comp} }}"),
        // Joined throughout.
        format!("SELECT DISTINCT ?l ?u WHERE {{ {comp} ?c <http://ex/match> ?u }} ORDER BY ?l ?u"),
    ];
    let mut failures = Vec::new();
    for q in apart.iter().chain(&chained) {
        let (plain, planned) = (answer(&bg, q, true), answer(&bg, q, false));
        assert_ne!(plain, "error", "{q}");
        assert!(plain.lines().count() > 1, "{q}");
        if plain != planned {
            failures.push(format!("{q}\nplain:   {}\nplanned: {}", &plain[..plain.len().min(400)], &planned[..planned.len().min(400)]));
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n\n"));
    let plan = |q: &str| bg.explain(&bg.parse_query(q).unwrap(), &QueryOptions::default()).unwrap();
    for (i, q) in apart.iter().chain(&chained).enumerate() {
        let plan = plan(q);
        assert_eq!(plan.contains("keys = )"), i < apart.len(), "{q}\n{plan}");
    }
    drop(bg);
    let _ = std::fs::remove_dir_all(&dir);
}

/// A group whose first pattern has few rows, each leading to many: run on its
/// own first, its groups kept where it gets through them; where they are too
/// many, split among workers a run each row of the first pattern (OKN's
/// `sawgraph/samples_longchain_biota`, 15 PFAS and 334,296 observations of
/// them, on one thread before). The answers are the evaluator's, in its order.
#[test]
fn a_group_from_few_rows_is_tried_then_split_a_row_each() {
    use beakgraph::ingest::Normalizer;
    use beakgraph::writer::StoreBuilder;
    let dir = std::env::temp_dir().join(format!("beakgraph-trial-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let ex = "http://ex/";
    let mut nt = String::new();
    for c in 0..3u32 {
        let a = "<http://www.w3.org/1999/02/22-rdf-syntax-ns#type>";
        nt.push_str(&format!("<{ex}c{c}> {a} <{ex}Cat> .\n<{ex}k{c}> {a} <{ex}Kind> .\n"));
    }
    // Under each Cat 100,000 items, 300,000 in all - far more than one thread gets through in the
    // trial's 20 ms, on any machine; under each Kind 100.
    for i in 0..300_000u32 {
        nt.push_str(&format!("<{ex}i{i}> <{ex}in> <{ex}c{}> .\n<{ex}i{i}> <{ex}name> \"n{}\" .\n", i % 3, (i * 7919) % 1013));
    }
    for i in 0..300u32 {
        nt.push_str(&format!("<{ex}j{i}> <{ex}of> <{ex}k{}> .\n<{ex}j{i}> <{ex}name> \"m{}\" .\n", i % 3, (i * 31) % 97));
    }
    let source = dir.join("trial.nt");
    std::fs::write(&source, nt).unwrap();
    let store = dir.join("trial.h5");
    let mut normalizer = Normalizer::new();
    let mut builder = StoreBuilder::new();
    beakgraph::rdf::read_file(&source, |st| {
        builder.add(&normalizer.quad(st.graph, st.subject, st.predicate, st.object)?);
        Ok(())
    })
    .unwrap();
    builder.write(&store).unwrap();
    let bg = BeakGraph::open(&store).unwrap();
    // Aggregates of expressions: no plan of the store's takes them.
    let query = |class: &str, link: &str| {
        format!(
            "SELECT ?c (MAX(STRLEN(?n)) AS ?longest) (SAMPLE(?n) AS ?first) (SUM(STRLEN(?n)) AS ?all) \
             WHERE {{ ?c a <{ex}{class}> . ?i <{ex}{link}> ?c ; <{ex}name> ?n }} GROUP BY ?c"
        )
    };
    let (split, kept) = (query("Cat", "in"), query("Kind", "of"));
    let rows = |q: &str, one_thread: bool| -> Vec<Vec<Option<String>>> {
        let options = {
            let mut o = QueryOptions::default();
            o.one_thread = one_thread;
            o
        };
        let QueryResults::Solutions(solutions) = bg.evaluate(&bg.parse_query(q).unwrap(), &options).unwrap() else { panic!("rows") };
        solutions.map(|s| s.unwrap().values().iter().map(|t| t.as_ref().map(ToString::to_string)).collect()).collect()
    };
    for q in [&split, &kept] {
        let (plain, planned) = (answer(&bg, q, true), answer(&bg, q, false));
        assert_eq!(plain.lines().count(), 4, "{q}\n{plain}");
        assert_eq!(plain, planned, "{q}");
        assert_eq!(rows(q, false), rows(q, true), "{q}");
    }
    if std::thread::available_parallelism().map_or(1, |n| n.get()) >= 2 {
        let plan = |q: &str| bg.explain(&bg.parse_query(q).unwrap(), &QueryOptions::default()).unwrap();
        // The groups made by the time the query runs - by the workers, or by the trial - and no index read then.
        for plan in [plan(&split), plan(&kept)] {
            assert!(plan.contains("StaticBindings") && !plan.contains("Aggregate") && !plan.contains("QuadPattern"), "{plan}");
        }
    }
    drop(bg);
    let _ = std::fs::remove_dir_all(&dir);
}

/// A group over parts its pattern does not join, whose aggregates read one
/// part and give the same value however many times a row comes: grouped on
/// that part, joined with the others' distinct keys, not over their product
/// (OKN's `sockg` changes of SOC, 2,840 samples by the irrigation of 774
/// treatments). Other groups as before. The answers are the evaluator's.
#[test]
fn a_group_over_a_cross_product_is_grouped_on_its_side() {
    use beakgraph::ingest::Normalizer;
    use beakgraph::writer::StoreBuilder;
    let dir = std::env::temp_dir().join(format!("beakgraph-product-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let (ex, xsd) = ("http://ex/", "http://www.w3.org/2001/XMLSchema#");
    let mut nt = String::new();
    for i in 0..600u32 {
        nt.push_str(&format!("<{ex}s{i}> <{ex}field> \"f{}\" .\n", i % 9));
        nt.push_str(&format!("<{ex}s{i}> <{ex}date> \"20{:02}-{:02}-{:02}\"^^<{xsd}date> .\n", i % 23, 1 + i % 12, 1 + i % 28));
        if i % 4 != 0 {
            nt.push_str(&format!("<{ex}s{i}> <{ex}depth> \"{}\"^^<{xsd}integer> .\n", i % 7));
        }
    }
    for j in 0..50u32 {
        nt.push_str(&format!("<{ex}t{j}> <{ex}id> \"t{j}\" .\n<{ex}t{j}> <{ex}irrigation> <{ex}irr{}> .\n", j % 2));
        if j % 3 == 0 {
            nt.push_str(&format!("<{ex}t{j}> <{ex}irrigation> <{ex}irr2> .\n"));
        }
    }
    for k in 0..4u32 {
        nt.push_str(&format!("<{ex}g{k}> <{ex}kind> <{ex}G> .\n"));
    }
    let source = dir.join("product.nt");
    std::fs::write(&source, nt).unwrap();
    let store = dir.join("product.h5");
    let mut normalizer = Normalizer::new();
    let mut builder = StoreBuilder::new();
    beakgraph::rdf::read_file(&source, |st| {
        builder.add(&normalizer.quad(st.graph, st.subject, st.predicate, st.object)?);
        Ok(())
    })
    .unwrap();
    builder.write(&store).unwrap();
    let bg = BeakGraph::open(&store).unwrap();
    let p = "PREFIX ex: <http://ex/> PREFIX xsd: <http://www.w3.org/2001/XMLSchema#>";
    let samples = "?s ex:field ?f ; ex:date ?d .";
    let treatments = "?t ex:id ?tid ; ex:irrigation ?m .";
    let apart = [
        format!("{p} SELECT ?f ?m (MIN(?d) AS ?first) WHERE {{ {samples} {treatments} }} GROUP BY ?f ?m ORDER BY ?f ?m"),
        // BINDs and filters of each part, a count of distinct values.
        format!(
            "{p} SELECT ?f ?m (MAX(?d) AS ?last) (COUNT(DISTINCT ?x) AS ?n) WHERE {{ BIND(4 AS ?most) {samples} ?s ex:depth ?x \
             FILTER(?x <= ?most) {treatments} FILTER(?m != ex:irr0) }} GROUP BY ?f ?m ORDER BY ?f ?m"
        ),
        // Three parts.
        format!("{p} SELECT ?f ?m ?g (MIN(?d) AS ?first) WHERE {{ {samples} {treatments} ?g ex:kind ex:G }} GROUP BY ?f ?m ?g"),
        // No key in the other part.
        format!("{p} SELECT ?f (MIN(?d) AS ?first) WHERE {{ {samples} {treatments} }} GROUP BY ?f"),
        // An OPTIONAL and a group with a filter of its own, each a part whole.
        format!(
            "{p} SELECT ?f ?m (MIN(?d) AS ?first) (MAX(?x) AS ?deepest) WHERE {{ {samples} OPTIONAL {{ ?s ex:depth ?x }} \
             {{ ?t ex:irrigation ?m FILTER(?m != ex:irr1) }} }} GROUP BY ?f ?m"
        ),
        // A blank node of the triples.
        format!("{p} SELECT ?f ?m (MIN(?d) AS ?first) WHERE {{ _:b ex:field ?f ; ex:date ?d . {treatments} }} GROUP BY ?f ?m"),
        // In a subquery, with a HAVING.
        format!(
            "{p} SELECT * WHERE {{ {{ SELECT ?f ?m (MIN(?d) AS ?first) WHERE {{ {samples} {treatments} }} GROUP BY ?f ?m \
             HAVING (MIN(?d) != \"2000-01-01\"^^xsd:date) }} }} ORDER BY ?f ?m"
        ),
    ];
    let empty = [
        // The other part without a row: no group.
        format!("{p} SELECT ?f ?m (MIN(?d) AS ?first) WHERE {{ {samples} ?t ex:none ?m }} GROUP BY ?f ?m"),
        // The grouped part without one.
        format!("{p} SELECT ?f ?m (MIN(?d) AS ?first) WHERE {{ ?s ex:none ?f ; ex:date ?d . {treatments} }} GROUP BY ?f ?m"),
    ];
    let together = [
        // How many times a row comes counts.
        format!("{p} SELECT ?f ?m (COUNT(*) AS ?n) WHERE {{ {samples} {treatments} }} GROUP BY ?f ?m"),
        format!("{p} SELECT ?f ?m (SUM(?x) AS ?n) WHERE {{ {samples} ?s ex:depth ?x . {treatments} }} GROUP BY ?f ?m"),
        // An aggregate of both parts.
        format!("{p} SELECT ?f (MIN(CONCAT(STR(?d), STR(?m))) AS ?first) WHERE {{ {samples} {treatments} }} GROUP BY ?f"),
        // A filter that joins them.
        format!("{p} SELECT ?f ?m (MIN(?d) AS ?first) WHERE {{ {samples} {treatments} FILTER(?tid != ?f) }} GROUP BY ?f ?m"),
        // No key in the aggregates' part.
        format!("{p} SELECT ?m (MIN(?d) AS ?first) WHERE {{ {samples} {treatments} }} GROUP BY ?m"),
    ];
    let mut failures = Vec::new();
    for (i, q) in apart.iter().chain(&empty).chain(&together).enumerate() {
        let (plain, planned) = (answer(&bg, q, true), answer(&bg, q, false));
        assert_ne!(plain, "error", "{q}");
        assert_eq!(plain.lines().count() > 1, !(apart.len()..apart.len() + empty.len()).contains(&i), "{q}\n{plain}");
        if plain != planned {
            failures.push(format!("{q}\nplain:   {}\nplanned: {}", &plain[..plain.len().min(400)], &planned[..planned.len().min(400)]));
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n\n"));
    let plan = |q: &str| bg.explain(&bg.parse_query(q).unwrap(), &QueryOptions::default()).unwrap();
    for (i, q) in apart.iter().chain(&empty).chain(&together).enumerate() {
        let plan = plan(q);
        assert_eq!(plan.contains("name: \"Distinct"), i < apart.len() + empty.len(), "{q}\n{plan}");
    }
    drop(bg);
    let _ = std::fs::remove_dir_all(&dir);
}

/// `MIN` and `MAX` of dates on ids, where Jena's order of them is total:
/// dates all without a timezone, date-times all with one (OKN's
/// scales/booking-to-hearing, the earliest hearing of each case and party);
/// dates and date-times mixed, each in a value space of its own (OKN's
/// sockg/avg_temp_increase). Dates with and without a timezone mixed are
/// left to the evaluator. Either
/// way the answers are the evaluator's.
#[test]
fn extremes_of_dates_on_ids_where_their_order_is_total() {
    use beakgraph::ingest::Normalizer;
    use beakgraph::writer::StoreBuilder;
    let dir = std::env::temp_dir().join(format!("beakgraph-dates-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let xsd = "http://www.w3.org/2001/XMLSchema#";
    let mut nt = String::new();
    let mut x: u64 = 0x9e37_79b9_7f4a_7c15;
    for i in 0..6_000u32 {
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        let (y, m, d, h) = (1990 + x % 40, 1 + (x >> 8) % 12, 1 + (x >> 16) % 28, (x >> 24) % 24);
        nt.push_str(&format!("<http://ex/i{i}> <http://ex/group> <http://ex/g{}> .\n", i % 7));
        nt.push_str(&format!("<http://ex/i{i}> <http://ex/day> \"{y}-{m:02}-{d:02}\"^^<{xsd}date> .\n"));
        let zone = ["Z", "+02:00", "-05:30"][(x % 3) as usize];
        nt.push_str(&format!("<http://ex/i{i}> <http://ex/at> \"{y}-{m:02}-{d:02}T{h:02}:15:00{zone}\"^^<{xsd}dateTime> .\n"));
        let mixed = if i % 2 == 0 { "" } else { "Z" };
        nt.push_str(&format!("<http://ex/i{i}> <http://ex/mixed> \"{y}-{m:02}-{d:02}{mixed}\"^^<{xsd}date> .\n"));
        // Dates and date-times, all without a timezone: two value spaces, each ordered.
        let when = if i % 3 == 0 {
            format!("\"{y}-{m:02}-{d:02}T{h:02}:15:00\"^^<{xsd}dateTime>")
        } else {
            format!("\"{y}-{m:02}-{d:02}\"^^<{xsd}date>")
        };
        nt.push_str(&format!("<http://ex/i{i}> <http://ex/when> {when} .\n"));
    }
    let source = dir.join("dates.nt");
    std::fs::write(&source, nt).unwrap();
    let store = dir.join("dates.h5");
    let mut normalizer = Normalizer::new();
    let mut builder = StoreBuilder::new();
    beakgraph::rdf::read_file(&source, |st| {
        builder.add(&normalizer.quad(st.graph, st.subject, st.predicate, st.object)?);
        Ok(())
    })
    .unwrap();
    builder.write(&store).unwrap();
    let bg = BeakGraph::open(&store).unwrap();
    let on_ids = |q: &str| bg.explain(&bg.parse_query(q).unwrap(), &QueryOptions::default()).unwrap().contains("urn:x-beakgraph:fast#");
    let total = [
        "SELECT ?g (MIN(?d) AS ?lo) (MAX(?d) AS ?hi) WHERE { ?i <http://ex/group> ?g ; <http://ex/day> ?d } GROUP BY ?g",
        "SELECT ?g (MIN(?t) AS ?lo) (MAX(?t) AS ?hi) (COUNT(*) AS ?n) WHERE { ?i <http://ex/group> ?g ; <http://ex/at> ?t } GROUP BY ?g",
        "SELECT (MIN(?d) AS ?lo) (MAX(?t) AS ?hi) WHERE { ?i <http://ex/day> ?d ; <http://ex/at> ?t }",
        "SELECT ?g (MIN(?w) AS ?lo) (MAX(?w) AS ?hi) WHERE { ?i <http://ex/group> ?g ; <http://ex/when> ?w } GROUP BY ?g",
    ];
    let mixed = ["SELECT ?g (MIN(?d) AS ?lo) WHERE { ?i <http://ex/group> ?g ; <http://ex/mixed> ?d } GROUP BY ?g"];
    for q in total.iter().chain(&mixed) {
        let evaluated = q.replacen(" }", " BIND(1 AS ?unused) }", 1);
        assert_eq!(answer(&bg, &evaluated, false), answer(&bg, q, false), "{q}");
    }
    for q in total {
        assert!(on_ids(q), "not on ids: {q}");
    }
    assert!(!on_ids(mixed[0]), "dates with and without a timezone on ids");
    drop(bg);
    let _ = std::fs::remove_dir_all(&dir);
}

/// A sequence cut before its `UNION`, hashed where the answer is sorted (its
/// order the sort's, whatever the order of the rows) and what is before the
/// `UNION` has many rows while the rest is quick on its own (OKN's
/// prokn/lincs_kinase_perturbations); run once a row, as Jena runs it, where
/// the answer is not sorted. The answers are the evaluator's either way.
#[test]
fn a_sorted_answer_hashes_a_union_after_many_rows() {
    use beakgraph::ingest::Normalizer;
    use beakgraph::writer::StoreBuilder;
    let dir = std::env::temp_dir().join(format!("beakgraph-hashed-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let mut nt = String::new();
    for a in 0..400 {
        nt.push_str(&format!("<http://ex/a{a}> <http://ex/p> \"{a}\" .\n"));
    }
    for b in 0..300 {
        nt.push_str(&format!("<http://ex/b{b}> <http://ex/q> \"{b}\" .\n"));
        let (r, s) = if b % 2 == 0 { ("r", "s") } else { ("s", "r") };
        nt.push_str(&format!("<http://ex/b{b}> <http://ex/{r}> <http://ex/x{}> .\n", b % 7));
        if b % 5 == 0 {
            nt.push_str(&format!("<http://ex/b{b}> <http://ex/{s}> <http://ex/x{}> .\n", b % 3));
        }
    }
    let source = dir.join("hashed.nt");
    std::fs::write(&source, nt).unwrap();
    let store = dir.join("hashed.h5");
    let mut normalizer = Normalizer::new();
    let mut builder = StoreBuilder::new();
    beakgraph::rdf::read_file(&source, |st| {
        builder.add(&normalizer.quad(st.graph, st.subject, st.predicate, st.object)?);
        Ok(())
    })
    .unwrap();
    builder.write(&store).unwrap();
    let bg = BeakGraph::open(&store).unwrap();
    let body = "?a <http://ex/p> ?v . ?b <http://ex/q> ?w { ?b <http://ex/r> ?x } UNION { ?b <http://ex/s> ?x }";
    let sorted = format!("SELECT ?a ?b ?x WHERE {{ {body} }} ORDER BY ?x ?b DESC(?a) LIMIT 50");
    let unsorted = format!("SELECT (COUNT(*) AS ?n) WHERE {{ {body} }}");
    for q in [&sorted, &unsorted] {
        assert_eq!(answer(&bg, q, true), answer(&bg, q, false), "{q}");
    }
    let plan = |q: &str| bg.explain(&bg.parse_query(q).unwrap(), &QueryOptions::default()).unwrap();
    let (hashed, looped) = (plan(&sorted), plan(&unsorted));
    assert!(hashed.contains("\"Join(HashBuild"), "not hashed: {hashed}");
    assert!(!looped.contains("\"Join(HashBuild"), "hashed: {looped}");
    drop(bg);
    let _ = std::fs::remove_dir_all(&dir);
}

/// With duplicates removed from the answer, a triple whose variable nothing
/// else reads matters only by whether it has a match: looked up as an
/// existence check, not a row a match (OKN's scales/jail-population). Not
/// without `DISTINCT`, nor where the variable is selected or read again. The
/// answers, and their order, are the evaluator's.
#[test]
fn a_variable_read_once_is_checked_for_existence_under_distinct() {
    let checked = [
        "SELECT DISTINCT ?s WHERE { ?s p:link0 ?o . ?o p:name1 ?n }",
        "SELECT DISTINCT ?s ?o WHERE { ?s p:link0 ?o . ?s p:value0 ?v . ?o p:link1 ?x } ORDER BY ?o ?s",
        "SELECT DISTINCT ?o WHERE { ?s p:link0 ?o OPTIONAL { ?o p:name1 ?n . ?o p:tag0 ?t FILTER(?n != \"\") } }",
    ];
    let unchecked = [
        "SELECT ?s WHERE { ?s p:link0 ?o . ?o p:name1 ?n }",
        "SELECT DISTINCT ?s ?n WHERE { ?s p:link0 ?o . ?o p:name1 ?n }",
        "SELECT DISTINCT ?s WHERE { ?s p:link0 ?o . ?o p:name1 ?n FILTER(?n != \"x\") }",
        "SELECT DISTINCT ?s (COUNT(*) AS ?c) WHERE { ?s p:link0 ?o . ?o p:name1 ?n } GROUP BY ?s",
    ];
    let queries: Vec<String> = checked.iter().chain(&unchecked).map(|q| format!("{P}{q}")).collect();
    same("gen/gen.h5", &queries);
    same("sparql/sq.h5", &queries);
    let bg = BeakGraph::open(testdata("gen/gen.h5")).unwrap();
    let plan = |q: &str| bg.explain(&bg.parse_query(&format!("{P}{q}")).unwrap(), &QueryOptions::default()).unwrap();
    for q in checked {
        assert!(plan(q).contains("EXISTS"), "no existence check: {q}");
    }
    for q in unchecked {
        assert!(!plan(q).contains("EXISTS"), "an existence check: {q}");
    }
}

/// A pattern after a `MINUS` whose left side has no row has none either: the
/// left alone is run, the `MINUS`'s right side and the pattern after it never
/// built (OKN's spaceflight-vs-ground-control-60day-deg). The answer is the
/// evaluator's, none.
#[test]
fn a_minus_from_nothing_builds_nothing() {
    // A right side that a `NOT EXISTS` would not answer for ([`a_minus_that_is_a_not_exists_is_looked_up`]).
    let empty = "SELECT * WHERE { ?s p:nothing ?o MINUS { ?s p:tag0 ?t OPTIONAL { ?t p:name1 ?m } } ?o p:name1 ?n }";
    let full = "SELECT * WHERE { ?s p:link0 ?o MINUS { ?s p:tag0 ?t OPTIONAL { ?t p:name1 ?m } } ?o p:name1 ?n }";
    same("gen/gen.h5", &[format!("{P}{empty}"), format!("{P}{full}")]);
    let bg = BeakGraph::open(testdata("gen/gen.h5")).unwrap();
    let plan = |q: &str| bg.explain(&bg.parse_query(&format!("{P}{q}")).unwrap(), &QueryOptions::default()).unwrap();
    assert!(!plan(empty).contains("AntiJoin"), "{}", plan(empty));
    assert!(plan(full).contains("AntiJoin"), "{}", plan(full));
}

/// A `MINUS` that has the rows of a `FILTER NOT EXISTS` is one: its right
/// side looked up once a row of its left rather than built whole (OKN's
/// `spoke-genelab/spaceflight-vs-ground-control-60day-deg`, the same shape
/// as the first query). It is not where the right side reads a variable of
/// the left that it does not bind itself, shares none with it, or is not
/// triples under filters. The answers are the evaluator's either way.
#[test]
fn a_minus_that_is_a_not_exists_is_looked_up() {
    use beakgraph::convert::{BuildOptions, convert_with};
    use beakgraph::void::VoidMode;
    let dir = std::env::temp_dir().join(format!("beakgraph-minus-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let ex = "http://ex/";
    let mut nt = String::new();
    for i in 0..60u32 {
        let (study, assay) = (i % 7, i);
        nt.push_str(&format!("<{ex}st{study}> <{ex}did> <{ex}a{assay}> .\n"));
        nt.push_str(&format!("<{ex}a{assay}> <{ex}f1> \"d{}\" .\n", i % 4));
        if i % 3 != 0 {
            nt.push_str(&format!("<{ex}a{assay}> <{ex}f2> \"d{}\" .\n", i % 5));
        }
        if i % 4 == 1 {
            nt.push_str(&format!("<{ex}a{assay}> <{ex}ground> \"yes\" .\n"));
        }
        for g in 0..(i % 3) {
            nt.push_str(&format!("<{ex}a{assay}> <{ex}out> <{ex}gene{}> .\n", (i + g) % 11));
        }
    }
    let source = dir.join("minus.nt");
    std::fs::write(&source, nt).unwrap();
    let store = dir.join("minus.h5");
    let options = {
        let mut o = BuildOptions::default();
        o.void = Some(VoidMode::Exact);
        o
    };
    convert_with(&[source.as_path()], None, &store, None, &options).unwrap();
    let bg = BeakGraph::open(&store).unwrap();
    let not_built = [
        // It shares no variable, and takes no row away.
        "SELECT * WHERE { ?a ex:f1 ?x MINUS { ?b ex:f2 ?y } }",
        "SELECT * WHERE { ?st ex:did ?a . ?a ex:f1 ?x MINUS { ?st ex:did ?a . ?a ex:f1 ?f . ?st ex:did ?g . ?g ex:ground \"yes\" ; ex:f2 ?f FILTER NOT EXISTS { ?a ex:f2 ?f } } ?a ex:out ?o }",
        "SELECT * WHERE { ?st ex:did ?a . ?a ex:f1 ?x MINUS { ?st ex:did ?a . ?a ex:f1 ?f . ?st ex:did ?g . ?g ex:ground \"yes\" ; ex:f2 ?f FILTER NOT EXISTS { ?a ex:f2 ?f } } ?a ex:out ?o } ORDER BY ?o ?a",
        "SELECT * WHERE { ?st ex:did ?a MINUS { ?a ex:f2 ?f FILTER(?f != \"d1\") } }",
        "SELECT * WHERE { ?st ex:did ?a OPTIONAL { ?a ex:f1 ?x } MINUS { ?a ex:f2 ?x } }",
        "SELECT * WHERE { ?st ex:did ?a MINUS { { ?a ex:f2 \"d2\" } UNION { ?a ex:ground ?y } } ?a ex:f1 ?x }",
    ];
    let built = [
        "SELECT * WHERE { ?st ex:did ?a . ?a ex:f1 ?x MINUS { ?a ex:f2 ?f FILTER(?f != ?x) } }",
        "SELECT * WHERE { ?st ex:did ?a MINUS { ?a ex:f2 ?f OPTIONAL { ?a ex:ground ?x } } }",
        "SELECT * WHERE { ?st ex:did ?a OPTIONAL { ?a ex:ground ?y } MINUS { ?a ex:f2 ?f FILTER(!BOUND(?y)) } }",
    ];
    let all: Vec<String> = not_built.iter().chain(&built).map(|q| format!("PREFIX ex: <{ex}> {q}")).collect();
    let mut failures = Vec::new();
    for q in &all {
        let (plain, planned) = (answer(&bg, q, true), answer(&bg, q, false));
        assert_ne!(plain, "error", "{q}");
        if plain != planned {
            failures.push(format!("{q}\nplain:   {plain}\nplanned: {planned}"));
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n\n"));
    let plan = |q: &str| bg.explain(&bg.parse_query(q).unwrap(), &QueryOptions::default()).unwrap();
    for (i, q) in all.iter().enumerate() {
        assert_eq!(plan(q).contains("AntiJoin"), i >= not_built.len(), "{q}\n{}", plan(q));
    }
    drop(bg);
    let _ = std::fs::remove_dir_all(&dir);
}

/// A subquery that groups, run once before the triples after it and nothing
/// before it: its rows, which the planner runs it for to order those triples
/// against the first, are kept and are the query's (OKN's
/// `sockg/avg_soc_stock_by_state`). Its comparisons of values that may be
/// dates are Jena's, as in the query (spareval's would keep fewer rows); where it runs once a row - in an
/// `OPTIONAL`, an `EXISTS` - or a row holds a blank node, it is not kept. The
/// answers are the evaluator's either way.
#[test]
fn a_grouped_subquery_before_triples_is_run_once() {
    use beakgraph::convert::{BuildOptions, convert_with};
    use beakgraph::void::VoidMode;
    let dir = std::env::temp_dir().join(format!("beakgraph-kept-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let (ex, xsd) = ("http://ex/", "http://www.w3.org/2001/XMLSchema#");
    let mut nt = String::new();
    for i in 0..400u32 {
        let (unit, day) = (i % 23, 1 + i % 5);
        // A day written as the next one five hours east, which Jena reads at its UTC date and spareval does not.
        let date = if i % 7 == 0 { format!("2020-01-0{}+05:00", day + 1) } else { format!("2020-01-0{day}Z") };
        nt.push_str(&format!("<{ex}s{i}> <{ex}unit> <{ex}u{unit}> .\n"));
        nt.push_str(&format!("<{ex}s{i}> <{ex}date> \"{date}\"^^<{xsd}date> .\n"));
        nt.push_str(&format!("<{ex}s{i}> <{ex}value> \"{}\"^^<{xsd}double> .\n", 0.1 * f64::from(i % 13)));
        nt.push_str(&format!("<{ex}s{i}> <{ex}taken> \"2020-01-0{day}Z\"^^<{xsd}date> .\n"));
    }
    for unit in 0..23u32 {
        nt.push_str(&format!("<{ex}u{unit}> <{ex}within> <{ex}c{}> .\n", unit % 4));
        nt.push_str(&format!("<{ex}u{unit}> <{ex}tag> _:t{unit} .\n"));
    }
    for county in 0..4u32 {
        nt.push_str(&format!("<{ex}c{county}> <{ex}within> <{ex}st{}> .\n", county % 2));
    }
    for state in 0..2u32 {
        nt.push_str(&format!("<{ex}st{state}> <{ex}label> \"State {state}\" .\n"));
    }
    let source = dir.join("kept.nt");
    std::fs::write(&source, nt).unwrap();
    let store = dir.join("kept.h5");
    let options = {
        let mut o = BuildOptions::default();
        o.void = Some(VoidMode::Exact);
        o
    };
    convert_with(&[source.as_path()], None, &store, None, &options).unwrap();
    let bg = BeakGraph::open(&store).unwrap();
    let grouped = "{ SELECT ?e ?d (SUM(?v) AS ?total) WHERE { ?s ex:unit ?e ; ex:date ?d ; ex:value ?v ; ex:taken ?t FILTER(?d = ?t) } GROUP BY ?e ?d }";
    let kept = [
        format!(
            "SELECT ?label (AVG(?total) AS ?mean) WHERE {{ {grouped} ?e ex:within ?c . ?c ex:within ?st . ?st ex:label ?label }} GROUP BY ?label"
        ),
        format!("SELECT * WHERE {{ {grouped} ?e ex:within ?c . ?c ex:within ?st }} ORDER BY ?e ?d ?c"),
        "SELECT * WHERE { { SELECT ?e (MAX(?v) AS ?top) WHERE { ?s ex:unit ?e ; ex:value ?v } GROUP BY ?e ORDER BY DESC(?top) ?e LIMIT 5 } ?e ex:within ?c }".to_owned(),
    ];
    let not_kept = [
        format!("SELECT * WHERE {{ ?c ex:within ?st OPTIONAL {{ {grouped} ?e ex:within ?c }} }}"),
        format!("SELECT ?c WHERE {{ ?c ex:within ?st FILTER EXISTS {{ {grouped} ?e ex:within ?c }} }}"),
        "SELECT * WHERE { { SELECT ?e (SAMPLE(?b) AS ?tag) WHERE { ?e ex:tag ?b } GROUP BY ?e } ?e ex:within ?c }".to_owned(),
    ];
    let all: Vec<String> = kept.iter().chain(&not_kept).map(|q| format!("PREFIX ex: <{ex}> {q}")).collect();
    let mut failures = Vec::new();
    for q in &all {
        let (plain, planned) = (answer(&bg, q, true), answer(&bg, q, false));
        assert_ne!(plain, "error", "{q}");
        if plain != planned {
            failures.push(format!("{q}\nplain:   {plain}\nplanned: {planned}"));
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n\n"));
    let plan = |q: &str| bg.explain(&bg.parse_query(q).unwrap(), &QueryOptions::default()).unwrap();
    for (i, q) in all.iter().enumerate() {
        assert_eq!(plan(q).contains("StaticBindings"), i < kept.len(), "{q}\n{}", plan(q));
    }
    drop(bg);
    let _ = std::fs::remove_dir_all(&dir);
}

/// A `GROUP BY` that runs once takes its rows from workers and aggregates
/// them on one thread in their order: every aggregate - totals and averages
/// of doubles, `SAMPLE`, `GROUP_CONCAT`, the distinct ones, `MIN` and `MAX`
/// of dates - and the order of the groups are one thread's, for a key made
/// by `BIND`, under a filter, in a subquery and at the top. (Shapes
/// `GroupOnIds` answers on its own are not among them.)
#[test]
fn a_group_from_workers_is_one_threads() {
    use beakgraph::convert::{BuildOptions, convert_with};
    let dir = std::env::temp_dir().join(format!("beakgraph-groups-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let (ex, xsd) = ("http://ex/", "http://www.w3.org/2001/XMLSchema#");
    let mut nt = String::new();
    let mut x: u64 = 0x2545_f491_4f6c_dd1d;
    for i in 0..30_000u32 {
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        nt.push_str(&format!("<{ex}s{i}> <{ex}unit> <{ex}u{}> .\n", x % 211));
        nt.push_str(&format!("<{ex}s{i}> <{ex}value> \"{}\"^^<{xsd}double> .\n", (x >> 20) as f64 / 7.0e5));
        nt.push_str(&format!(
            "<{ex}s{i}> <{ex}day> \"20{:02}-0{}-1{}\"^^<{xsd}date> .\n",
            (x >> 8) % 30,
            1 + (x >> 12) % 9,
            (x >> 16) % 10
        ));
        nt.push_str(&format!("<{ex}s{i}> <{ex}tag> \"t{}\" .\n", (x >> 24) % 13));
    }
    for u in 0..211u32 {
        nt.push_str(&format!("<{ex}u{u}> <{ex}within> <{ex}c{}> .\n", u % 17));
    }
    let source = dir.join("groups.nt");
    std::fs::write(&source, nt).unwrap();
    let store = dir.join("groups.h5");
    convert_with(&[source.as_path()], None, &store, None, &BuildOptions::default()).unwrap();
    let bg = BeakGraph::open(&store).unwrap();
    let queries = [
        "SELECT ?u (SUM(?v * 1) AS ?total) (AVG(?v) AS ?mean) (COUNT(*) AS ?n) WHERE { ?s ex:unit ?u ; ex:value ?v } GROUP BY ?u",
        "SELECT ?u (SAMPLE(UCASE(?t)) AS ?one) (GROUP_CONCAT(?t) AS ?all) (COUNT(DISTINCT ?t) AS ?tags) WHERE { ?s ex:unit ?u ; ex:tag ?t } GROUP BY ?u",
        "SELECT ?u (MIN(?d) AS ?first) (MAX(?d) AS ?last) (SUM(DISTINCT ?v) AS ?once) WHERE { ?s ex:unit ?u ; ex:day ?d ; ex:value ?v FILTER(?v > 100) } GROUP BY ?u",
        "SELECT ?k (AVG(?v * 2) AS ?m) WHERE { ?s ex:unit ?u ; ex:value ?v BIND(STRLEN(STR(?u)) + FLOOR(?v / 1000) AS ?k) } GROUP BY ?k",
        "SELECT ?c (SUM(?total) AS ?all) WHERE { { SELECT ?u (SUM(?v * 1) AS ?total) WHERE { ?s ex:unit ?u ; ex:value ?v } GROUP BY ?u } ?u ex:within ?c } GROUP BY ?c",
        "SELECT (COUNT(*) AS ?n) (SUM(?v + 0) AS ?total) WHERE { ?s ex:value ?v }",
        "SELECT ?u (SUM(?v * ?k) AS ?t) WHERE { BIND(2 AS ?k) BIND(\"x\" AS ?x) ?s ex:unit ?u ; ex:value ?v FILTER(?v > ?k) } GROUP BY ?u",
    ];
    let rows = |q: &str, one_thread: bool| -> Vec<Vec<Option<String>>> {
        let options = {
            let mut o = QueryOptions::default();
            o.one_thread = one_thread;
            o
        };
        let QueryResults::Solutions(solutions) = bg.evaluate(&bg.parse_query(q).unwrap(), &options).unwrap() else { panic!("rows") };
        solutions.map(|s| s.unwrap().values().iter().map(|t| t.as_ref().map(ToString::to_string)).collect()).collect()
    };
    let parallel = std::thread::available_parallelism().map_or(1, |n| n.get()) >= 2;
    for q in queries {
        let q = format!("PREFIX ex: <{ex}> {q}");
        let one = rows(&q, true);
        assert!(!one.is_empty(), "{q}");
        assert_eq!(rows(&q, false), one, "{q}");
        let plan = bg.explain(&bg.parse_query(&q).unwrap(), &QueryOptions::default()).unwrap();
        assert_eq!(plan.contains("StaticBindings"), parallel, "{q}\n{}", &plan[..plan.len().min(400)]);
    }
    drop(bg);
    let _ = std::fs::remove_dir_all(&dir);
}

/// The rows of each group over a small store, as SPARQL 1.1 §18 defines them: the values of its
/// variables in alphabetical order, `-` for none, the prefix left out.
fn holds(name: &str, groups: &[(&str, &[&str])]) {
    const DATA: &str = "@prefix : <http://ex/> .\n:x :w 5 ; :q :y ; :r 3 .\n:y :w 3 , 1 ; :q :x , :z .\n\
                        :z :w 2 ; :r :x .\n:t :w 3 ; :q :t .\n";
    const LESS: &str = ":y :w 1 ; :q :x , :z .\n:z :w 2 .\n:t :w 3 ; :q :t .\n";
    let dir = std::env::temp_dir().join("beakgraph-tests").join(format!("plans-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let (source, dest) = (dir.join("small.trig"), dir.join("small.h5"));
    let triples = DATA.split_once('\n').expect("a prefix first").1;
    std::fs::write(&source, format!("{DATA}:g1 {{ {triples} }}\n:g2 {{ {LESS} }}\n")).unwrap();
    beakgraph::convert::convert_with(&[&source], None, &dest, None, &Default::default()).unwrap();
    let bg = BeakGraph::open(&dest).unwrap();
    for (group, expected) in groups {
        let mut variables: Vec<&str> = group.split('?').skip(1).map(|v| &v[..1]).collect();
        variables.sort_unstable();
        variables.dedup();
        let head: String = variables.iter().map(|v| format!("?{v} ")).collect();
        let query = format!("PREFIX : <http://ex/> SELECT {head}{{ {group} }}");
        let value = |v: &str| match v.split_once('"') {
            _ if v.is_empty() => "-".to_owned(),
            Some((_, number)) => number.split('"').next().unwrap_or_default().to_owned(),
            None => v.replace("<http://ex/", "").replace('>', ""),
        };
        let mut rows: Vec<String> =
            answer(&bg, &query, false).lines().skip(1).map(|row| row.split('\t').map(value).collect::<Vec<_>>().join(" ")).collect();
        rows.sort_unstable();
        assert_eq!(rows, *expected, "{group}");
    }
    drop(bg);
    let _ = std::fs::remove_dir_all(&dir);
}

/// A filter that equates a variable with a term, which the planner sets in its triples, gives no row
/// the term in place of a value it has, or of none.
#[test]
fn a_filter_gives_no_row_a_value() {
    holds(
        "equalities",
        &[
            // The variable has a value by then, from an OPTIONAL or one side of a UNION.
            ("?b :w 3 OPTIONAL { ?b :q ?t } ?t :w ?a FILTER(?t = :x)", &["5 y x"]),
            ("?b :w 3 OPTIONAL { ?b :q ?t } ?t :w ?a FILTER(sameTerm(:x, ?t))", &["5 y x"]),
            ("?b :w 3 OPTIONAL { ?b :q ?t } OPTIONAL { ?t :w ?a FILTER(?t = :x) }", &["- t t", "- y z", "5 y x"]),
            ("{ ?b :w 3 } UNION { ?t :w 3 } ?t :q ?u FILTER(?t = :x)", &["t x y", "y x y"]),
            // It has none in some rows, and a disjunction is no value for them.
            ("{ ?b :w 3 } UNION { ?t :w 3 } FILTER(?t = :x || ?t = :y)", &["- y"]),
            ("{ ?b :w 3 } UNION { ?t :w 3 } FILTER(?t IN (:x, :y))", &["- y"]),
            ("{ ?b :w 3 } UNION { ?t :w 3 } OPTIONAL { ?b :q ?t } FILTER(?t = :x || ?t = :z)", &["y x", "y z"]),
            // A term said twice keeps a row once.
            ("?t :w ?a FILTER(?t IN (:x, :x, :z))", &["2 z", "5 x"]),
        ],
    );
}

/// A filter on a variable an `UNDEF` leaves without a value is of what the whole group gives it.
#[test]
fn a_filter_reads_what_the_group_binds_after_an_undef() {
    holds(
        "undef",
        &[
            ("VALUES ?b { UNDEF 5 } ?b :w ?a FILTER(BOUND(?b))", &["1 y", "2 z", "3 t", "3 y", "5 x"]),
            ("VALUES ?b { UNDEF :y } ?b :w ?a FILTER(?b = :x)", &["5 x"]),
            ("VALUES ?b { :y UNDEF } ?b :w ?a FILTER(?b = :x)", &["5 x"]),
            ("VALUES ?b { UNDEF :y } ?b :w ?a FILTER(?b IN (:x, :y))", &["1 y", "1 y", "3 y", "3 y", "5 x"]),
            ("VALUES ?b { UNDEF :y } ?b :w ?a FILTER(!BOUND(?b))", &[]),
            ("VALUES (?a ?b) { (1 UNDEF) (2 :y) } FILTER(!BOUND(?b))", &["1 -"]),
            ("VALUES (?t ?a) { (:z UNDEF) } ?b :q ?t . ?b :w ?a FILTER(?a = 1)", &["1 y z"]),
            ("?b :w ?a VALUES ?b { UNDEF :y } FILTER(?b = :x)", &["5 x"]),
            ("VALUES ?b { UNDEF :y } OPTIONAL { ?b :q ?t } FILTER(?b = :y)", &["y x", "y x", "y z", "y z"]),
        ],
    );
}

#[test]
fn a_minus_that_shares_no_variable_takes_no_row() {
    holds(
        "minus",
        &[
            ("?b :r :x OPTIONAL { ?b :w ?n MINUS { ?x :r ?y } }", &["z 2 - -"]),
            ("?s :r ?u OPTIONAL { { ?s :w ?n MINUS { ?x :r ?y } } ?s :r ?v }", &["2 z x x - -", "5 x 3 3 - -"]),
            ("?s :r ?u OPTIONAL { ?s :q ?t OPTIONAL { ?t :w ?n MINUS { ?x :r ?y } } }", &["- z - x - -", "1 x y 3 - -", "3 x y 3 - -"]),
            (
                "GRAPH ?g { ?s :q ?t OPTIONAL { ?t :w ?n MINUS { ?x :r ?y } } }",
                &[
                    "g1 1 x y - -",
                    "g1 2 y z - -",
                    "g1 3 t t - -",
                    "g1 3 x y - -",
                    "g1 5 y x - -",
                    "g2 - y x - -",
                    "g2 2 y z - -",
                    "g2 3 t t - -",
                ],
            ),
            // One that shares a variable takes what it did.
            ("?s :q ?t OPTIONAL { ?t :w ?n MINUS { ?t :q ?x } }", &["- t t -", "- x y -", "- y x -", "2 y z -"]),
            ("?s :r ?u OPTIONAL { { ?s :w ?n } UNION { ?s :q ?t } MINUS { ?t :w ?n } }", &["- x - 3", "- z - x"]),
        ],
    );
}

#[test]
fn an_optional_that_begins_a_group_is_matched_on_its_own() {
    holds(
        "optional",
        &[
            ("VALUES ?s { :z } { OPTIONAL { ?s :q ?t } ?s :w ?n }", &[]),
            ("?s :r ?u { OPTIONAL { ?s :q ?t } ?s :w ?n }", &["5 x y 3"]),
            ("{ OPTIONAL { ?s :q ?t } ?s :w ?n } VALUES ?s { :z }", &[]),
            ("OPTIONAL { ?s :q ?t } ?s :w ?n VALUES ?s { :z }", &[]),
            ("?s :r ?u { ?s :w ?n OPTIONAL { ?s :q ?t } }", &["2 z - x", "5 x y 3"]),
            ("?s :r ?u OPTIONAL { OPTIONAL { ?s :q ?t } ?s :w ?n }", &["- z - x", "5 x y 3"]),
            // One that matches nothing in the store, and one that a filter is in.
            ("?s :r ?u { OPTIONAL { ?s :none ?t } ?s :w ?n }", &["2 z - x", "5 x - 3"]),
            ("?s :r ?u { OPTIONAL { ?s :q ?t FILTER(?t != :x) } ?s :w ?n }", &["5 x y 3"]),
            ("?s :r ?u { OPTIONAL { ?s :q ?t FILTER(?t = 7) } ?s :w ?n }", &["2 z - x", "5 x - 3"]),
            ("?s :r ?u { OPTIONAL { ?s :q ?t } }", &["x y 3"]),
            ("GRAPH :g2 { VALUES ?s { :z } { OPTIONAL { ?s :r ?t } ?s :w ?n } }", &["2 z -"]),
            ("GRAPH ?g { VALUES ?s { :z } { OPTIONAL { ?s :r ?t } ?s :w ?n } }", &["g1 2 z x", "g2 2 z -"]),
        ],
    );
}

#[test]
fn a_join_in_any_graph_keeps_the_graph() {
    holds(
        "graph",
        &[
            (
                "GRAPH ?g { ?s :q ?t { ?t :w ?n } UNION { ?s :r ?n } }",
                &["g1 1 x y", "g1 2 y z", "g1 3 t t", "g1 3 x y", "g1 3 x y", "g1 5 y x", "g2 2 y z", "g2 3 t t"],
            ),
            ("GRAPH ?g { ?s :w 3 { OPTIONAL { ?s :q ?b } } }", &["t g1 t", "t g2 t", "x g1 y", "z g1 y"]),
            (
                "GRAPH ?g { ?s :q ?b OPTIONAL { OPTIONAL { ?s :w 5 } } }",
                &["t g1 t", "t g2 t", "x g1 y", "x g2 y", "y g1 x", "z g1 y", "z g2 y"],
            ),
        ],
    );
}

#[test]
fn a_subquerys_own_variable_is_not_the_rows() {
    holds(
        "subquery",
        &[
            ("?s :w ?a { SELECT ?a { ?x :w ?a . ?s :q ?x FILTER(?s != :y) } }", &["1 y -", "3 t -", "3 t -", "3 y -", "3 y -"]),
            ("?s :r ?a { SELECT ?t { ?t :q ?t . ?s :w ?n FILTER(COALESCE(?s, :x) = :x) } }", &["3 - x t", "x - z t"]),
            (
                "?s :r ?a { SELECT ?a { ?s :r ?a OPTIONAL { { SELECT ?b { ?b :q ?s FILTER(?s != :t) } } } } }",
                &["3 - x", "3 - x", "3 - x", "x - z", "x - z", "x - z"],
            ),
            ("?s :r ?a FILTER EXISTS { ?a :w ?n { SELECT ?a { ?s :q ?a FILTER(?s != :x) } } }", &["x - z"]),
        ],
    );
}

#[test]
fn an_optional_that_begins_a_group_is_looked_up_for_a_few_rows() {
    let bg = BeakGraph::open(testdata("gen/gen.h5")).unwrap();
    let plan = |q: &str| bg.explain(&bg.parse_query(&format!("{P}{q}")).unwrap(), &QueryOptions::default()).unwrap();
    // It has a row in the store and is its pattern, or none and is nothing: a join as any is.
    let looked_up = [
        "SELECT * WHERE { ?s p:tag0 ?t { OPTIONAL { ?s p:link0 ?o } ?s p:name1 ?n } } LIMIT 5",
        "SELECT * WHERE { ?s p:tag0 ?t { OPTIONAL { ?s p:nothing ?o } ?s p:name1 ?n } } LIMIT 5",
    ];
    // With a filter in it, it is matched whole.
    let hashed = "SELECT * WHERE { ?s p:tag0 ?t { OPTIONAL { ?s p:link0 ?o FILTER(?o != ?s) } ?s p:name1 ?n } } LIMIT 5";
    for q in looked_up {
        assert!(!plan(q).contains("HashBuild"), "{q}\n{}", plan(q));
    }
    assert!(plan(hashed).contains("HashBuild"), "{}", plan(hashed));
}

#[test]
fn a_filter_waits_for_a_variable_a_bind_or_a_subquery_leaves_unbound() {
    holds(
        "unbound",
        &[
            ("BIND(1/0 AS ?a) ?t :w ?a FILTER(?a = 5)", &["5 x"]),
            ("BIND(1/0 AS ?a) ?t :w ?a FILTER(BOUND(?a))", &["1 y", "2 z", "3 t", "3 y", "5 x"]),
            ("BIND(1/0 AS ?a) ?t :w ?a FILTER(!BOUND(?a))", &[]),
            ("BIND(1/0 AS ?a) BIND(COALESCE(?a, :x) AS ?b) ?b :w ?a FILTER(?a = 5)", &["5 x"]),
            ("GRAPH ?g { BIND(1/0 AS ?a) ?t :w ?a FILTER(?a = 1) }", &["1 g1 y", "1 g2 y"]),
            // It has a value in one row and none in the other.
            ("?s :r ?u BIND(?u + 2 AS ?a) ?t :w ?a FILTER(?a < 5)", &["1 z y x", "2 z z x", "3 z t x", "3 z y x"]),
            ("?s :r ?u BIND(?u + 2 AS ?a) ?t :w ?a FILTER(?a > 4)", &["5 x x 3", "5 z x x"]),
            ("?s :w ?n BIND(?n / 0 AS ?a) OPTIONAL { ?s :r ?a } FILTER(BOUND(?a))", &["3 5 x", "x 2 z"]),
            // What a subquery selects, or groups by.
            ("{ SELECT ?a { :t :q ?x } } ?t :w ?a FILTER(?a = 5 || ?a = 1)", &["1 y -", "5 x -"]),
            ("{ SELECT ?s ?t { ?s :r ?n OPTIONAL { ?s :q ?t } } } ?t :w ?a FILTER(?t = :x)", &["5 - z x"]),
            ("{ SELECT ?t (COUNT(*) AS ?c) { ?s :w ?n } GROUP BY ?t } ?s :q ?t FILTER(?t = :x)", &["5 - y x"]),
            ("?s :w 3 { SELECT ?t (COUNT(*) AS ?c) { ?s :w ?n } GROUP BY ?t } ?s :q ?t FILTER EXISTS { ?t :w 5 }", &["5 - y x"]),
        ],
    );
}

#[test]
fn a_bind_in_a_group_is_joined_with_the_value_a_row_has() {
    holds(
        "bind",
        &[
            ("VALUES ?s { :t } { BIND(:y AS ?s) ?t :q ?s }", &[]),
            ("VALUES ?s { :y } { BIND(:y AS ?s) ?t :q ?s }", &["y x"]),
            ("?s :w 2 OPTIONAL { ?t :r ?a BIND(:z AS ?s) }", &["3 z x", "x z z"]),
            ("?s :w 2 OPTIONAL { ?t :r ?a BIND(:y AS ?s) }", &["- z -"]),
            ("?s :w 3 { BIND(:y AS ?s) ?s :q ?n } UNION { ?s :r ?n }", &["x y", "z y"]),
            ("GRAPH ?g { ?s :w 3 { BIND(:y AS ?s) ?s :q ?n } }", &["g1 x y", "g1 z y"]),
            // It reads what its own group has by then.
            ("?s :r ?n OPTIONAL { BIND(COALESCE(?s, :t) AS ?b) ?s :w ?a }", &["2 t x z", "5 t 3 x"]),
            ("?s :r ?n OPTIONAL { ?s :w ?a BIND(COALESCE(?s, :t) AS ?b) }", &["2 z x z", "5 x 3 x"]),
            ("?s :r ?n { SELECT ?s ?b { BIND(COALESCE(?s, :t) AS ?b) ?s :w ?a } }", &["- t 3 x", "- t x z"]),
        ],
    );
}
