//! A bound on what a query holds in memory: this binary's allocator counts
//! it ([`beakgraph::memory`]), and a query past its bound stops, whichever
//! part of the engine took it and on however many threads.
#![cfg(feature = "endpoint")]

use std::io::{Read, Write};
use std::path::PathBuf;

use beakgraph::BeakGraph;
use beakgraph::endpoint::{Config, Endpoint};
use beakgraph::memory::Metered;
use beakgraph::sparql::{Cancellation, QueryOptions, QueryResultsFormat};

#[global_allocator]
static ALLOCATOR: Metered<std::alloc::System> = Metered(std::alloc::System);

const MB: u64 = 1 << 20;

fn testdata(path: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../testdata").join(path)
}

/// The length of the answer of `query`, or why there is none, and whether that was its memory.
fn answer(bg: &BeakGraph, query: &str, format: QueryResultsFormat, most: u64, one_thread: bool) -> (Result<usize, String>, bool) {
    let switch = Cancellation::new().with_memory(most);
    let mut options = QueryOptions::default();
    options.one_thread = one_thread;
    options.cancellation = Some(switch.clone());
    let query = bg.parse_query(&format!("PREFIX p: <http://example.org/prop/> {query}")).unwrap();
    let mut out = Vec::new();
    let answered = bg.evaluate_then(&query, &options, Some(format), |a| a?.write(format, &mut out).map(drop));
    (answered.map(|()| out.len()).map_err(|e| e.to_string()), switch.is_over_memory())
}

/// Each way a query holds more and more is stopped, and the store answers on.
#[test]
fn a_query_past_its_memory_stops() {
    let bg = BeakGraph::open(testdata("gen/gen.h5")).unwrap();
    let product = "?a p:link0 ?b . ?c p:link0 ?d . ?e p:link0 ?f";
    let doubled: String = (0..27).map(|i| format!("BIND(CONCAT(?v{i}, ?v{i}) AS ?v{}) ", i + 1)).collect();
    for query in [
        format!("SELECT * {{ {product} }} ORDER BY ?f ?a"),
        format!("SELECT DISTINCT ?a ?c ?e {{ {product} }}"),
        format!("SELECT ?k (COUNT(*) AS ?n) {{ {product} BIND(CONCAT(STR(?a), STR(?c), STR(?e)) AS ?k) }} GROUP BY ?k"),
        format!("SELECT ?a ?c ?e (COUNT(*) AS ?n) {{ {product} }} GROUP BY ?a ?c ?e"),
        format!("SELECT (STRLEN(GROUP_CONCAT(STR(?a))) AS ?n) {{ {product} }}"),
        format!("SELECT (COUNT(*) AS ?n) {{ ?x p:link0 ?y {{ SELECT * {{ {product} }} ORDER BY ?f }} }}"),
        format!("SELECT (STRLEN(?v27) AS ?n) {{ BIND('xx' AS ?v0) {doubled} }}"),
        format!("CONSTRUCT {{ ?a p:x ?c, ?e }} WHERE {{ {product} }}"),
    ] {
        for (format, one_thread) in [(QueryResultsFormat::Json, false), (QueryResultsFormat::Csv, true)] {
            let began = std::time::Instant::now();
            let (stopped, over) = answer(&bg, &query, format, 24 * MB, one_thread);
            assert!(stopped.is_err() && over, "{query:.120}: {stopped:?}");
            assert!(began.elapsed().as_secs() < 60, "{query:.120}: {:?}", began.elapsed());
        }
    }
    assert_eq!(answer(&bg, "SELECT (COUNT(*) AS ?n) { ?s p:link0 ?o }", QueryResultsFormat::Csv, 24 * MB, false), (Ok(8), false));
}

/// A query that goes through much and holds little is not stopped: what it
/// gives back is counted as given back, on whatever thread, and what the store
/// keeps for the next query is not its own.
#[test]
fn a_query_that_holds_little_goes_through_much() {
    for name in ["gen/gen.h5", "gen/gen.zarr"].map(testdata).iter().filter(|p| p.exists()) {
        for (query, format) in [
            ("SELECT * { ?s ?p ?o }", QueryResultsFormat::Json),
            ("SELECT * { ?s ?p ?o . ?o ?q ?r }", QueryResultsFormat::Csv),
            (
                "SELECT (SUM(STRLEN(CONCAT(STR(?a), STR(?c)))) AS ?n) { ?a p:link0 ?b . ?c p:link0 ?d . ?a p:name1 ?m }",
                QueryResultsFormat::Json,
            ),
            ("SELECT (COUNT(*) AS ?n) { ?a p:link0 ?b . ?c p:link0 ?d BIND(CONCAT(STR(?a), STR(?c)) AS ?e) }", QueryResultsFormat::Tsv),
        ] {
            // Opened again, its caches empty: what they take in is what it made.
            let bg = BeakGraph::open(name).unwrap();
            for one_thread in [false, true] {
                let (answered, over) = answer(&bg, query, format, 24 * MB, one_thread);
                let free = answer(&bg, query, format, u64::MAX, one_thread);
                assert!(answered.is_ok() && !over && free == (answered.clone(), false), "{query}: {answered:?}, {free:?}");
            }
        }
    }
}

/// The endpoint answers 503 for a query past its memory, says how to allow
/// more, and answers the next; for a graph answer's writing and framing too.
#[test]
fn an_endpoint_stops_a_query_past_its_memory() {
    let mut config = Config::new(testdata("gen/gen.h5"));
    config.bind = std::net::IpAddr::from([127, 0, 0, 1]);
    config.port = 0;
    config.memory_bytes = 48 * MB;
    config.cache_bytes = 0;
    let endpoint = Endpoint::start(config).unwrap();
    let port = endpoint.addr().port();
    let ask = |query: &str, accept: &str| {
        let mut stream = std::net::TcpStream::connect(("127.0.0.1", port)).unwrap();
        let query = format!("PREFIX p: <http://example.org/prop/> {query}");
        write!(
            stream,
            "POST /rdf HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\nAccept: {accept}, text/plain;q=0.1\r\n\
             Content-Type: application/sparql-query\r\nContent-Length: {}\r\n\r\n{query}",
            query.len()
        )
        .unwrap();
        let mut answer = Vec::new();
        stream.read_to_end(&mut answer).unwrap();
        String::from_utf8_lossy(&answer).into_owned()
    };
    let product = "?a p:link0 ?b . ?c p:link0 ?d . ?e p:link0 ?f";
    for _ in 0..3 {
        let answer = ask(&format!("SELECT * {{ {product} }} ORDER BY ?f ?a"), "text/csv");
        assert!(answer.starts_with("HTTP/1.1 503 ") && answer.contains("it held more than 48 MB of memory"), "{answer}");
        assert!(answer.contains("-memoryMB"), "{answer}");
        assert!(ask("SELECT (COUNT(*) AS ?n) { ?s p:link0 ?o }", "text/csv").ends_with("\r\n\r\nn\r\n344\r\n"));
    }
    // Its triples fit, and what is made of them to write them does not.
    let graph = "CONSTRUCT { ?a p:x ?c } WHERE { ?a p:link0 ?b . ?c p:link0 ?d } LIMIT 60000";
    for accept in ["application/ld+json", "application/rdf+xml", "application/ld+json;profile=user-profile"] {
        let answer = ask(graph, accept);
        assert!(answer.starts_with("HTTP/1.1 503 "), "{accept}: {answer:.400}");
        // To frame an answer it is asked for as JSON-LD alone, and an error then has no text.
        assert!(answer.contains("it held more than 48 MB of memory") || accept.contains("profile"), "{accept}: {answer:.400}");
    }
    assert!(ask(graph, "text/turtle").starts_with("HTTP/1.1 200 "));
    endpoint.stop();
}
