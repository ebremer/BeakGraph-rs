//! A mutation fuzzer for what reads bytes it did not write: stores (HDF5,
//! Zarr in ZIP, and the dictionary and indexes in them), RDF documents
//! (N-Triples, N-Quads, Turtle, TriG, RDF/XML, JSON-LD), SPARQL queries,
//! the endpoint's HTTP requests, URLs. On the standard library alone, and
//! deterministic: a seed gives the same inputs.
//!
//! ```text
//! cargo run -p beakgraph --features endpoint --example fuzz -- [TARGET...]
//!     [--iterations N] [--seconds S] [--seed X] [--timeout S] [--out DIR]
//! cargo run -p beakgraph --features endpoint --example fuzz -- --replay FILE...
//! ```
//!
//! `--replay` gives each file - an input the fuzzer wrote, its target in its
//! name - to its reader again, the panic told as it happens. The inputs of
//! `testdata/fuzz/<target>/`, each one that once made a reader panic, are
//! given first in every run.
//!
//! Each input is a seed from `testdata/` changed a few times over - bits
//! flipped, bytes and words set to edge values, runs cut, copied or put in
//! from another seed, a target's tokens put in - and given to the reader in
//! the process, on a thread with a deep stack. A reader must answer with an
//! error, never a panic: a panic's input is written to the output directory
//! (`crash-<target>-<hash>.bin`) and the run fails. An input that runs past
//! the time limit is written (`hang-...`) and the process ends. An input that
//! aborts the process (an allocation that cannot be made, a stack that
//! overflows) is left as `current-<target>.bin`, which the next run reports.

use std::collections::BTreeMap;
use std::io::Write;
use std::panic::{self, AssertUnwindSafe};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use beakgraph::BeakGraph;
use beakgraph::rdf::Syntax;
use beakgraph::sparql::{Cancellation, QueryOptions, QueryResults};

/// The targets, by name.
const TARGETS: [&str; 13] =
    ["store", "ntriples", "nquads", "turtle", "trig", "rdfxml", "jsonld", "sparql", "request", "response", "url", "wkt", "zstd"];

/// Allocations past this size are a reader trusting a length it read.
const MAX_ALLOCATION: usize = 1 << 31;

/// The system allocator, refusing an allocation past [`MAX_ALLOCATION`]:
/// the process aborts, and the input it was given is left on disk.
struct Capped;

unsafe impl std::alloc::GlobalAlloc for Capped {
    unsafe fn alloc(&self, layout: std::alloc::Layout) -> *mut u8 {
        if layout.size() > MAX_ALLOCATION {
            return std::ptr::null_mut();
        }
        // SAFETY: the layout is passed on as it was given.
        unsafe { std::alloc::System.alloc(layout) }
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: std::alloc::Layout) {
        // SAFETY: `ptr` was allocated by `System` with `layout`.
        unsafe { std::alloc::System.dealloc(ptr, layout) }
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: std::alloc::Layout, new_size: usize) -> *mut u8 {
        if new_size > MAX_ALLOCATION {
            return std::ptr::null_mut();
        }
        // SAFETY: as `GlobalAlloc::realloc` asks.
        unsafe { std::alloc::System.realloc(ptr, layout, new_size) }
    }
}

#[global_allocator]
static ALLOCATOR: Capped = Capped;

/// xorshift64*.
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        self.0.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }

    /// A number below `n` (which is not 0).
    fn below(&mut self, n: usize) -> usize {
        (self.next() % n as u64) as usize
    }

    fn chance(&mut self, one_in: usize) -> bool {
        self.below(one_in) == 0
    }
}

/// FNV-1a, to name an input by its bytes.
fn hash(bytes: &[u8]) -> u64 {
    bytes.iter().fold(0xcbf2_9ce4_8422_2325, |h, &b| (h ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3))
}

struct Options {
    targets: Vec<String>,
    iterations: u64,
    seconds: Option<u64>,
    seed: u64,
    timeout: u64,
    out: PathBuf,
    replay: Vec<PathBuf>,
}

fn options() -> Options {
    let mut o = Options {
        targets: Vec::new(),
        iterations: 1000,
        seconds: None,
        seed: 1,
        timeout: 20,
        out: PathBuf::from("target/fuzz"),
        replay: Vec::new(),
    };
    let mut replaying = false;
    let mut args = std::env::args().skip(1);
    while let Some(a) = args.next() {
        let mut value = |name: &str| args.next().unwrap_or_else(|| panic!("{name} needs a value"));
        match a.as_str() {
            "--iterations" => o.iterations = value("--iterations").parse().expect("a number of iterations"),
            "--seconds" => o.seconds = Some(value("--seconds").parse().expect("a number of seconds")),
            "--seed" => o.seed = value("--seed").parse().expect("a seed"),
            "--timeout" => o.timeout = value("--timeout").parse().expect("a number of seconds"),
            "--out" => o.out = PathBuf::from(value("--out")),
            "--replay" => replaying = true,
            "--help" | "-h" => {
                println!(
                    "usage: fuzz [TARGET...] [--iterations N] [--seconds S] [--seed X] [--timeout S] [--out DIR]\n       fuzz --replay FILE...\ntargets: {}",
                    TARGETS.join(", ")
                );
                std::process::exit(0);
            }
            file if replaying => o.replay.push(PathBuf::from(file)),
            t if TARGETS.contains(&t) => o.targets.push(t.to_owned()),
            other => {
                eprintln!("fuzz: unknown argument {other}; targets: {}", TARGETS.join(", "));
                std::process::exit(2);
            }
        }
    }
    if o.targets.is_empty() {
        o.targets = TARGETS.iter().map(|t| t.to_string()).collect();
    }
    o
}

/// The repository's `testdata/`.
fn testdata() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../testdata")
}

/// Every file below `dir`, in order.
fn files(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(dir) else { return };
    let mut entries: Vec<PathBuf> = entries.flatten().map(|e| e.path()).collect();
    entries.sort();
    for p in entries {
        if p.is_dir() {
            files(&p, out);
        } else {
            out.push(p);
        }
    }
}

/// The seeds of a target: files of its kinds below `testdata/`, small ones,
/// at most 300, spread over all there are; and inputs written here.
fn seeds(target: &str, all: &[PathBuf]) -> Vec<Vec<u8>> {
    let suffixes: &[&str] = match target {
        "store" => &[".h5", ".zarr.zip"],
        "ntriples" => &[".nt"],
        "nquads" => &[".nq"],
        "turtle" => &[".ttl"],
        "trig" => &[".trig"],
        "rdfxml" => &[".rdf"],
        "jsonld" => &[".jsonld"],
        "sparql" => &[".rq"],
        "zstd" => &[".nt", ".ttl", ".jsonld", ".rdf"],
        _ => &[],
    };
    let limit = if target == "store" { 1 << 19 } else { 1 << 15 };
    let picked: Vec<&PathBuf> = all
        .iter()
        .filter(|p| {
            let name = p.to_string_lossy().to_ascii_lowercase();
            suffixes.iter().any(|s| name.ends_with(s)) && p.metadata().is_ok_and(|m| m.len() <= limit && m.len() > 0)
        })
        .collect();
    let step = picked.len().div_ceil(300).max(1);
    let mut out: Vec<Vec<u8>> = picked.iter().step_by(step).filter_map(|p| std::fs::read(p).ok()).collect();
    if target == "sparql" {
        // A query set holds many queries, between lines of '----'.
        out = out
            .iter()
            .flat_map(|text| String::from_utf8_lossy(text).split("\n----\n").map(|q| q.as_bytes().to_vec()).collect::<Vec<_>>())
            .filter(|q| !q.is_empty())
            .collect();
    }
    match target {
        "request" => {
            for r in [
                "GET /rdf/query?query=SELECT%20*%20WHERE%20%7B%3Fs%20%3Fp%20%3Fo%7D HTTP/1.1\r\nHost: localhost\r\nAccept: application/sparql-results+json\r\n\r\n",
                "POST /rdf/query HTTP/1.1\r\nHost: h\r\nContent-Type: application/x-www-form-urlencoded\r\nContent-Length: 19\r\n\r\nquery=ASK%20%7B%7D%0A",
                "POST /rdf HTTP/1.1\r\nHost: h\r\nTransfer-Encoding: chunked\r\nExpect: 100-continue\r\n\r\n5;x=1\r\nASK {\r\n2\r\n }\r\n0\r\nT: v\r\n\r\n",
                "GET http://example.org:8080/a/b?c HTTP/1.0\r\n\r\n",
            ] {
                out.push(r.as_bytes().to_vec());
            }
        }
        "response" => {
            for r in [
                "HTTP/1.1 206 Partial Content\r\nContent-Range: bytes 0-4/10\r\nETag: \"v1\"\r\nContent-Length: 5\r\n\r\nabcde",
                "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n3;x\r\nabc\r\n0\r\nTrailer: t\r\n\r\n",
                "HTTP/1.1 301 Moved\r\nLocation: /b\r\nConnection: close\r\n\r\n",
                "HTTP/1.0 200 OK\r\n\r\nto the end",
            ] {
                out.push(r.as_bytes().to_vec());
            }
        }
        "url" => {
            for u in
                ["http://example.org/a/b.h5?x=1#f", "http://[::1]:8080/store.zarr/", "http://u:p@h:80", "https://h/a/../b/./c", "http://h"]
            {
                out.push(u.as_bytes().to_vec());
            }
        }
        "wkt" => {
            // The geometries of the spatial fixture, one an input.
            if let Ok(text) = std::fs::read_to_string(testdata().join("spatial/geo.trig")) {
                for line in text.lines() {
                    if let (Some(a), Some(b)) = (line.find('"'), line.rfind('"'))
                        && b > a
                    {
                        out.push(line.as_bytes()[a + 1..b].to_vec());
                    }
                }
            }
        }
        _ => {}
    }
    out
}

/// What a target puts in at random, as well as bytes.
fn tokens(target: &str) -> &'static [&'static str] {
    match target {
        "ntriples" | "nquads" | "turtle" | "trig" => &[
            "<",
            ">",
            "\"",
            "'''",
            "\"\"\"",
            "@prefix",
            "PREFIX",
            "@base",
            "_:",
            "[",
            "]",
            "(",
            ")",
            "{",
            "}",
            "{|",
            "|}",
            "<<",
            ">>",
            "<<(",
            ")>>",
            "^^",
            "@en",
            "--ltr",
            "\\u0000",
            "\\U0010FFFF",
            ".",
            ";",
            ",",
            "a",
            "~",
            "GRAPH",
            "VERSION",
            "1e9",
            "-.5",
            "\u{feff}",
            "\u{1F600}",
            "\n",
            "#",
            "undef",
            ":x%2",
            "\\",
        ],
        "rdfxml" => &[
            "<rdf:RDF xmlns:rdf='http://www.w3.org/1999/02/22-rdf-syntax-ns#'>",
            "</rdf:RDF>",
            "<rdf:Description",
            "rdf:about=\"",
            "rdf:resource='",
            "rdf:parseType=\"Literal\"",
            "rdf:parseType='Collection'",
            "rdf:parseType=\"Resource\"",
            "rdf:nodeID='a'",
            "xml:lang='en'",
            "xml:base='http://x/'",
            "rdf:datatype=",
            "<!DOCTYPE r [<!ENTITY e 'x'>]>",
            "&e;",
            "&#x10FFFF;",
            "<![CDATA[",
            "]]>",
            "<!--",
            "-->",
            "<?pi x?>",
            "<?xml version='1.0' encoding='UTF-16'?>",
            "/>",
            ">",
            "<",
            "\"",
            "'",
            "\u{feff}",
        ],
        "jsonld" => &[
            "{",
            "}",
            "[",
            "]",
            "\"@context\":",
            "\"@id\":",
            "\"@type\":",
            "\"@value\":",
            "\"@list\":",
            "\"@graph\":",
            "\"@reverse\":",
            "\"@included\":",
            "\"@nest\":",
            "\"@language\":",
            "\"@direction\":",
            "\"@json\"",
            "\"@vocab\":",
            "\"@base\":",
            "\"@import\":",
            "\"@protected\":",
            "\"@version\": 1.1",
            "\"@container\": \"@index\"",
            ":",
            ",",
            "null",
            "true",
            "1e400",
            "-0",
            "\"\\ud800\"",
        ],
        "sparql" => &[
            "SELECT",
            "*",
            "WHERE",
            "{",
            "}",
            "?x",
            "?y",
            "OPTIONAL",
            "UNION",
            "MINUS",
            "FILTER",
            "BIND(",
            " AS ?z)",
            "GRAPH",
            "SERVICE",
            "VALUES",
            "ORDER BY",
            "DESC(",
            "LIMIT 1",
            "OFFSET 2",
            "GROUP BY",
            "HAVING",
            "COUNT(*)",
            "DISTINCT",
            "REDUCED",
            "EXISTS",
            "NOT EXISTS",
            "<<",
            ">>",
            "<<(",
            ")>>",
            "{|",
            "|}",
            "~",
            "TRIPLE(",
            "/",
            "|",
            "^",
            "*",
            "+",
            "?",
            "!",
            "(",
            ")",
            "SELECT ?x {",
            "CONSTRUCT",
            "DESCRIBE",
            "ASK",
            "xsd:dateTime(",
            "\"P1Y\"^^xsd:duration",
            "<http://ex/a>",
            "LATERAL",
            "UNNEST(",
        ],
        "request" | "response" => {
            &["\r\n", ": ", "Content-Length: ", "Transfer-Encoding: chunked", "Expect: 100-continue", "ffffffffffffffff", "\u{e9}"]
        }
        "url" => &[":", "/", "//", "?", "#", "@", "[", "]", "%", "%zz", "..", ":65536", "\u{e9}"],
        "wkt" => &[
            "POLYGON",
            "MULTIPOLYGON",
            "GEOMETRYCOLLECTION",
            "LINESTRING",
            "POINT",
            "MULTIPOINT",
            "EMPTY",
            " Z ",
            " ZM ",
            "(",
            ")",
            ",",
            "NaN",
            "Infinity",
            "-1e308",
            "2147483647",
            "1e10",
            "<urn:crs>",
        ],
        _ => &[],
    }
}

/// `input` changed one to eight times over.
fn mutate(rng: &mut Rng, input: &mut Vec<u8>, seeds: &[Vec<u8>], tokens: &[&str]) {
    const EDGES: [u64; 12] = [0, 1, 2, 0x7F, 0x80, 0xFF, 0x7FFF, 0xFFFF, 0x7FFF_FFFF, 0xFFFF_FFFF, i64::MAX as u64, u64::MAX];
    for _ in 0..1 + rng.below(8) {
        let len = input.len();
        match rng.below(10) {
            0 if len > 0 => input[rng.below(len)] ^= 1 << rng.below(8),
            1 if len > 0 => input[rng.below(len)] = EDGES[rng.below(6)] as u8,
            2 if len > 0 => {
                let width = [2, 4, 8][rng.below(3)];
                let at = rng.below(len);
                let value = EDGES[rng.below(EDGES.len())];
                let bytes = if rng.chance(2) { value.to_le_bytes() } else { value.to_be_bytes() };
                for (k, b) in bytes.iter().take(width).enumerate() {
                    if let Some(slot) = input.get_mut(at + k) {
                        *slot = *b;
                    }
                }
            }
            3 if len > 0 => {
                let at = rng.below(len);
                let n = (1 + rng.below(64)).min(len - at);
                input.drain(at..at + n);
            }
            4 if len > 0 => {
                let at = rng.below(len);
                let n = (1 + rng.below(64)).min(len - at);
                let copy = input[at..at + n].to_vec();
                let to = rng.below(len + 1);
                input.splice(to..to, copy);
            }
            5 if !seeds.is_empty() => {
                let other = &seeds[rng.below(seeds.len())];
                if !other.is_empty() {
                    let from = rng.below(other.len());
                    let n = (1 + rng.below(256)).min(other.len() - from);
                    let to = rng.below(len + 1);
                    let end = (to + rng.below(64)).min(len);
                    input.splice(to..end, other[from..from + n].iter().copied());
                }
            }
            6 if len > 0 => input.truncate(rng.below(len)),
            7 | 8 if !tokens.is_empty() => {
                let token = tokens[rng.below(tokens.len())].as_bytes();
                let to = rng.below(len + 1);
                input.splice(to..to, token.iter().copied());
            }
            _ => {
                let to = rng.below(len + 1);
                input.insert(to, rng.next() as u8);
            }
        }
    }
}

/// A store to ask the SPARQL target's queries of.
fn query_store() -> Option<BeakGraph> {
    BeakGraph::open(testdata().join("sparql/sq.h5")).ok().map(|bg| bg.with_rdf_array(true))
}

/// Gives `input` to the reader of `target`. Errors are answers; only a panic is a failure.
fn run(target: &str, input: &[u8], store: Option<&BeakGraph>) {
    let base = "http://example.org/base/";
    let sink = |_: beakgraph::rdf::ntriples::Statement| Ok(());
    match target {
        "store" => {
            let Ok(bg) = BeakGraph::from_bytes(input.to_vec()) else { return };
            if let Ok(quads) = bg.quads_matching(None, None, None, None) {
                for q in quads.take(5000) {
                    let _ = q;
                }
            }
            let _ = bg.count(None, None, None, None);
            let _ = beakgraph::export::write_lines(&bg, std::io::sink(), true, None);
            for q in ["SELECT * WHERE { ?s ?p ?o } LIMIT 200", "SELECT ?p (COUNT(*) AS ?n) WHERE { GRAPH ?g { ?s ?p ?o } } GROUP BY ?p"] {
                if let Ok(QueryResults::Solutions(s)) = bg.query(q) {
                    for r in s.take(500) {
                        let _ = r;
                    }
                }
            }
        }
        "ntriples" | "nquads" | "turtle" | "trig" | "rdfxml" | "jsonld" => {
            let syntax = match target {
                "ntriples" => Syntax::NTriples,
                "nquads" => Syntax::NQuads,
                "turtle" => Syntax::Turtle,
                "trig" => Syntax::TriG,
                "rdfxml" => Syntax::RdfXml,
                _ => Syntax::JsonLd,
            };
            // A collection as a list, and as a sequence.
            for rdf_array in [false, true] {
                let options = {
                    let mut o = beakgraph::rdf::ReadOptions::default();
                    o.rdf_array = rdf_array;
                    o
                };
                let _ = beakgraph::rdf::read_bytes(syntax, input, base, Path::new("fuzz.jsonld"), &options, sink);
            }
        }
        "sparql" => {
            let Some(bg) = store else { return };
            let Ok(text) = std::str::from_utf8(input) else { return };
            let Ok(query) = bg.parse_query(text) else { return };
            // A query may ask for much: it is stopped after a while.
            let cancellation = Cancellation::new();
            let stop = cancellation.clone();
            let done = Arc::new(AtomicBool::new(false));
            let finished = Arc::clone(&done);
            let timer = std::thread::spawn(move || {
                let start = Instant::now();
                while !finished.load(Ordering::Relaxed) && start.elapsed() < Duration::from_secs(2) {
                    std::thread::sleep(Duration::from_millis(10));
                }
                stop.cancel();
            });
            let options = {
                let mut o = QueryOptions::default();
                o.cancellation = Some(cancellation);
                o
            };
            match bg.evaluate(&query, &options) {
                Ok(QueryResults::Solutions(s)) => s.take(2000).for_each(drop),
                Ok(QueryResults::Graph(t)) => t.take(2000).for_each(drop),
                _ => {}
            }
            done.store(true, Ordering::Relaxed);
            let _ = timer.join();
        }
        "request" => {
            let _ = beakgraph::endpoint::http::parse_request(input);
        }
        "zstd" => {
            // A dictionary's fragment at a level the input picks: it decodes to the input.
            use beakgraph::bits::fcd::{compress_fragment, decompress_fragment};
            let level = 1 + i32::from(input.first().copied().unwrap_or(0) % 22);
            let packed = compress_fragment(input, level).expect("a level of zstd's");
            let mut back = Vec::new();
            let decoded = decompress_fragment(&packed, &mut back);
            assert!(decoded.is_ok() && back == input, "level {level}: a fragment that does not decode to its input: {decoded:?}");
            // The input itself as a stored fragment: an error, perhaps, never a panic.
            let _ = decompress_fragment(input, &mut Vec::new());
        }
        "wkt" => {
            // The index's cells, and sfIntersects against the input itself and a square.
            let text = String::from_utf8_lossy(input);
            let quad = beakgraph::Quad {
                graph: beakgraph::Term::iri("urn:x-arq:DefaultGraph"),
                subject: beakgraph::Term::iri("http://ex/s"),
                predicate: beakgraph::Term::iri("http://www.opengis.net/ont/geosparql#asWKT"),
                object: beakgraph::Term::Literal(beakgraph::Literal::typed(&*text, beakgraph::spatial::WKT_LITERAL)),
            };
            let _ = beakgraph::spatial::index_quads(&quad);
            let _ = beakgraph::spatial::features::feature_quads(&quad);
            let _ = beakgraph::spatial::sf_intersects(&text, "POLYGON ((0 0, 100 0, 100 100, 0 100, 0 0))");
            let _ = beakgraph::spatial::sf_intersects(&text, &text);
        }
        "response" => {
            let _ = beakgraph::remote::http::parse_response(input, 1 << 24);
        }
        "url" => {
            let Ok(text) = std::str::from_utf8(input) else { return };
            if let Some(url) = beakgraph::remote::http::Url::parse(text) {
                let _ = (url.as_string(), url.without_query(), url.join("../x?y"), url.join(text));
            }
        }
        _ => unreachable!("a known target"),
    }
}

/// Gives each file to its target's reader again; says whether every one passed.
fn replay(files: &[PathBuf]) -> bool {
    let store = query_store();
    let mut passed = true;
    for file in files {
        let name = file.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        let Some(target) = TARGETS.iter().find(|t| name.split('-').nth(1) == Some(**t)) else {
            eprintln!("fuzz: {name}: no target in the name");
            passed = false;
            continue;
        };
        let input = std::fs::read(file).expect("the input");
        let ok = panic::catch_unwind(AssertUnwindSafe(|| run(target, &input, store.as_ref()))).is_ok();
        eprintln!("fuzz: {name}: {}", if ok { "passes" } else { "panics" });
        passed &= ok;
    }
    passed
}

fn main() {
    let options = options();
    if !options.replay.is_empty() {
        std::process::exit(if replay(&options.replay) { 0 } else { 1 });
    }
    std::fs::create_dir_all(&options.out).expect("the output directory");
    // Inputs that took the last run down.
    let mut failed = false;
    for target in &options.targets {
        let current = options.out.join(format!("current-{target}.bin"));
        if let Ok(input) = std::fs::read(&current) {
            let name = options.out.join(format!("abort-{target}-{:016x}.bin", hash(&input)));
            let _ = std::fs::rename(&current, &name);
            eprintln!("fuzz: the last run of {target} ended without finishing an input: {}", name.display());
            failed = true;
        }
    }
    // Panics are told once, by where they are, not by the default hook.
    let last_panic: Arc<Mutex<Option<String>>> = Arc::default();
    let recorded = Arc::clone(&last_panic);
    panic::set_hook(Box::new(move |info| {
        let place = info.location().map(|l| format!("{}:{}", l.file(), l.line())).unwrap_or_default();
        let message = info
            .payload()
            .downcast_ref::<&str>()
            .map(|s| s.to_string())
            .or_else(|| info.payload().downcast_ref::<String>().cloned())
            .unwrap_or_else(|| "a panic".into());
        *recorded.lock().unwrap_or_else(|e| e.into_inner()) = Some(format!("{place}: {message}"));
    }));
    // A watchdog: an input that runs past the time limit is written and ends the process.
    let started = Arc::new(AtomicU64::new(0));
    let epoch = Instant::now();
    let watched = Arc::clone(&started);
    let timeout = options.timeout;
    let out = options.out.clone();
    let current_target: Arc<Mutex<String>> = Arc::default();
    let watched_target = Arc::clone(&current_target);
    std::thread::spawn(move || {
        loop {
            std::thread::sleep(Duration::from_millis(200));
            let at = watched.load(Ordering::Relaxed);
            if at != 0 && epoch.elapsed().as_millis() as u64 - at > timeout * 1000 {
                let target = watched_target.lock().unwrap_or_else(|e| e.into_inner()).clone();
                let current = out.join(format!("current-{target}.bin"));
                let input = std::fs::read(&current).unwrap_or_default();
                let name = out.join(format!("hang-{target}-{:016x}.bin", hash(&input)));
                let _ = std::fs::rename(&current, &name);
                eprintln!("fuzz: {target}: an input ran past {timeout} s: {}", name.display());
                std::process::exit(1);
            }
        }
    });
    let mut all = Vec::new();
    files(&testdata(), &mut all);
    let options = Arc::new(options);
    let worker = {
        let options = Arc::clone(&options);
        std::thread::Builder::new()
            .stack_size(256 << 20)
            .spawn(move || {
                let store = query_store();
                let mut crashes: BTreeMap<String, PathBuf> = BTreeMap::new();
                let mut rng = Rng(options.seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1);
                for target in &options.targets {
                    *current_target.lock().unwrap_or_else(|e| e.into_inner()) = target.clone();
                    let seeds = seeds(target, &all);
                    if seeds.is_empty() {
                        eprintln!("fuzz: {target}: no seeds");
                        continue;
                    }
                    let tokens = tokens(target);
                    let current = options.out.join(format!("current-{target}.bin"));
                    let begun = Instant::now();
                    // The inputs that once made a reader panic, first.
                    let mut regressions = Vec::new();
                    files(&testdata().join("fuzz").join(target), &mut regressions);
                    for file in &regressions {
                        let input = std::fs::read(file).unwrap_or_default();
                        if panic::catch_unwind(AssertUnwindSafe(|| run(target, &input, store.as_ref()))).is_err() {
                            let why = last_panic.lock().unwrap_or_else(|e| e.into_inner()).take().unwrap_or_default();
                            eprintln!("fuzz: {target}: {why}\n      input: {}", file.display());
                            crashes.insert(format!("{target} {why}"), file.clone());
                        }
                    }
                    let mut n = 0u64;
                    while n < options.iterations || options.seconds.is_some_and(|s| begun.elapsed().as_secs() < s) {
                        if options.seconds.is_some_and(|s| begun.elapsed().as_secs() >= s) && n >= options.iterations.min(1) {
                            break;
                        }
                        let mut input = seeds[rng.below(seeds.len())].clone();
                        // A seed as it is, now and then: the readers must take those too.
                        if !rng.chance(50) {
                            mutate(&mut rng, &mut input, &seeds, tokens);
                        }
                        if let Ok(mut f) = std::fs::File::create(&current) {
                            let _ = f.write_all(&input);
                        }
                        started.store(epoch.elapsed().as_millis() as u64, Ordering::Relaxed);
                        let result = panic::catch_unwind(AssertUnwindSafe(|| run(target, &input, store.as_ref())));
                        started.store(0, Ordering::Relaxed);
                        if result.is_err() {
                            let why = last_panic.lock().unwrap_or_else(|e| e.into_inner()).take().unwrap_or_default();
                            let key = format!("{target} {why}");
                            if let std::collections::btree_map::Entry::Vacant(slot) = crashes.entry(key) {
                                let name = options.out.join(format!("crash-{target}-{:016x}.bin", hash(&input)));
                                let _ = std::fs::write(&name, &input);
                                eprintln!("fuzz: {target}: {why}\n      input: {}", name.display());
                                slot.insert(name);
                            }
                        }
                        n += 1;
                    }
                    let _ = std::fs::remove_file(&current);
                    eprintln!("fuzz: {target}: {n} inputs, {} seeds, {:.1} s", seeds.len(), begun.elapsed().as_secs_f64());
                }
                crashes.len()
            })
            .expect("the worker thread")
    };
    let crashes = worker.join().unwrap_or(1);
    if crashes > 0 || failed {
        eprintln!("fuzz: {crashes} distinct panics");
        std::process::exit(1);
    }
}
