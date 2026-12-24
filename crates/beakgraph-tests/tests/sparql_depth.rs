//! A query too deep for the stack it has is an error, and one as deep as is
//! let through is read and evaluated on that stack and no more: a thread that
//! runs out of it ends the process, this test with it.
#![cfg(feature = "sparql")]

use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use beakgraph::BeakGraph;
use beakgraph::sparql::{Cancellation, QUERY_STACK, QueryOptions, QueryResultsFormat};

fn testdata(path: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../testdata").join(path)
}

/// `n` of `open`, `within`, `n` of `close`.
fn nest(open: &str, within: &str, close: &str, n: usize) -> String {
    format!("{}{within}{}", open.repeat(n), close.repeat(n))
}

/// `n` links after the first of a chain.
fn chain(link: &str, between: &str, n: usize) -> String {
    vec![link; n + 1].join(between)
}

fn group(within: String) -> String {
    format!("SELECT * {{ {within} }}")
}

fn filter(expression: String) -> String {
    format!("SELECT * {{ ?s ?p ?o FILTER({expression}) }}")
}

/// A `SELECT` of `expression`.
fn select(expression: String) -> String {
    format!("SELECT ({expression} AS ?v) {{ ?s ?p ?o }}")
}

fn each(n: usize, f: impl Fn(usize) -> String) -> String {
    (0..n).map(f).collect::<Vec<_>>().join(" ")
}

/// The shapes a level of which is evaluated in five or six: half as deep where each takes much.
const MADE_OF_MANY: &[&str] = &[
    "IN ( )",
    "IN ( ) of a variable",
    "IF( + ) of a condition",
    "IF(COALESCE( )) of a condition",
    "isNumeric(1 + IF( ))",
    "!UCASE( )",
    "!( + )",
];

type Shape = (&'static str, fn(usize) -> String);

/// The ways a query may be `n` deep: by what is written within what, and by what follows what.
const SHAPES: &[Shape] = &[
    ("( )", |n| filter(nest("(", "?o = 1", ")", n))),
    ("!", |n| filter(nest("!", "(?o = 1)", "", n))),
    ("-( )", |n| filter(nest("-(", "1", ")", n))),
    ("STR( )", |n| filter(nest("STR(", "?o", ")", n))),
    ("IF( )", |n| filter(nest("IF(true,1,", "?o", ")", n))),
    // Whose condition nothing knows before it is evaluated.
    ("IF(? )", |n| filter(nest("IF(?o, 1, ", "?o", ")", n))),
    ("COALESCE( )", |n| filter(nest("COALESCE(", "?o", ")", n))),
    ("IN ( )", |n| filter(nest("1 IN (", "?o", ")", n))),
    ("a function's ( )", |n| filter(nest("<http://www.w3.org/2001/XMLSchema#string>(", "?o", ")", n))),
    // The term an expression gives, where that is what counts (`stored`).
    ("SELECT (a cast's ( ))", |n| select(nest("<http://www.w3.org/2001/XMLSchema#integer>(", "?o", ")", n))),
    ("SELECT (CEIL( ))", |n| select(nest("CEIL(", "?o", ")", n))),
    ("SELECT (+( ))", |n| select(nest("+(", "?o", ")", n))),
    ("SELECT (TRIPLE( ))", |n| select(nest("TRIPLE(?s, ?p, ", "STRLEN(STR(?o))", ")", n))),
    ("SELECT (OBJECT(TRIPLE( )))", |n| select(nest("OBJECT(TRIPLE(?s, ?p, ", "?o", "))", n))),
    ("STR(IF( ))", |n| filter(format!("STR({}) = '1'", nest("IF(true, ", "?o", ", 1)", n)))),
    ("{ }", |n| group(nest("{ ", "?s ?p ?o", " }", n))),
    ("OPTIONAL { }", |n| group(nest("OPTIONAL { ", "?s ?p ?o", " }", n))),
    ("patterns, OPTIONAL { }", |n| group(nest("?s ?p ?o OPTIONAL { ", "?s ?p ?o", " }", n))),
    ("MINUS { }", |n| group(nest("?s ?p ?o MINUS { ", "?s ?p ?o", " }", n))),
    ("UNION { }", |n| group(nest("{ ?s ?p ?o } UNION { ", "?s ?p ?o", " }", n))),
    ("GRAPH { }", |n| group(nest("GRAPH ?g { ", "?s ?p ?o", " }", n))),
    ("LATERAL { }", |n| group(nest("?s ?p ?o LATERAL { ", "?s ?p ?o", " }", n))),
    ("SELECT { }", |n| group(nest("{ SELECT * { ", "?s ?p ?o", " } }", n))),
    ("SELECT { } ORDER BY", |n| group(nest("{ SELECT * { ", "?s ?p ?o", " } ORDER BY ?s }", n))),
    ("SELECT { } ORDER BY LIMIT", |n| group(nest("{ SELECT * { ", "?s ?p ?o", " } ORDER BY ?s LIMIT 9 }", n))),
    ("SELECT DISTINCT { }", |n| group(nest("{ SELECT DISTINCT ?s ?p { ", "?s ?p ?o", " } }", n))),
    ("SELECT { } GROUP BY", |n| group(nest("{ SELECT ?s (COUNT(*) AS ?n) { ", "?s ?p ?o", " } GROUP BY ?s }", n))),
    ("SELECT { } GROUP BY HAVING", |n| group(nest("{ SELECT ?s { ", "?s ?p ?o", " } GROUP BY ?s HAVING (MAX(STRLEN(STR(?s))) > 0) }", n))),
    ("FILTER EXISTS { }", |n| group(nest("?s ?p ?o FILTER EXISTS { ", "?s ?p ?o", " }", n))),
    ("EXISTS { FILTER( ) }", |n| filter(nest("EXISTS { ?s ?p ?o FILTER(", "?o = 1", ") }", n))),
    ("[ ]", |n| group(format!("?s ?p {}", nest("[ ?p ", "?o", " ]", n)))),
    ("a list's ( )", |n| group(format!("?s ?p {}", nest("( ", "1", " )", n)))),
    ("a path's ( )", |n| group(format!("?s {} ?o", nest("(", "<urn:p>", ")", n)))),
    ("a path's ( )*", |n| group(format!("?s {} ?o", nest("(", "<urn:p>", ")*", n)))),
    ("a path's ^( )", |n| group(format!("?s {} ?o", nest("^(", "<urn:p>", ")", n)))),
    ("<<( )>>", |n| group(format!("?s ?p {}", nest("<<( ?s ?p ", "?o", " )>>", n)))),
    ("<< >>", |n| group(format!("?s ?p {}", nest("<< ?s ?p ", "?o", " >>", n)))),
    ("{| |}", |n| group(format!("?s ?p ?o {}", nest("{| ?p ?o ", "", " |}", n)))),
    ("||", |n| filter(chain("?o = 1", " || ", n))),
    ("&&", |n| filter(chain("?o = 1", " && ", n))),
    ("dates ||", |n| filter(chain("?o = ?s", " || ", n))),
    // Each twice or more in what `temporal` and `wide` make of it.
    ("( = )", |n| filter(nest("(?o = ", "?s", ")", n))),
    ("( < )", |n| filter(nest("(1 < ", "?o", ")", n))),
    ("IN ( ) of a variable", |n| filter(nest("?o IN (1, ", "?s", ")", n))),
    ("IF( + )", |n| filter(nest("1 + IF(?o, 1, ", "?o", ")", n))),
    ("COALESCE( / )", |n| filter(nest("1 / COALESCE(", "?o", ", 1)", n))),
    ("COALESCE(ABS( ))", |n| filter(nest("COALESCE(ABS(", "?o", "), 1)", n))),
    ("IF( + ) of a condition", |n| filter(nest("IF(1 + ", "?o", ", ?s, 1)", n))),
    ("IF(COALESCE( )) of a condition", |n| filter(nest("IF(COALESCE(", "?o", ", ?s), ?s, 1)", n))),
    ("|| of sums", |n| filter(chain("(?o + 1)", " || ", n))),
    ("!UCASE( )", |n| filter(nest("!UCASE(", "?o", ")", n))),
    ("!( + )", |n| filter(nest("!(?o + ", "?o", ")", n))),
    ("isNumeric(1 + IF( ))", |n| filter(nest("isNumeric(1 + IF(", "?o", ", 1, ?o))", n))),
    ("SELECT (ROUND(COALESCE( )))", |n| select(nest("ROUND(COALESCE(", "?o", ", 1))", n))),
    ("+", |n| filter(chain("1", "+", n))),
    ("*", |n| filter(chain("1", "*", n))),
    ("a path's |", |n| group(format!("?s {} ?o", chain("<urn:p>", "|", n)))),
    ("a path's /", |n| group(format!("?s {} ?o", chain("<urn:p>", "/", n)))),
    ("a path's */", |n| group(format!("?s {} ?o", chain("<urn:p>*", "/", n)))),
    ("UNION", |n| group(chain("{ ?s ?p ?o }", " UNION ", n))),
    ("OPTIONAL", |n| group(format!("?s ?p ?o {}", "OPTIONAL { ?s ?p ?o } ".repeat(n)))),
    ("MINUS", |n| group(format!("?s ?p ?o {}", "MINUS { ?s ?p 1 } ".repeat(n)))),
    ("BIND", |n| group(format!("?s ?p ?o {}", each(n, |i| format!("BIND(1 AS ?v{i})"))))),
    ("FILTER", |n| group(format!("?s ?p ?o {}", "FILTER(?o = 1) ".repeat(n)))),
    ("FILTER EXISTS", |n| group(format!("?s ?p ?o {}", "FILTER EXISTS { ?s ?p ?o } ".repeat(n)))),
    ("VALUES", |n| group(format!("?s ?p ?o {}", "VALUES ?s { 1 } ".repeat(n)))),
    ("LATERAL", |n| group(format!("?s ?p ?o {}", "LATERAL { ?s ?p ?o } ".repeat(n)))),
    ("groups", |n| group(chain("{ ?s ?p ?o }", " ", n))),
    ("GRAPH", |n| group(chain("GRAPH ?g { ?s ?p ?o }", " ", n))),
    ("SELECT ( AS )", |n| format!("SELECT {} {{ ?s ?p ?o }}", each(n + 1, |i| format!("(1 AS ?v{i})")))),
    ("aggregates", |n| format!("SELECT {} {{ ?s ?p ?o }} GROUP BY ?s", each(n + 1, |i| format!("(COUNT(?o) AS ?v{i})")))),
    ("GROUP BY variables", |n| format!("SELECT (COUNT(*) AS ?n) {{ ?s ?p ?o }} GROUP BY {}", each(n + 1, |i| format!("?v{i}")))),
    ("GROUP BY ( )", |n| format!("SELECT (COUNT(*) AS ?n) {{ ?s ?p ?o }} GROUP BY {}", each(n + 1, |i| format!("(?o + {i})")))),
    ("ORDER BY ( )", |n| format!("SELECT * {{ ?s ?p ?o }} ORDER BY {}", each(n + 1, |i| format!("(?o + {i})")))),
    ("ORDER BY variables", |n| format!("SELECT * {{ ?s ?p ?o }} ORDER BY {}", "?s DESC(?o) ".repeat(n / 2 + 1))),
    ("HAVING ( )", |n| format!("SELECT ?s {{ ?s ?p ?o }} GROUP BY ?s HAVING {}", "(COUNT(*) > 0) ".repeat(n + 1))),
    ("DESCRIBE", |n| format!("DESCRIBE {}", "<urn:a> ".repeat(n + 1))),
    ("triple patterns", |n| group("?s ?p ?o . ".repeat(n + 1))),
    ("objects", |n| group(format!("?s ?p {}", chain("?o", ",", n)))),
    ("a list's items", |n| group(format!("?s ?p ({})", chain("1", " ", n)))),
    // The expressions of a SELECT that name those before them are written into one another (`syntax::retry`).
    ("SELECT ( AS ) of the last", |n| {
        format!("SELECT (STR(?o) AS ?v0) {} {{ ?s ?p ?o }}", each(n, |i| format!("(STR(?v{i}) AS ?v{})", i + 1)))
    }),
];

/// Runs `f` on a thread with `stack` bytes of stack.
fn on<T: Send>(stack: usize, f: impl FnOnce() -> T + Send) -> T {
    std::thread::scope(|scope| std::thread::Builder::new().stack_size(stack).spawn_scoped(scope, f).unwrap().join().unwrap())
}

/// Whether `text` is let through, and if so - `evaluated` - what is made of
/// it evaluated too, on three quarters of the stack the store's queries have:
/// what is let through is to have some to spare.
fn taken(bg: &BeakGraph, text: &str, evaluated: bool) -> bool {
    // Groups within one another take twice as long to plan for each: not many are let through.
    let grouped = text.matches("GROUP BY").count() > 14;
    on(bg.query_stack() / 4 * 3, || {
        let query = match bg.parse_query(text) {
            Ok(query) => query,
            Err(e) => {
                let e = e.to_string();
                assert!(
                    e.contains("the query is too deep") || (grouped && e.contains("too long to plan")),
                    "{e}\n{}",
                    text.chars().take(300).collect::<String>()
                );
                return false;
            }
        };
        if evaluated {
            // What it answers is not looked at, nor waited for: how far down it goes is.
            let switch = Cancellation::new();
            let mut options = QueryOptions::default();
            options.cancellation = Some(switch.clone());
            let (done, ended) = std::sync::mpsc::channel::<()>();
            std::thread::spawn(move || {
                let _ = ended.recv_timeout(Duration::from_secs(2));
                switch.cancel();
            });
            let _ = bg.evaluate_then(&query, &options, Some(QueryResultsFormat::Json), |answer| {
                answer.and_then(|a| a.write(QueryResultsFormat::Json, std::io::sink()))
            });
            drop(done);
        }
        true
    })
}

/// The deepest query of a shape that is let through; one of 65,536 levels is
/// where nothing is a level, as in a sequence of numbers.
fn deepest(bg: &BeakGraph, shape: fn(usize) -> String) -> usize {
    let (mut taken_at, mut refused_at) = (1, 1 << 16);
    assert!(taken(bg, &shape(1), false));
    if taken(bg, &shape(refused_at), false) {
        return refused_at;
    }
    while refused_at - taken_at > 1 {
        let n = (taken_at + refused_at) / 2;
        if taken(bg, &shape(n), false) { taken_at = n } else { refused_at = n }
    }
    taken_at
}

/// Every shape at its deepest, on several threads.
fn to_the_limit(bg: &BeakGraph, shapes: &[Shape], least: usize) {
    let next = AtomicUsize::new(0);
    std::thread::scope(|scope| {
        for _ in 0..8 {
            scope.spawn(|| {
                while let Some((name, shape)) = shapes.get(next.fetch_add(1, Ordering::Relaxed)) {
                    let n = deepest(bg, *shape);
                    // Said before and after: what overflows says nothing more.
                    eprintln!("{name}: {n} in {} KiB", bg.query_stack() / 1024);
                    let least = if name.contains("} GROUP BY") { least.min(14) } else { least };
                    let least = if cfg!(debug_assertions) && MADE_OF_MANY.contains(name) { least / 2 } else { least };
                    assert!(n >= least, "{name}: refused past {n}");
                    assert!(taken(bg, &shape(n), true));
                    eprintln!("{name}: held");
                }
            });
        }
    });
}

/// The levels of the deepest kind that 2 MiB is to allow: fewer in a build
/// taken for one without optimization, whose frames are many times as large.
const LEAST: usize = if cfg!(debug_assertions) { 8 } else { 75 };

#[test]
fn a_query_goes_as_deep_as_its_stack_allows_and_no_deeper() {
    let bg = BeakGraph::open(testdata("appendix_a/appendixA.h5")).unwrap();
    assert_eq!(bg.query_stack(), QUERY_STACK);
    to_the_limit(&bg, SHAPES, LEAST);
}

#[test]
fn a_larger_stack_allows_deeper_queries() {
    let bg = BeakGraph::open(testdata("appendix_a/appendixA.h5")).unwrap().with_query_stack(8 << 20);
    to_the_limit(&bg, SHAPES, 4 * LEAST);
}

/// A collection is a sequence with RDF-array on: its variables are each a
/// `BIND`, its elements nothing, and one within another is matched within it.
#[test]
fn a_sequence_goes_as_deep_as_its_stack_allows() {
    const SEQUENCES: &[Shape] = &[
        ("a sequence in another", |n| group(format!("?s ?p {}", nest("( ", "?x", " )", n)))),
        ("a sequence's variables", |n| group(format!("?s ?p ( {} )", each(n + 1, |i| format!("?v{i}"))))),
        ("sequences", |n| group("?s ?p ( 1 ?x ... ) . ".repeat(n + 1))),
        ("SEQ( )", |n| filter(nest("SEQLEN(SEQ(", "?o", "))", n))),
        ("s[ ]", |n| filter(nest("?o[", "1", "]", n))),
        ("s[ + ]", |n| filter(format!("?o[{}]", chain("1", "+", n)))),
        ("UNNEST", |n| group(format!("?s ?p ?o {}", each(n, |i| format!("UNNEST(?o AS ?u{i})"))))),
    ];
    let mut bg = BeakGraph::open(testdata("appendix_a/appendixA.h5")).unwrap();
    bg.set_rdf_array(true);
    to_the_limit(&bg, SEQUENCES, LEAST);
    to_the_limit(&bg, SHAPES, LEAST);
}

/// What is long and not deep is let through: the rows of a `VALUES`, a list
/// of values, the triples of a template, a sequence of numbers, a comment, a string.
#[test]
fn a_long_query_is_not_a_deep_one() {
    let mut bg = BeakGraph::open(testdata("appendix_a/appendixA.h5")).unwrap();
    bg.set_rdf_array(true);
    let numbers = |n: usize| each(n, |i| format!("-{i}.5"));
    for (name, text) in [
        ("VALUES rows", group(format!("?s ?p ?o VALUES (?a ?b) {{ {} }}", "(-1 <http://e/x#('y')>) ".repeat(20_000)))),
        ("VALUES values", group(format!("VALUES ?o {{ {} }} ?s ?p ?o", numbers(20_000)))),
        ("IN", filter(format!("?o IN ({})", chain("-1", ", ", 20_000)))),
        ("IN of sequences", filter(format!("?o IN ({})", chain("SEQ(-1)", ", ", 5_000)))),
        ("NOT IN of sequences", filter(format!("?o NOT IN (1, {})", chain("SEQ(-1)", ", ", 5_000)))),
        ("CONCAT", filter(format!("CONCAT({}) = \"a\"", chain("STR(?p)", ", ", 500)))),
        ("SELECT", format!("SELECT {} {{ ?s ?p ?o }}", each(2_000, |i| format!("?v{i}")))),
        ("PREFIX", format!("{} {}", each(20_000, |i| format!("PREFIX p{i}: <http://e/{i}>")), group("?s ?p ?o".into()))),
        ("FROM NAMED", format!("SELECT * {} {{ ?s ?p ?o }}", each(20_000, |i| format!("FROM NAMED <http://e/{i}>")))),
        ("CONSTRUCT", format!("CONSTRUCT {{ {} }} WHERE {{ ?s ?p ?o }}", "?s ?p ?o . ".repeat(5_000))),
        ("a sequence", group(format!("?s ?p ( {} )", numbers(1_536)))),
        ("a comment", group(format!("?s ?p ?o # {}\n", "(".repeat(100_000)))),
        ("a string", filter(format!("?o = '{0}' || ?o = '''{0}\"'{0}''' || ?o = \"\"\"{0}\\\"\"\"\"", "(".repeat(100_000)))),
        ("an IRI", group(format!("?s <http://e/{}> ?o", "()".repeat(100)))),
    ] {
        assert!(taken(&bg, &text, true), "{name}");
    }
}

/// What is no query is read as far as it goes: what may be written again and
/// again, wherever it may stand, as few and as many times as may matter. An
/// error each, or a query, and never the end of the process.
#[test]
fn what_is_never_finished_is_an_error() {
    const PLACES: &[&str] =
        &["SELECT * { ?s ?p ?o FILTER(", "SELECT * { ?s ?p ", "SELECT * { ?s ", "SELECT * { ", "SELECT ", "ASK { ?s ?p ?o } ORDER BY ", ""];
    // But `!(`: `spargebra` reads what is in it twice, where it is wrong, and twice again what is in
    // that (TODO.md, Phase 18).
    const PIECES: &[&str] = &[
        "(",
        "{",
        "[",
        "<<",
        "<<(",
        "{| ?p ",
        "!",
        "-",
        "- ",
        "+ ",
        "!-",
        "^",
        "^(",
        "!^",
        "/",
        "|",
        "STR(",
        "EXISTS {",
        "NOT EXISTS {",
        "IF(1,",
        "COALESCE(1,",
        "<urn:f>(",
        "1 IN (",
        "1 + (",
        "1 + -",
        "1 = ",
        "?s[",
        "?s[1]",
        "?s[1...",
        "SEQ(",
        "[ ?p ",
        "( 1 ",
        "( ... ",
        "?s ?p (",
        "?s ?p [ ?p ",
        "<< ?s ?p ",
        "OPTIONAL {",
        "MINUS {",
        "GRAPH ?g {",
        "SERVICE <urn:s> {",
        "LATERAL {",
        "{ } UNION {",
        "{ SELECT * {",
        "{ SELECT (",
        "SELECT * {",
        "VALUES ?v {",
        "VALUES (?v) { (",
        "BIND(",
        "UNNEST(",
        "FILTER(",
        "FILTER EXISTS {",
        "(1 AS ?v) ",
        "?v ",
        "<urn:a> ",
        "<urn:a>/",
        "DESC(",
        "COUNT(",
        "GROUP BY (",
        ") ",
        "} ",
        "] ",
        ", ",
        ". ",
        "; ",
        "' ",
        "\"\"\" ",
        "# ",
        "<",
        "\\u0028",
    ];
    let bg = BeakGraph::open(testdata("appendix_a/appendixA.h5")).unwrap();
    let next = AtomicUsize::new(0);
    std::thread::scope(|scope| {
        for _ in 0..8 {
            scope.spawn(|| {
                loop {
                    let i = next.fetch_add(1, Ordering::Relaxed);
                    let Some(place) = PLACES.get(i / PIECES.len()) else { break };
                    let piece = PIECES[i % PIECES.len()];
                    // With RDF-array off it is tried with it on as well, once refused.
                    on(bg.query_stack() / 4 * 3, || {
                        for n in [15, 30, 60, 200, 400, 800, 1_600, 6_000, 16_000] {
                            let text = format!("{place}{}", piece.repeat(n));
                            if let Err(e) = bg.parse_query(&text)
                                && e.to_string().contains("too deep")
                            {
                                break; // so is what is longer
                            }
                        }
                    });
                }
            });
        }
    });
}

/// `spargebra` reads a character at a time: what the grammar takes for one
/// token - `<'>`, an IRI; a long string whose quotes run on - it may read as
/// two, and the brackets that follow as brackets where they are a string's
/// here. Such a query, long enough to matter, is an error, and so is one that
/// does not lex.
#[test]
fn brackets_hidden_from_the_tokens_are_not_read() {
    let bg = BeakGraph::open(testdata("appendix_a/appendixA.h5")).unwrap();
    let deep = nest("(", "1", ")", 20_000);
    for text in [
        format!("SELECT * {{ ?s ?p ?o FILTER(?a<'>') FILTER({deep})#' }}"),
        format!("SELECT * {{ ?s ?p ( \"\"\"a\"\"\"\" x\" {deep} \" ) }}"),
        format!("SELECT * {{ ?s ?p ?o FILTER(?a<{deep}>?b) }}"),
        format!("SELECT * {{ ?s ?p ?o FILTER({deep}) FILTER(?o = \"open) }}"),
        format!("SELECT * {{ ?s ?p ?o FILTER({deep}) ` }}"),
        format!("SELECT * {{ ?s ?p ?o FILTER{}", "(".repeat(100_000)),
        format!("SELECT * {{ ?s ?p ?o FILTER {}", "!".repeat(1_000_000)),
        "{".repeat(1_000_000),
        format!("SELECT * {{ ?s ?p ?o FILTER(1{}) ", "+1".repeat(500_000)),
        format!("SELECT * {{ ?s ?p ?o {} ", "OPTIONAL {} ".repeat(80_000)),
    ] {
        on(bg.query_stack(), || assert!(bg.parse_query(&text).is_err()));
    }
}
