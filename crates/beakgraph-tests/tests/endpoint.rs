//! The endpoint (`-endpoint`) over HTTP: one store at `/rdf`, and a
//! directory as Linked Web Storage, asked by a plain HTTP client here.
//!
//! With `BEAKGRAPH_REF_JAR` set to the reference's jar (and `java` on the
//! path), the reference's endpoint serves a copy of the same directory and
//! the two are held to the same answers - statuses, media types, entity
//! tags, listings - and the reference's reader opens stores over HTTP from
//! ours (`testdata/java/RemoteOpen.java`).
#![cfg(feature = "endpoint")]

use std::io::{Read, Write};
use std::net::TcpStream;
use std::path::{Path, PathBuf};
use std::time::Duration;

use beakgraph::BeakGraph;
use beakgraph::endpoint::{Config, Endpoint, meta};
use serde_json::Value;

fn testdata(path: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../testdata").join(path)
}

fn scratch(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join("beakgraph-tests").join(format!("endpoint-{}", std::process::id())).join(name);
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// A response as a client reads it: a chunked body put together, an aborted one marked.
struct Answer {
    status: u16,
    headers: Vec<(String, String)>,
    body: Vec<u8>,
    complete: bool,
}

impl Answer {
    fn header(&self, name: &str) -> Option<&str> {
        self.headers.iter().find(|(n, _)| n.eq_ignore_ascii_case(name)).map(|(_, v)| v.as_str())
    }

    fn headers(&self, name: &str) -> Vec<&str> {
        self.headers.iter().filter(|(n, _)| n.eq_ignore_ascii_case(name)).map(|(_, v)| v.as_str()).collect()
    }

    fn text(&self) -> String {
        String::from_utf8_lossy(&self.body).into_owned()
    }

    fn json(&self) -> Value {
        serde_json::from_slice(&self.body).unwrap_or_else(|e| panic!("not JSON ({e}): {}", self.text()))
    }
}

fn request(port: u16, method: &str, path: &str, headers: &[(&str, &str)], body: &[u8]) -> Answer {
    let mut s = TcpStream::connect(("127.0.0.1", port)).unwrap();
    s.set_read_timeout(Some(Duration::from_secs(60))).unwrap();
    let mut head = format!("{method} {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\n");
    if !body.is_empty() || method == "POST" || method == "PUT" {
        head.push_str(&format!("Content-Length: {}\r\n", body.len()));
    }
    for (k, v) in headers {
        head.push_str(&format!("{k}: {v}\r\n"));
    }
    head.push_str("\r\n");
    s.write_all(head.as_bytes()).unwrap();
    s.write_all(body).unwrap();
    let mut raw = Vec::new();
    let _ = s.read_to_end(&mut raw);
    let split = raw.windows(4).position(|w| w == b"\r\n\r\n").expect("a response head");
    let head = String::from_utf8_lossy(&raw[..split]).into_owned();
    let mut lines = head.split("\r\n");
    let status: u16 = lines.next().unwrap().split(' ').nth(1).unwrap().parse().unwrap();
    let headers: Vec<(String, String)> =
        lines.filter_map(|l| l.split_once(':')).map(|(k, v)| (k.trim().to_owned(), v.trim().to_owned())).collect();
    let mut rest = raw[split + 4..].to_vec();
    let mut complete = true;
    let chunked = headers.iter().any(|(k, v)| k.eq_ignore_ascii_case("Transfer-Encoding") && v == "chunked");
    if chunked && method != "HEAD" {
        let mut body = Vec::new();
        complete = false;
        while let Some(eol) = rest.windows(2).position(|w| w == b"\r\n") {
            let size = usize::from_str_radix(String::from_utf8_lossy(&rest[..eol]).trim(), 16).unwrap();
            if size == 0 {
                complete = true;
                break;
            }
            if rest.len() < eol + 2 + size + 2 {
                break;
            }
            body.extend_from_slice(&rest[eol + 2..eol + 2 + size]);
            rest = rest[eol + 2 + size + 2..].to_vec();
        }
        rest = body;
    }
    Answer { status, headers, body: rest, complete }
}

fn get(port: u16, path: &str, accept: &str) -> Answer {
    request(port, "GET", path, &[("Accept", accept)], b"")
}

fn q(text: &str) -> String {
    let mut out = String::new();
    for b in text.bytes() {
        if b.is_ascii_alphanumeric() || b"-_.~".contains(&b) {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

/// The value of `var` in the first row of a JSON answer.
fn first(answer: &Answer, var: &str) -> String {
    let json = answer.json();
    json["results"]["bindings"][0][var]["value"].as_str().unwrap_or_else(|| panic!("no ?{var} in {json}")).to_owned()
}

fn start(config: Config) -> (Endpoint, u16) {
    let endpoint = Endpoint::start(config).unwrap();
    let port = endpoint.addr().port();
    (endpoint, port)
}

fn config(path: &Path) -> Config {
    let mut c = Config::new(path);
    c.port = 0;
    c.refresh = Duration::ZERO;
    c
}

#[test]
fn one_store_answers_at_rdf() {
    let (endpoint, port) = start(config(&testdata("sparql/sq.h5")));
    let count = format!("/rdf?query={}", q("SELECT (COUNT(*) AS ?n) WHERE { ?s ?p ?o }"));
    let a = get(port, &count, "application/sparql-results+json");
    assert_eq!((a.status, a.header("Content-Type")), (200, Some("application/sparql-results+json")));
    assert_eq!(first(&a, "n"), "27");
    // Asked again, answered from what was kept.
    assert_eq!(a.header("X-BeakGraph-Cache"), Some("miss"));
    assert_eq!(get(port, &count, "application/sparql-results+json").header("X-BeakGraph-Cache"), Some("hit"));
    // Whatever its comments, spacing, keywords' case and variables' sigil: the query as parsed, as the reference keys it.
    let respelled = format!("/rdf?query={}", q("# again\nselect (count(*) as $n)\n  where {?s ?p ?o} # all"));
    assert_eq!(get(port, &respelled, "application/sparql-results+json").header("X-BeakGraph-Cache"), Some("hit"));
    // But not another query.
    let other = format!("/rdf?query={}", q("SELECT (COUNT(*) AS ?m) WHERE { ?s ?p ?o }"));
    assert_eq!(get(port, &other, "application/sparql-results+json").header("X-BeakGraph-Cache"), Some("miss"));
    // What may change from run to run is never kept.
    let now = format!("/rdf?query={}", q("SELECT (NOW() AS ?t) {}"));
    assert_eq!(get(port, &now, "application/sparql-results+json").header("X-BeakGraph-Cache"), Some("bypass"));
    // Without an Accept header naming JSON, CSV or TSV: XML.
    let a = get(port, &count, "text/html");
    assert_eq!(a.header("Content-Type"), Some("application/sparql-results+xml"));
    // POST, as a form and as a query.
    let body = format!("query={}", q("ASK { ?s ?p ?o }"));
    let a = request(
        port,
        "POST",
        "/rdf",
        &[("Content-Type", "application/x-www-form-urlencoded"), ("Accept", "application/json")],
        body.as_bytes(),
    );
    assert_eq!(a.json()["boolean"], Value::Bool(true));
    let a =
        request(port, "POST", "/rdf/query", &[("Content-Type", "application/sparql-query"), ("Accept", "text/csv")], b"ASK { ?s ?p ?o }");
    assert_eq!(a.text(), "_askResult\r\ntrue\r\n");
    // The protocol's dataset replaces the query's.
    let g1 = format!("/rdf?query={}&default-graph-uri={}", q("SELECT (COUNT(*) AS ?n) WHERE { ?s ?p ?o }"), q("http://ex/g1"));
    assert_eq!(first(&get(port, &g1, "application/json"), "n"), "3");
    // Graphs: N-Triples and Turtle stream; JSON-LD and RDF/XML cannot hold a triple term.
    let construct = format!("/rdf?query={}", q("CONSTRUCT { ?s ?p ?o } WHERE { ?s ?p ?o }"));
    let a = get(port, &construct, "application/n-triples");
    assert_eq!((a.status, a.text().lines().count()), (200, 27));
    assert_eq!(get(port, &construct, "text/turtle").header("Content-Type"), Some("text/turtle"));
    assert_eq!(get(port, &construct, "application/ld+json").status, 400);
    let plain = format!("/rdf?query={}", q("CONSTRUCT { ?s ?p ?o } WHERE { ?s ?p ?o FILTER(!isTriple(?o)) }"));
    let a = get(port, &plain, "application/ld+json");
    // The reference's JSON-LD: compacted, the nodes under @graph (no prefixes, no @context).
    assert_eq!((a.status, a.json()["@graph"].as_array().map(|n| !n.is_empty())), (200, Some(true)));
    // Jena's pretty RDF/XML: no XML declaration, rdf:RDF first.
    let a = get(port, &plain, "application/rdf+xml");
    assert!(a.status == 200 && a.text().starts_with("<rdf:RDF"), "{}", a.text());
    // Errors as the reference's container writes them.
    let a = get(port, "/rdf", "text/html");
    assert_eq!((a.status, a.header("Content-Type")), (400, Some("text/html;charset=utf-8")));
    assert!(a.text().contains("<title>Error 400 No SPARQL query provided</title>"), "{}", a.text());
    let a = get(port, &format!("/rdf?query={}", q("SELEKT")), "text/plain");
    assert!(a.status == 400 && a.text().starts_with("HTTP ERROR 400 Query parse error"), "{}", a.text());
    assert_eq!(get(port, "/rdf", "application/sparql-results+json").body.len(), 0);
    // A HEAD has the headers and no body.
    let a = request(port, "HEAD", &count, &[("Accept", "application/json")], b"");
    assert_eq!((a.status, a.body.len()), (200, 0));
    // The storage is empty in this mode; the query page is there.
    let a = get(port, "/description", "*/*");
    assert_eq!((a.status, a.header("Content-Type")), (404, Some("application/problem+json")));
    assert_eq!(a.json()["detail"], "No storage is served here");
    let a = request(port, "PUT", "/x", &[], b"");
    assert_eq!((a.status, a.header("Allow")), (405, Some("GET, HEAD, OPTIONS")));
    assert_eq!(get(port, "/sparql", "*/*").header("Location"), Some("/sparql/"));
    // The page is the reference's YASGUI, its files beside it.
    let page = get(port, "/sparql/", "*/*");
    assert_eq!(page.header("Content-Type"), Some("text/html;charset=utf-8"));
    assert!(page.text().contains("<script src=\"yasgui.min.js\"></script>"), "{}", page.text());
    for (file, media_type) in [("yasgui.min.js", "application/javascript"), ("yasgui.min.css", "text/css"), ("beakgraph.png", "image/png")]
    {
        let a = get(port, &format!("/sparql/{file}"), "*/*");
        assert_eq!((a.status, a.header("Content-Type")), (200, Some(media_type)), "{file}");
        assert_eq!(a.body, std::fs::read(format!("{}/../beakgraph/assets/sparql/{file}", env!("CARGO_MANIFEST_DIR"))).unwrap(), "{file}");
    }
    assert!(get(port, "/sparql/yasgui.min.js.LICENSE.txt", "*/*").text().contains("jQuery JavaScript Library"));
    assert_eq!(get(port, "/sparql/../rdf", "*/*").status, 404);
    endpoint.stop();
}

/// `Accept: application/ld+json;profile=user-profile`: a `CONSTRUCT` or
/// `DESCRIBE` answered as JSON-LD framed as the reference frames it - the
/// reference endpoint's answers, byte for byte (`testdata/sparql/frame`) - by
/// GET, by a form, by a query POSTed as itself; a `SELECT` answered as asked
/// without the profile, a query to something else than SPARQL not framed.
#[test]
fn the_user_profile_frames_graph_answers() {
    let profile = "application/ld+json;profile=user-profile";
    for (store, queries, prefix) in [("fc.h5", "frame.rq", ""), ("halcyon.h5", "halcyon.rq", "h")] {
        let (endpoint, port) = start(config(&testdata(&format!("sparql/frame/{store}"))));
        let text = std::fs::read_to_string(testdata(&format!("sparql/frame/{queries}"))).unwrap().replace("\r\n", "\n");
        for (i, query) in text.split("\n----\n").filter(|q| !q.trim().is_empty()).enumerate() {
            let name = format!("{prefix}{:02}", i + 1);
            let expected = std::fs::read(testdata(&format!("sparql/frame/{name}.jsonld"))).unwrap();
            let by_get = get(port, &format!("/rdf/query?query={}", q(query)), profile);
            assert_eq!((by_get.status, by_get.header("Content-Type")), (200, Some("application/ld+json")), "{name}");
            assert!(by_get.body == expected, "{name}.jsonld by GET:\n{}", by_get.text());
            let form = format!("query={}", q(query));
            let by_form = request(
                port,
                "POST",
                "/rdf",
                &[("Accept", profile), ("Content-Type", "application/x-www-form-urlencoded")],
                form.as_bytes(),
            );
            assert!(by_form.body == expected, "{name}.jsonld by a form:\n{}", by_form.text());
            let direct =
                request(port, "POST", "/rdf/query", &[("Accept", profile), ("Content-Type", "application/sparql-query")], query.as_bytes());
            assert!(direct.body == expected, "{name}.jsonld POSTed:\n{}", direct.text());
            // The plain answer is not framed.
            let plain = get(port, &format!("/rdf/query?query={}", q(query)), "application/ld+json");
            let input = std::fs::read(testdata(&format!("sparql/frame/{name}.input.jsonld"))).unwrap();
            if name != "09" {
                assert!(plain.body == input, "{name}.input.jsonld:\n{}", plain.text());
            }
        }
        let select = get(port, &format!("/rdf/query?query={}", q("SELECT * { ?s ?p ?o } LIMIT 1")), profile);
        assert_eq!(select.header("Content-Type"), Some("application/sparql-results+json"), "as the reference answers it");
        endpoint.stop();
    }
}

#[test]
fn relative_iris_are_resolved_against_the_url_served() {
    let (endpoint, port) = start(config(&testdata("export/quads.h5")));
    let base = format!("http://127.0.0.1:{port}/rdf");
    let a = get(port, &format!("/rdf?query={}", q("SELECT ?o WHERE { <> ?p ?o }")), "application/json");
    assert_eq!(first(&a, "o"), format!("http://127.0.0.1:{port}/sib.png"));
    // The query's own relative IRIs and absolute ones name the same terms.
    let a = get(port, &format!("/rdf?query={}", q(&format!("ASK {{ <{base}> ?p <sib.png> }}"))), "application/json");
    assert_eq!(a.json()["boolean"], Value::Bool(true));
    // A fixed base wins over the request's.
    endpoint.stop();
    let mut c = config(&testdata("export/quads.h5"));
    c.base = Some("https://data.example.org/".into());
    let (endpoint, port) = start(c);
    let a = get(port, &format!("/rdf?query={}", q("SELECT ?o WHERE { <> ?p ?o }")), "application/json");
    assert_eq!(first(&a, "o"), "https://data.example.org/sib.png");
    endpoint.stop();
}

/// Every IRI of an answer begins with what the client, or its proxy, calls the
/// server: where that is no host it is their mistake, and no failure of the server.
#[test]
fn what_names_the_server_wrongly_is_a_bad_request() {
    let path = format!("/rdf?query={}", q("SELECT ?o WHERE { <> ?p ?o }"));
    let asked = |port: u16, headers: &[(&str, &str)]| {
        let accept = ("Accept", "application/sparql-results+json");
        request(port, "GET", &path, &[&[accept], headers].concat(), b"")
    };
    let wrong: [&[(&str, &str)]; 6] = [
        &[("X-Forwarded-Host", "a b<>")],
        &[("X-Forwarded-Proto", "a b")],
        &[("X-Forwarded-Port", "x")],
        &[("Forwarded", "host=\"u@h\"")],
        &[("Forwarded", "for=1.2.3.4;proto=\"<\"")],
        // The second of two.
        &[("Host", "h")],
    ];
    let (endpoint, port) = start(config(&testdata("export/quads.h5")));
    for headers in wrong {
        let a = asked(port, headers);
        assert_eq!(a.status, 400, "{headers:?}: {}", a.text());
    }
    let a = asked(port, &[("X-Forwarded-Host", "data.example.org"), ("X-Forwarded-Proto", "https")]);
    assert_eq!(first(&a, "o"), "https://data.example.org/sib.png");
    endpoint.stop();
    // With a base of its own what a proxy says is not asked.
    let mut c = config(&testdata("export/quads.h5"));
    c.base = Some("https://data.example.org/".into());
    let (endpoint, port) = start(c);
    for headers in &wrong[..5] {
        assert_eq!(asked(port, headers).status, 200, "{headers:?}");
    }
    endpoint.stop();
}

#[test]
fn a_slow_query_is_stopped_and_a_large_answer_streams() {
    let mut c = config(&testdata("sparql/sq.h5"));
    c.timeout = Duration::from_secs(1);
    let (endpoint, port) = start(c);
    let slow = q("SELECT (COUNT(*) AS ?n) { ?a ?b ?c . ?d ?e ?f . ?g ?h ?i . ?j ?k ?l . ?m ?n2 ?o . ?p ?q ?r }");
    let started = std::time::Instant::now();
    let a = get(port, &format!("/rdf?query={slow}"), "text/plain");
    assert_eq!(a.status, 503, "{}", a.text());
    assert!(a.text().contains("Query timed out after 1s"), "{}", a.text());
    assert!(started.elapsed() < Duration::from_secs(10));
    // 19,683 rows: past what is held back, so they stream in chunks.
    let a = get(port, &format!("/rdf?query={}", q("SELECT * { ?a ?b ?c . ?d ?e ?f . ?g ?h ?i }")), "text/tab-separated-values");
    assert_eq!(a.header("Transfer-Encoding"), Some("chunked"));
    assert!(a.complete);
    assert_eq!(a.text().lines().count(), 19_683 + 1);
    // A time limit met mid-stream ends the connection: the client sees no end to the body.
    let a = get(port, &format!("/rdf?query={}", q("SELECT * { ?a ?b ?c . ?d ?e ?f . ?g ?h ?i . ?j ?k ?l . ?m ?n ?o }")), "text/csv");
    assert_eq!(a.status, 200);
    assert!(!a.complete);
    endpoint.stop();
}

/// The queries that computed on past the time limit, and filled memory, are
/// stopped at a store and at a directory's metadata.
#[test]
fn a_query_that_computes_is_stopped_at_a_store_and_at_the_metadata() {
    let dir = scratch("computes");
    std::fs::copy(testdata("sparql/sq.h5"), dir.join("sq.h5")).unwrap();
    let mut c = config(&dir);
    c.timeout = Duration::from_secs(1);
    let (endpoint, port) = start(c);
    let undefined: String = (0..6).map(|i| format!("VALUES ?v{i} {{ {} }} ", "UNDEF ".repeat(300))).collect();
    let doubled: String = (0..40).map(|i| format!("BIND(CONCAT(?v{i}, ?v{i}) AS ?v{}) ", i + 1)).collect();
    let replaced = format!("BIND(REPLACE('{}', 'x', '{}') AS ?r)", "x".repeat(30_000), "y".repeat(30_000));
    let queries = [
        format!("SELECT (COUNT(*) AS ?n) {{ {undefined} }}"),
        format!("SELECT (STRLEN(?v40) AS ?n) {{ BIND('xx' AS ?v0) {doubled} }}"),
        format!("SELECT (STRLEN(?r) AS ?n) {{ {replaced} }}"),
    ];
    for path in ["/sq.h5", "/rdf/query"] {
        for query in &queries {
            let began = std::time::Instant::now();
            let a = request(port, "POST", path, &[("Content-Type", "application/sparql-query")], query.as_bytes());
            let too_long = a.status == 400 && a.text().contains("more than the 268435456 a term may take");
            assert!(a.status == 503 || (too_long && !query.contains("UNDEF")), "{path} {query:.60}: {} {}", a.status, a.text());
            assert!(began.elapsed() < Duration::from_secs(15), "{path} {query:.60}: {:?}", began.elapsed());
        }
        let count = q("SELECT (REPLACE(CONCAT('a', STR(COUNT(*))), '[0-9]+', '-') AS ?n) { ?s ?p ?o }");
        let a = get(port, &format!("{path}?query={count}"), "application/sparql-results+json");
        assert_eq!((a.status, first(&a, "n").as_str()), (200, "a-"), "{path}");
    }
    endpoint.stop();
}

/// A query too deep for the stack of the thread that answers it is refused,
/// 400, at a store and at a directory's metadata, and the server goes on:
/// each of these ended it, every client's requests with it.
#[test]
fn a_query_nested_deep_is_refused_and_the_server_lives() {
    let dir = scratch("deep");
    std::fs::copy(testdata("sparql/sq.h5"), dir.join("sq.h5")).unwrap();
    let (endpoint, port) = start(config(&dir));
    let nest = |open: &str, within: &str, close: &str| format!("{}{within}{}", open.repeat(20_000), close.repeat(20_000));
    let deep = [
        format!("SELECT * {{ ?s ?p ?o FILTER{} }}", nest("(", "1", ")")),
        format!("SELECT * {{ {} }}", nest("{", "?s ?p ?o", "}")),
        format!("SELECT * {{ {} }}", nest("OPTIONAL {", "?s ?p ?o", "}")),
        format!("SELECT * {{ ?s ?p {} }}", nest("[ ?p ", "?o", "]")),
        format!("SELECT * {{ ?s {} ?o }}", nest("(", "<urn:p>", ")")),
        format!("SELECT * {{ ?s ?p ?o FILTER({} 1) }}", "!".repeat(100_000)),
        format!("SELECT * {{ ?s ?p ?o {} }}", "OPTIONAL { ?s ?p ?o } ".repeat(20_000)),
        format!("SELECT * {{ {} }}", vec!["{ ?s ?p ?o }"; 20_000].join("UNION")),
        format!("SELECT * {{ {} }}", "?s ?p ?o . ".repeat(20_000)),
        "(".repeat(1_000_000),
    ];
    for path in ["/sq.h5", "/rdf/query"] {
        let count = q("SELECT (COUNT(*) AS ?n) { ?s ?p ?o }");
        for query in &deep {
            let a = request(port, "POST", path, &[("Content-Type", "application/sparql-query")], query.as_bytes());
            assert_eq!(a.status, 400, "{path}: {}", query.chars().take(80).collect::<String>());
            assert!(a.text().contains("too deep") || query.starts_with('('), "{path}: {}", a.text());
        }
        assert_eq!(get(port, &format!("{path}?query={count}"), "application/sparql-results+json").status, 200, "{path}");
        // As deep as programs write them: let through.
        let union = format!("SELECT * {{ {} }}", vec!["{ ?s ?p ?o }"; 300].join("UNION"));
        let a = request(port, "POST", path, &[("Content-Type", "application/sparql-query"), ("Accept", "text/csv")], union.as_bytes());
        assert_eq!(a.status, 200, "{path}: {}", a.text().chars().take(200).collect::<String>());
    }
    endpoint.stop();
}

/// A graph answer that nests - a chain of blank nodes, each written within the
/// one before - is written whole, however long: as RDF/XML a chain of 1,000
/// ended the process, and framed one of some thousands. What would nest too
/// deep to be framed is a 500.
#[test]
fn a_long_chain_of_blank_nodes_is_written_and_the_server_lives() {
    let dir = scratch("chains");
    let chain = |n: usize| {
        let links: String = (0..n).map(|i| format!("_:c{n}_{i} :p _:c{n}_{} .\n", i + 1)).collect();
        format!(":c{n} {{ :root a geo:FeatureCollection ; :p _:c{n}_0 .\n{links}_:c{n}_{n} :p \"end\" . }}\n")
    };
    let source =
        format!("@prefix : <http://e/> . @prefix geo: <http://www.opengis.net/ont/geosparql#> .\n{}{}", chain(1_000), chain(20_000));
    std::fs::write(dir.join("a.trig"), source).unwrap();
    let options = beakgraph::convert::BuildOptions::default();
    beakgraph::convert::convert_with(&[&dir.join("a.trig")], None, &dir.join("a.h5"), None, &options).unwrap();
    let (endpoint, port) = start(config(&dir.join("a.h5")));
    let framed = "application/ld+json;profile=user-profile";
    for (n, accept, status) in [
        (1_000, "application/rdf+xml", 200),
        (20_000, "application/rdf+xml", 200),
        (20_000, "application/ld+json", 200),
        (1_000, framed, 200),
        (20_000, framed, 500),
    ] {
        let query = q(&format!("CONSTRUCT {{ ?s ?p ?o }} WHERE {{ GRAPH <http://e/c{n}> {{ ?s ?p ?o }} }}"));
        let a = get(port, &format!("/rdf?query={query}"), accept);
        assert_eq!(a.status, status, "{n} {accept}: {:.300}", a.text());
        if status == 200 {
            let of = if accept == "application/rdf+xml" { "p>" } else { "http://e/p\"" };
            let least = if accept == framed { n } else { n + 1 };
            assert!(a.complete && a.text().matches(of).count() >= least && a.text().contains("end"), "{n} {accept}: {:.300}", a.text());
        }
    }
    let a = get(port, &format!("/rdf?query={}", q("ASK { GRAPH ?g { ?s ?p 'end' } }")), "application/json");
    assert_eq!(a.json()["boolean"], Value::Bool(true));
    endpoint.stop();
}

/// The time limit is the request's: what opening the store and reading the
/// query take is of it.
#[test]
fn the_time_limit_counts_from_the_request() {
    let dir = scratch("counts-from");
    std::fs::copy(testdata("sparql/sq.h5"), dir.join("sq.h5")).unwrap();
    for (served, asked) in [(dir.join("sq.h5"), "/rdf"), (dir.clone(), "/sq.h5"), (dir.clone(), "/rdf")] {
        let mut c = config(&served);
        // Past when the store is open, whatever the machine.
        c.timeout = Duration::from_nanos(1);
        let (endpoint, port) = start(c);
        for _ in 0..5 {
            let a = get(port, &format!("{asked}?query={}", q("ASK {}")), "application/json");
            assert!(a.status == 503 && a.text().contains("Query timed out"), "{asked}: {}: {}", a.status, a.text());
        }
        endpoint.stop();
    }
}

/// An endpoint that is dropped, not stopped, scans its directory no more.
#[test]
fn a_dropped_endpoint_leaves_its_directory_alone() {
    let dir = scratch("dropped");
    std::fs::write(dir.join("a.txt"), "a").unwrap();
    let cached = || std::fs::read(dir.join("beakgraph.ttl.gz")).unwrap();
    let mut c = config(&dir);
    c.refresh = Duration::from_millis(200);
    let (endpoint, _) = start(c);
    let before = cached();
    // It scans while it runs.
    std::fs::write(dir.join("b.txt"), "b").unwrap();
    let asked = std::time::Instant::now();
    while cached() == before {
        assert!(asked.elapsed() < Duration::from_secs(20), "no scan");
        std::thread::sleep(Duration::from_millis(50));
    }
    drop(endpoint);
    std::thread::sleep(Duration::from_millis(500));
    let before = cached();
    std::fs::write(dir.join("c.txt"), "c").unwrap();
    std::thread::sleep(Duration::from_secs(1));
    assert!(cached() == before, "scanned after it was dropped");
}

/// A limit on memory that nothing counts is an error, not a limit that is none.
#[test]
fn a_memory_limit_without_an_allocator_that_counts_is_refused() {
    assert!(!beakgraph::memory::is_metered());
    let mut c = config(&testdata("sparql/sq.h5"));
    c.memory_bytes = 1 << 30;
    let why = Endpoint::start(c).err().expect("it does not start").to_string();
    assert!(why.contains("beakgraph::memory::Metered"), "{why}");
}

/// Requests whose handling panics are answered 500 and give their
/// connection's place back, more of them than are served at once.
#[test]
fn a_handler_that_panics_gives_its_connection_back() {
    use beakgraph::endpoint::http::{Exchange, Handler, Request, Response, Server};
    struct Panics;
    impl Handler for Panics {
        fn handle(&self, req: &Request, ex: &mut Exchange<'_>) -> std::io::Result<()> {
            match req.path.as_str() {
                "/before" => panic!("before anything is sent"),
                "/during" => {
                    let mut stream = ex.stream(200, &[]).unwrap();
                    stream.write_all(b"begun").unwrap();
                    stream.flush().unwrap();
                    panic!("in the middle of the body");
                }
                _ => ex.send(Response::new(200)),
            }
        }
    }
    // Told once, not twelve hundred times.
    let told = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        if !std::thread::current().name().is_some_and(|n| n == "http-conn") {
            told(info);
        }
    }));
    let server = Server::start("127.0.0.1:0".parse().unwrap(), std::sync::Arc::new(Panics)).unwrap();
    let port = server.addr().port();
    for _ in 0..600 {
        assert_eq!(get(port, "/before", "*/*").status, 500);
        let a = get(port, "/during", "*/*");
        assert!(a.status == 200 && !a.complete, "a body cut short is not a whole one");
    }
    assert_eq!(get(port, "/", "*/*").status, 200);
}

/// An `Accept` header whose weights are no numbers is answered as one without them.
#[test]
fn weights_that_are_not_numbers_are_as_none() {
    let (endpoint, port) = start(config(&testdata("sparql/sq.h5")));
    let ranges: Vec<String> = (0..300).map(|i| format!("a/b{i};q={}", ["NaN", "0.5", "1", "inf", "-nan", "0.1"][i % 6])).collect();
    for (accept, page) in
        [(format!("{}, text/plain;q=NaN", ranges.join(",")), "text/plain"), (format!("{}, text/html;q=NaN", ranges.join(",")), "text/html")]
    {
        let a = get(port, "/rdf?query=nonsense", &accept);
        assert_eq!(a.status, 400);
        assert!(a.header("Content-Type").is_some_and(|t| t.starts_with(page)), "{:?}", a.header("Content-Type"));
    }
    endpoint.stop();
}

/// A file is listed and served by the bytes of its name, UTF-8 or not, the
/// store and the directory too, and two that read alike are two.
#[cfg(target_os = "linux")]
#[test]
fn names_that_are_not_utf8() {
    use std::ffi::OsStr;
    use std::os::unix::ffi::OsStrExt;
    // Where the disk keeps such names: a Windows disk under WSL has another for each.
    let named = format!("beakgraph-names-{}", std::process::id());
    let places = [std::env::temp_dir(), PathBuf::from("/dev/shm")].map(|d| d.join(&named));
    let keeps = |dir: &PathBuf| {
        let name = OsStr::from_bytes(b"d\xe9");
        let kept =
            std::fs::create_dir_all(dir.join(name)).is_ok() && std::fs::read_dir(dir).unwrap().any(|e| e.unwrap().file_name() == name);
        if !kept {
            let _ = std::fs::remove_dir_all(dir);
        }
        kept
    };
    let Some(dir) = places.into_iter().find(keeps) else {
        eprintln!("skipped: no disk here keeps names that are not UTF-8");
        return;
    };
    let at = |name: &[u8]| dir.join(OsStr::from_bytes(name));
    let files: [(&[u8], &str); 5] = [
        (b"a\xff.txt", "a%FF.txt"),
        (b"a\xfe.txt", "a%FE.txt"),
        ("a\u{fffd}.txt".as_bytes(), "a%EF%BF%BD.txt"),
        (b"d\xe9/x.txt", "d%E9/x.txt"),
        (b"\xe9.h5", "%E9.h5"),
    ];
    for (name, _) in &files[..4] {
        std::fs::write(at(name), name).unwrap();
    }
    std::fs::copy(testdata("sparql/sq.h5"), at(files[4].0)).unwrap();
    // As it is started, and as it finds the directory described from before.
    for _ in 0..2 {
        let (endpoint, port) = start(config(&dir));
        let base = format!("http://127.0.0.1:{port}/");
        let listed = |path: &str| -> Vec<String> {
            let listing = get(port, path, "application/lws+json").json();
            listing["items"].as_array().unwrap().iter().map(|i| i["id"].as_str().unwrap().to_owned()).collect()
        };
        let mut found = [listed("/"), listed("/d%E9")].concat();
        let mut expected: Vec<String> = files.iter().map(|(_, href)| format!("{base}{href}")).chain([format!("{base}d%E9")]).collect();
        found.sort();
        expected.sort();
        assert_eq!(found, expected);
        for (name, href) in &files[..4] {
            let a = get(port, &format!("/{href}"), "*/*");
            assert_eq!((a.status, &a.body[..]), (200, *name), "{href}");
            assert!(get(port, &format!("/{href}.meta"), "*/*").text().contains(&format!("{base}{href}")), "{href}");
        }
        assert!(get(port, "/d%E9", "text/html").text().contains("<a href=\"/d%E9/x.txt\">/d\u{fffd}/x.txt</a>"));
        let a = get(port, "/a%FF.txt?format=turtle", "*/*");
        assert!(a.status == 200 && a.text().contains(&format!("<{base}a%FF.txt>")), "{}", a.text());
        assert_eq!(get(port, "/a%FD.txt", "*/*").status, 404);
        // The store is asked by its own.
        let a = get(port, &format!("/%E9.h5?query={}", q("SELECT (COUNT(*) AS ?n) { ?s ?p ?o }")), "application/sparql-results+json");
        assert!(a.status == 200 && first(&a, "n").parse::<u64>().unwrap() > 0);
        endpoint.stop();
    }
    std::fs::remove_dir_all(&dir).unwrap();
}

/// A directory to serve: stores in every container, files, directories, and what is not published.
fn storage(name: &str) -> PathBuf {
    let dir = scratch(name);
    std::fs::copy(testdata("export/quads.h5"), dir.join("quads.h5")).unwrap();
    std::fs::copy(testdata("appendix_a/appendixA.zarr.zip"), dir.join("appendixA.zarr.zip")).unwrap();
    copy_dir(&testdata("appendix_a/appendixA.zarr"), &dir.join("appendixA.zarr"));
    std::fs::create_dir_all(dir.join("many")).unwrap();
    for i in 1..=7 {
        std::fs::write(dir.join(format!("many/f{i}.txt")), format!("{i}\n")).unwrap();
    }
    std::fs::write(dir.join("readme.txt"), "hello world\n").unwrap();
    std::fs::write(dir.join("my slides.pdf"), "%PDF").unwrap();
    std::fs::write(dir.join(".hidden"), "not published").unwrap();
    std::fs::write(dir.join("sparql"), "shadowed by the query page").unwrap();
    dir
}

fn copy_dir(from: &Path, to: &Path) {
    std::fs::create_dir_all(to).unwrap();
    for e in std::fs::read_dir(from).unwrap() {
        let e = e.unwrap();
        if e.file_type().unwrap().is_dir() {
            copy_dir(&e.path(), &to.join(e.file_name()));
        } else {
            std::fs::copy(e.path(), to.join(e.file_name())).unwrap();
        }
    }
}

#[test]
fn a_directory_is_linked_web_storage() {
    let dir = storage("lws");
    let (endpoint, port) = start(config(&dir));
    let base = format!("http://127.0.0.1:{port}/");
    // The metadata is cached in the directory, and says what the tree says.
    let cache = dir.join(meta::CACHE_FILE_NAME);
    assert_eq!(meta::read_cache(&cache).unwrap().signature(), meta::tree_signature(&dir));

    // The root: six members, five a page.
    let a = get(port, "/", "application/lws+json");
    assert_eq!((a.status, a.header("Content-Type")), (200, Some("application/lws+json")));
    let listing = a.json();
    assert_eq!(listing["totalItems"], 6);
    let ids: Vec<&str> = listing["items"].as_array().unwrap().iter().map(|i| i["id"].as_str().unwrap()).collect();
    assert_eq!(
        ids,
        [
            format!("{base}appendixA.zarr"),
            format!("{base}appendixA.zarr.zip"),
            format!("{base}many"),
            format!("{base}my%20slides.pdf"),
            format!("{base}quads.h5")
        ]
    );
    assert!(a.headers("Link").contains(&&*format!("<{base}?page=2>; rel=\"next\"")));
    assert_eq!(get(port, "/?page=2", "application/json").json()["items"][0]["id"], format!("{base}readme.txt"));
    assert_eq!(get(port, "/?page=3", "application/json").status, 404);
    // Pages whose first item's number is past 2^64: the second is 4 there, an item there is.
    for page in [i64::MAX as u64, (1 << 62) + 1, 3_689_348_814_741_910_325] {
        assert_eq!(get(port, &format!("/?page={page}"), "application/json").status, 404, "{page}");
    }
    // Revalidated, not sent again.
    let etag = a.header("ETag").unwrap().to_owned();
    assert_eq!(request(port, "GET", "/", &[("Accept", "application/lws+json"), ("If-None-Match", &etag)], b"").status, 304);
    // Other representations of a container.
    assert!(get(port, "/many", "text/html").text().contains("Page 1 of 2 (7 items)"));
    assert!(get(port, "/many", "text/turtle;profile=\"https://www.w3.org/ns/lws/v1\"").text().contains("lws:totalItems"));
    assert_eq!(get(port, "/many", "image/png").status, 406);
    // The storage description and the linksets.
    let a = get(port, "/description", "");
    assert_eq!((a.status, a.header("Content-Type")), (200, Some("application/lws+cid")));
    assert_eq!(a.json()["service"][1]["serviceEndpoint"], format!("{base}rdf"));
    assert_eq!(get(port, "/many.meta", "").json()["linkset"][0]["up"][0]["href"], base);

    // A file: its bytes, whole or a range.
    let a = get(port, "/readme.txt", "*/*");
    assert_eq!((a.status, a.text().as_str(), a.header("Accept-Ranges")), (200, "hello world\n", Some("bytes")));
    let a = request(port, "GET", "/readme.txt", &[("Range", "bytes=6-")], b"");
    assert_eq!((a.status, a.text().as_str(), a.header("Content-Range")), (206, "world\n", Some("bytes 6-11/12")));
    assert_eq!(request(port, "GET", "/readme.txt", &[("Range", "bytes=50-")], b"").status, 416);
    assert_eq!(get(port, "/my%20slides.pdf", "*/*").text(), "%PDF");
    // A Zarr store is its zarr.json, and its keys are served for a reader of it.
    let doc = std::fs::read(dir.join("appendixA.zarr/zarr.json")).unwrap();
    assert_eq!(get(port, "/appendixA.zarr", "*/*").body, doc);
    assert_eq!(get(port, "/appendixA.zarr/zarr.json", "*/*").body, doc);
    // Not published: hidden, shadowed, the cache.
    for path in ["/.hidden", "/beakgraph.ttl.gz", "/nothing"] {
        assert_eq!(get(port, path, "*/*").status, 404, "{path}");
    }

    // An HDF5 file is typed as IANA has it, served and listed.
    let hdf5 = "application/vnd.hdfgroup.hdf5";
    assert_eq!(request(port, "HEAD", "/quads.h5", &[("Accept", "*/*")], b"").header("Content-Type"), Some(hdf5));
    let quads = listing["items"].as_array().unwrap().iter().find(|i| i["id"] == format!("{base}quads.h5")).unwrap();
    assert_eq!(quads["format"], hdf5);

    // Every store answers SPARQL at its URL, in every container.
    let count = q("SELECT (COUNT(*) AS ?n) WHERE { GRAPH ?g { ?s ?p ?o } }");
    for store in ["quads.h5", "appendixA.zarr", "appendixA.zarr.zip"] {
        let bg = BeakGraph::open(dir.join(store)).unwrap();
        let local = bg.query("SELECT (COUNT(*) AS ?n) WHERE { GRAPH ?g { ?s ?p ?o } }").unwrap();
        let mut csv = Vec::new();
        beakgraph::sparql::write_results(local, beakgraph::sparql::QueryResultsFormat::Csv, &mut csv).unwrap();
        let expected = String::from_utf8(csv).unwrap().lines().nth(1).unwrap().to_owned();
        let a = get(port, &format!("/{store}?query={count}"), "application/json");
        assert_eq!(first(&a, "n"), expected, "{store}");
        assert_eq!(a.header("X-Content-Type-Options"), Some("nosniff"));
    }
    // Relative IRIs resolve against the store's own URL.
    let a = get(port, &format!("/quads.h5?query={}", q("SELECT ?o WHERE { <> ?p ?o }")), "application/json");
    assert_eq!(first(&a, "o"), format!("{base}sib.png"));
    let a = request(port, "POST", "/quads.h5", &[("Content-Type", "application/sparql-query"), ("Accept", "application/json")], b"ASK {}");
    assert_eq!(a.json()["boolean"], Value::Bool(true));
    // Nothing is written; a store takes a query, and nothing else.
    assert_eq!(request(port, "OPTIONS", "/quads.h5", &[], b"").header("Allow"), Some("GET, HEAD, OPTIONS, POST"));
    assert_eq!(request(port, "OPTIONS", "/readme.txt", &[], b"").header("Allow"), Some("GET, HEAD, OPTIONS"));
    assert_eq!(request(port, "POST", "/readme.txt", &[], b"x").status, 405);
    assert_eq!(request(port, "POST", "/quads.h5", &[("Content-Type", "text/plain")], b"ASK {}").status, 415);
    assert_eq!(request(port, "DELETE", "/readme.txt", &[], b"").status, 405);

    // The metadata answers SPARQL at /rdf: the root and one directory are containers.
    let a = get(
        port,
        &format!("/rdf?query={}", q("SELECT (COUNT(*) AS ?n) { ?c a <https://www.w3.org/ns/lws#Container> }")),
        "application/json",
    );
    assert_eq!(first(&a, "n"), "2");
    // The server's own paths stay on the server.
    let a = get(port, &format!("/rdf?query={}", q("ASK { ?s <http://www.w3.org/2002/07/owl#sameAs> ?o }")), "application/json");
    assert_eq!(a.json()["boolean"], Value::Bool(false));

    // A file copied in is served at once.
    std::fs::write(dir.join("new.txt"), "new\n").unwrap();
    assert_eq!(get(port, "/new.txt", "*/*").text(), "new\n");
    assert_eq!(get(port, "/", "application/json").json()["totalItems"], 7);
    // So is one moved in, which keeps its date.
    let moved = std::fs::File::create(dir.join("moved.txt")).unwrap();
    moved.set_modified(std::time::UNIX_EPOCH + Duration::from_secs(1_000_000_000)).unwrap();
    assert_eq!(get(port, "/moved.txt", "*/*").status, 200);
    assert_eq!(get(port, "/", "application/json").json()["totalItems"], 8);
    endpoint.stop();

    // Started again, the cache is read, and a tree changed meanwhile noticed.
    std::fs::remove_file(dir.join("new.txt")).unwrap();
    let (endpoint, port) = start(config(&dir));
    assert_eq!(get(port, "/", "application/json").json()["totalItems"], 7);
    endpoint.stop();
}

/// A free port: one the system gave and took back.
fn free_port() -> u16 {
    std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port()
}

/// Gives what is in `to` the times of its copy in `from`: a Windows disk under
/// WSL keeps whole seconds of those `cp` sets.
fn take_times(from: &Path, to: &Path) {
    let modified = std::fs::metadata(from).unwrap().modified().unwrap();
    std::fs::File::open(to).unwrap().set_modified(modified).unwrap();
    if to.is_dir() {
        for entry in std::fs::read_dir(to).unwrap() {
            let name = entry.unwrap().file_name();
            take_times(&from.join(&name), &to.join(&name));
        }
    }
}

struct Child(std::process::Child);

impl Drop for Child {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

#[test]
fn the_reference_answers_as_ours_does() {
    let Some(jar) = std::env::var_os("BEAKGRAPH_REF_JAR") else {
        eprintln!("BEAKGRAPH_REF_JAR is not set: the endpoints were not compared");
        return;
    };
    let ours_dir = storage("parity-ours");
    // Where the reference writes its logs.
    let java_dir = scratch("parity-java");
    // A Zarr store the reference (format v6) can read, built by it.
    let built = std::process::Command::new("java")
        .current_dir(&java_dir)
        .arg("-jar")
        .arg(&jar)
        .args(["-src"])
        .arg(testdata("sparql/src.trig"))
        .arg("-dest")
        .arg(ours_dir.join("sq6.zarr"))
        .output()
        .unwrap();
    assert!(built.status.success(), "{}", String::from_utf8_lossy(&built.stderr));
    // An HDF4 file, by its name.
    std::fs::write(ours_dir.join("old.hdf"), b"\x0e\x03\x13\x01").unwrap();
    // The same tree, with the same times: the listings' tags are made of them.
    let ref_dir = scratch("parity-ref");
    if cfg!(windows) {
        let _ = std::process::Command::new("robocopy")
            .arg(&ours_dir)
            .arg(&ref_dir)
            .args(["/E", "/COPY:DAT", "/DCOPY:T", "/NJH", "/NJS", "/NFL", "/NDL", "/NP"])
            .output()
            .unwrap();
    } else {
        std::fs::remove_dir_all(&ref_dir).unwrap();
        assert!(std::process::Command::new("cp").arg("-rp").arg(&ours_dir).arg(&ref_dir).status().unwrap().success());
        take_times(&ref_dir, &ours_dir);
    }
    let ref_port = free_port();
    let base = "http://data.example.org/x/";
    let _reference = Child(
        std::process::Command::new("java")
            .current_dir(&java_dir)
            .arg("-jar")
            .arg(&jar)
            .arg("-endpoint")
            .arg(&ref_dir)
            .args(["-port", &ref_port.to_string(), "-base", base])
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .unwrap(),
    );
    let mut c = config(&ours_dir);
    c.base = Some(base.into());
    let (endpoint, port) = start(c);
    let started = std::time::Instant::now();
    while TcpStream::connect(("127.0.0.1", ref_port)).is_err() {
        assert!(started.elapsed() < Duration::from_secs(60), "the reference endpoint did not start");
        std::thread::sleep(Duration::from_millis(250));
    }
    std::thread::sleep(Duration::from_secs(1));

    let count = q("SELECT (COUNT(*) AS ?n) WHERE { GRAPH ?g { ?s ?p ?o } }");
    let requests: Vec<(&str, String, &str)> = vec![
        ("GET", "/".into(), "application/lws+json"),
        ("GET", "/?page=2".into(), "application/lws+json"),
        ("GET", "/many".into(), "application/json"),
        ("GET", "/many?page=2".into(), "application/ld+json"),
        ("GET", "/description".into(), ""),
        ("GET", "/description".into(), "application/json"),
        ("GET", "/description.meta".into(), ""),
        ("GET", "/.meta".into(), ""),
        ("GET", "/many.meta".into(), ""),
        ("GET", "/readme.txt.meta".into(), ""),
        ("GET", "/quads.h5.meta".into(), ""),
        ("GET", "/readme.txt".into(), "*/*"),
        ("GET", "/quads.h5".into(), "*/*"),
        ("HEAD", "/quads.h5".into(), "*/*"),
        ("GET", "/old.hdf".into(), "*/*"),
        ("GET", "/appendixA.zarr".into(), "*/*"),
        ("GET", "/sq6.zarr/zarr.json".into(), "*/*"),
        ("GET", "/nothing".into(), "*/*"),
        ("GET", "/?page=9".into(), "application/json"),
        ("GET", "/many".into(), "image/png"),
        ("GET", format!("/quads.h5?query={count}"), "application/sparql-results+json"),
        ("GET", format!("/sq6.zarr?query={count}"), "application/sparql-results+json"),
        ("GET", format!("/quads.h5?query={}", q("SELECT ?o WHERE { <> ?p ?o }")), "application/sparql-results+json"),
        ("GET", "/quads.h5?query=SELEKT".into(), "text/plain"),
        ("POST", "/readme.txt".into(), "*/*"),
        ("PUT", "/readme.txt".into(), "*/*"),
        ("OPTIONS", "/quads.h5".into(), "*/*"),
        // The query page, YASGUI, and its files.
        ("GET", "/sparql".into(), "*/*"),
        ("GET", "/sparql/".into(), "text/html"),
        ("GET", "/sparql/index.html".into(), "*/*"),
        ("GET", "/sparql/yasgui.min.js".into(), "*/*"),
        ("GET", "/sparql/yasgui.min.css".into(), "*/*"),
        ("GET", "/sparql/yasgui.min.js.map".into(), "*/*"),
        ("GET", "/sparql/yasgui.min.css.map".into(), "*/*"),
        ("GET", "/sparql/beakgraph.png".into(), "*/*"),
        ("GET", "/sparql/nothing.js".into(), "*/*"),
        ("HEAD", "/sparql/yasgui.min.js".into(), "*/*"),
        ("POST", "/sparql/".into(), "*/*"),
    ];
    for (method, path, accept) in &requests {
        let headers: Vec<(&str, &str)> = if accept.is_empty() { vec![] } else { vec![("Accept", accept)] };
        let ours = request(port, method, path, &headers, b"");
        let theirs = request(ref_port, method, path, &headers, b"");
        let what = format!("{method} {path} {accept}");
        assert_eq!(ours.status, theirs.status, "{what}");
        for h in ["Content-Type", "ETag", "Allow", "Link", "Content-Disposition", "X-BeakGraph-Cache"] {
            let (mut a, mut b) = (ours.headers(h), theirs.headers(h));
            a.sort();
            b.sort();
            if h == "Content-Type" {
                a = a.into_iter().map(|v| if v.starts_with("text/plain") { "text/plain" } else { v }).collect();
                b = b.into_iter().map(|v| if v.starts_with("text/plain") { "text/plain" } else { v }).collect();
            }
            assert_eq!(a, b, "{what}: {h}");
        }
        let json = ours.header("Content-Type").is_some_and(|c| c.contains("json"));
        if json && ours.status < 300 {
            assert_eq!(ours.json(), theirs.json(), "{what}");
        } else if ours.status == 200 && (path.starts_with("/sparql") || !ours.header("Content-Type").is_some_and(|c| c.contains("html"))) {
            // The query page's files have the line ends of the checkout the jar was built from.
            let page = path.starts_with("/sparql");
            let bytes = |body: &[u8]| body.iter().copied().filter(|&b| !(page && b == b'\r')).collect::<Vec<u8>>();
            assert!(bytes(&ours.body) == bytes(&theirs.body), "{what}: the bodies differ");
        }
    }

    // The reference's reader opens stores served by ours, by their ranges or their keys.
    for store in ["quads.h5", "sq6.zarr"] {
        let query = "SELECT (COUNT(*) AS ?n) WHERE { GRAPH ?g { ?s ?p ?o } }";
        let out = std::process::Command::new("java")
            .current_dir(&java_dir)
            .arg("-cp")
            .arg(&jar)
            .arg(testdata("java/RemoteOpen.java"))
            .arg(format!("http://127.0.0.1:{port}/{store}"))
            .arg(query)
            .output()
            .unwrap();
        assert!(out.status.success(), "{store}: {}", String::from_utf8_lossy(&out.stderr));
        let remote = String::from_utf8_lossy(&out.stdout).trim().lines().last().unwrap_or_default().to_owned();
        let a = get(port, &format!("/{store}?query={}", q(query)), "application/json");
        assert_eq!(remote, first(&a, "n"), "{store}");
    }
    endpoint.stop();
}
