//! A query that would compute, hold or plan for long is stopped by its
//! switch, or refused; one that asks the same of little is answered as ever.
#![cfg(feature = "sparql")]

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use beakgraph::BeakGraph;
use beakgraph::sparql::{Answer, Cancellation, QueryOptions, QueryResults, QueryResultsFormat};

fn testdata(path: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../testdata").join(path)
}

fn scratch(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join("beakgraph-tests").join(format!("limits-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn store(name: &str, source: &str) -> BeakGraph {
    let dir = scratch(name);
    std::fs::write(dir.join("a.trig"), source).unwrap();
    beakgraph::convert::convert_with(&[&dir.join("a.trig")], None, &dir.join("a.h5"), None, &beakgraph_tests::with_sequences()).unwrap();
    BeakGraph::open(dir.join("a.h5")).unwrap().with_query_stack(STACK)
}

fn each(n: usize, between: &str, f: impl Fn(usize) -> String) -> String {
    (0..n).map(f).collect::<Vec<_>>().join(between)
}

/// The stack these queries have, some of them deep for a debug build's.
const STACK: usize = 64 << 20;

/// The answer of `query` as CSV, or why there is none.
fn answer(bg: &BeakGraph, query: &str, options: &QueryOptions) -> Result<String, String> {
    let made = || {
        let parsed = bg.parse_query(query).map_err(|e| e.to_string())?;
        let mut out = Vec::new();
        bg.evaluate_then(&parsed, options, None, |a| a?.write(QueryResultsFormat::Csv, &mut out)).map_err(|e| e.to_string())?;
        Ok(String::from_utf8(out).unwrap().replace("\r\n", "\n"))
    };
    std::thread::scope(|scope| {
        let thread = std::thread::Builder::new().stack_size(STACK + (4 << 20)).spawn_scoped(scope, made).unwrap();
        thread.join().unwrap_or_else(|e| std::panic::resume_unwind(e))
    })
}

fn open(path: &str) -> BeakGraph {
    BeakGraph::open(testdata(path)).unwrap().with_query_stack(STACK)
}

fn csv(bg: &BeakGraph, query: &str) -> String {
    answer(bg, query, &QueryOptions::default()).unwrap_or_else(|e| panic!("{query:.200}: {e}"))
}

fn stopped_by(cancel: Cancellation) -> QueryOptions {
    let mut options = QueryOptions::default();
    options.cancellation = Some(cancel);
    options
}

/// `query` stopped by a switch thrown after `after`, and how long after it was.
fn stopped(bg: &BeakGraph, query: &str, after: Duration) -> (String, Duration) {
    let switch = Cancellation::new();
    let thrown = switch.clone();
    let timer = std::thread::spawn(move || {
        std::thread::sleep(after);
        thrown.cancel();
        Instant::now()
    });
    let why = answer(bg, query, &stopped_by(switch)).expect_err("it has no end");
    let ended = Instant::now();
    (why, ended.saturating_duration_since(timer.join().unwrap()))
}

/// Joins of solutions that bind nothing copied no term, which is where the
/// switch is looked at, and ran on: each of these for longer than a day.
#[test]
fn solutions_that_bind_nothing_are_stopped() {
    let bg = open("appendix_a/appendixA.h5");
    let undefined = |v: usize| format!("VALUES ?v{v} {{ {} }}", "UNDEF ".repeat(300));
    let empty = |_: usize| format!("{{ {} }}", vec!["{}"; 40].join(" UNION "));
    let unbound = |v: usize| format!("{{ SELECT ?z{v} {{ ?s ?p ?o }} }}");
    let count = |block: String| format!("SELECT (COUNT(*) AS ?n) {{ {block} }}");
    let endless = [
        count(each(6, " ", undefined)),
        count(each(12, " ", empty)),
        count(each(14, " ", unbound)),
        count(each(6, " ", |v| format!("OPTIONAL {{ {} }}", undefined(v)))),
        count(format!("{} {} {} {}", undefined(0), empty(0), each(6, " ", unbound), each(3, " ", undefined))),
        count(format!("?s ?p ?o FILTER NOT EXISTS {{ {} FILTER(?v0 = 1) }}", each(6, " ", undefined))),
        count(format!("?s ?p ?o MINUS {{ VALUES ?s {{ 1 }} {} FILTER(?v0 = 1) }}", each(6, " ", undefined))),
        count(format!("GRAPH ?g {{ {} }}", each(6, " ", undefined))),
        format!("SELECT * {{ {} }} ORDER BY ?v1", each(6, " ", undefined)),
        format!("SELECT DISTINCT * {{ {} }}", each(6, " ", undefined)),
        format!("ASK {{ {} FILTER(?v0 = 1) }}", each(6, " ", undefined)),
        format!("CONSTRUCT {{ ?v0 a ?v1 }} {{ {} }}", each(6, " ", undefined)),
        format!("DESCRIBE ?v0 {{ {} }}", each(6, " ", undefined)),
    ];
    std::thread::scope(|scope| {
        for query in &endless {
            let bg = &bg;
            scope.spawn(move || {
                let (why, late) = stopped(bg, query, Duration::from_millis(300));
                assert!(why.contains("cancelled") && late < Duration::from_secs(5), "{query:.120}: {why} after {late:?}");
                let few = Cancellation::after(1_000_000);
                assert!(answer(bg, query, &stopped_by(few.clone())).is_err() && few.is_spent(), "{query:.120}");
            });
        }
    });
}

/// What is done to stop them is not seen in an answer.
#[test]
fn solutions_that_bind_nothing_are_answered_as_ever() {
    let bg = store("nothing", "@prefix : <http://e/> . :a :p 1 . :b :p 2 . :g { :c :p 3 }");
    let two = |v: usize| format!("VALUES ?v{v} {{ UNDEF UNDEF }}");
    let twos = each(3, " ", two);
    let n = |block: &str| {
        let whole = csv(&bg, &format!("SELECT (COUNT(*) AS ?n) {{ {block} }}"));
        whole.lines().nth(1).unwrap().parse::<u64>().unwrap()
    };
    assert_eq!(n(&twos), 8);
    assert_eq!(n("{ {} UNION {} UNION {} } { {} UNION {} }"), 6);
    assert_eq!(n("{ SELECT ?x { ?s ?p ?o } } { SELECT ?y { ?s ?p ?o } }"), 4);
    assert_eq!(n(&format!("{twos} ?s ?p ?o")), 16);
    assert_eq!(n(&format!("?s ?p ?o MINUS {{ {twos} }}")), 2);
    // One that shares no variable takes nothing, and is not evaluated: this one has no end.
    let undefined = |v: usize| format!("VALUES ?v{v} {{ {} }}", "UNDEF ".repeat(300));
    assert_eq!(n(&format!("?s ?p ?o MINUS {{ {} FILTER(?v0 = 1) }}", each(6, " ", undefined))), 2);
    // Two hidden variables would make a MINUS take what it does not: it takes only what shares a variable.
    assert_eq!(n(&format!("{twos} MINUS {{ {twos} }}")), 8);
    assert_eq!(n(&format!("?s ?p ?o FILTER EXISTS {{ {twos} }}")), 2);
    assert_eq!(n(&format!("GRAPH ?g {{ {twos} }}")), 8);
    assert_eq!(n(&format!("{} OPTIONAL {{ {} }}", two(0), two(1))), 4);
    let distinct = |block: &str| csv(&bg, &format!("SELECT (COUNT(DISTINCT *) AS ?n) {{ {block} }}"));
    assert_eq!(distinct(&twos), "n\n1\n");
    assert_eq!(distinct(&format!("{{ {twos} }} UNION {{}}")), "n\n1\n");
    assert_eq!(distinct(&format!("{{ {twos} }} UNION {{ ?s ?p ?o }}")), "n\n3\n");
    assert_eq!(csv(&bg, &format!("SELECT * {{ {twos} }}")), format!("v0,v1,v2\n{}", ",,\n".repeat(8)));
    assert_eq!(csv(&bg, &format!("SELECT DISTINCT * {{ {twos} }}")), "v0,v1,v2\n,,\n");
    assert_eq!(
        csv(&bg, &format!("SELECT * {{ {{ SELECT DISTINCT * {{ {twos} }} }} ?s :p 1 }}").replace(":p", "<http://e/p>")).lines().count(),
        2
    );
    let built = bg.query(&format!("CONSTRUCT {{ ?s <urn:n> ?o }} {{ {twos} ?s ?p ?o }}")).unwrap();
    let QueryResults::Graph(triples) = built else { panic!("a graph") };
    assert_eq!(triples.count(), 16);
}

/// `CONCAT` of a text with itself, again and again, was not looked at before
/// it filled memory; nor was a `REPLACE`, one step whatever it makes.
#[test]
fn a_text_is_no_longer_than_a_term_may_be() {
    let bg = open("appendix_a/appendixA.h5");
    let twice = |n: usize| each(n, " ", |i| format!("BIND(CONCAT(?v{i}, ?v{i}) AS ?v{})", i + 1));
    let doubled = |n: usize| format!("SELECT (STRLEN(?v{n}) AS ?n) {{ BIND(\"xx\" AS ?v0) {} }}", twice(n));
    assert_eq!(csv(&bg, &doubled(15)), "n\n65536\n");
    let why = answer(&bg, &doubled(40), &QueryOptions::default()).unwrap_err();
    assert!(why.contains("more than the 268435456 a term may take"), "{why}");
    // Counted as steps, and looked at, by its length: 2 MB is more than 30,000 steps.
    let few = Cancellation::after(20_000);
    assert!(answer(&bg, &doubled(20), &stopped_by(few.clone())).is_err() && few.is_spent());
    let enough = Cancellation::after(400_000);
    assert_eq!(answer(&bg, &doubled(20), &stopped_by(enough)).unwrap(), "n\n2097152\n");

    let replaced = |n: usize, with: &str| format!("SELECT (STRLEN(REPLACE(\"{}\", \"x\", \"{with}\")) AS ?n) {{}}", "x".repeat(n));
    assert_eq!(csv(&bg, &replaced(300, &"y".repeat(300))), "n\n90000\n");
    for with in ["y".repeat(30_000), "$0yy".repeat(15_000), "$0".repeat(30_000)] {
        let query = replaced(30_000, &with).replace("\"x\"", if with.ends_with("$0") { "\"x+\"" } else { "\"x\"" });
        let why = answer(&bg, &query, &QueryOptions::default()).unwrap_err();
        assert!(why.contains("more than the 268435456 a term may take"), "{with:.20}: {why}");
        let few = Cancellation::after(100_000);
        assert!(answer(&bg, &query, &stopped_by(few.clone())).is_err() && few.is_spent(), "{with:.20}");
    }
}

/// `REPLACE` is ours, for that and for how what it puts in is read, which is
/// XPath's way and the reference's (`testdata/java/replace.txt` has more).
#[test]
fn replace_answers_as_the_reference_does() {
    let bg = store("replace", "@prefix : <http://e/> . :a :p \"abab\", \"abab\"@en, \"abab\"@en--ltr, 5, :i, \"abab\"^^:t .");
    let of = |arguments: &str| {
        let all = csv(&bg, &format!("SELECT ?o ?r {{ ?s ?p ?o BIND(REPLACE(?o, {arguments}) AS ?r) }}"));
        let mut rows: Vec<String> = all.lines().skip(1).map(|l| l.split_once(',').unwrap().1.to_owned()).collect();
        rows.sort();
        rows
    };
    assert_eq!(of("'b', 'X'"), ["", "", "", "aXaX", "aXaX", "aXaX"]);
    assert_eq!(of("'B', 'X', 'i'"), ["", "", "", "aXaX", "aXaX", "aXaX"]);
    assert_eq!(of("'(a)(b)', '$2$1'")[3..], ["baba", "baba", "baba"]);
    assert_eq!(of("'z', 'X'")[3..], ["abab", "abab", "abab"]);
    // `$12` is the group 1 and a 2 where there is no twelfth, and a group there is none of is nothing.
    assert_eq!(of("'(a)(b)', '$12'")[3..], ["a2a2", "a2a2", "a2a2"]);
    assert_eq!(of("'b', '<$1>'")[3..], ["a<>a<>", "a<>a<>", "a<>a<>"]);
    assert_eq!(of("'b', '\\\\$1'")[3..], ["a$1a$1", "a$1a$1", "a$1a$1"]);
    // With the flag `q` all of it stands for itself.
    assert_eq!(of("'b', '$1\\\\', 'q'")[3..], ["a$1\\a$1\\", "a$1\\a$1\\", "a$1\\a$1\\"]);
    // A `$` before no digit, a backslash before neither: an error, whether the pattern is found or not.
    for wrong in ["'b', '$'", "'b', '$x'", "'(?<x>b)', '${x}'", "'b', '\\\\'", "'b', '\\\\n'", "'z', '$'"] {
        assert_eq!(of(wrong), [""; 6], "{wrong}");
    }
    assert_eq!(of("'z', '$1'")[3..], ["abab", "abab", "abab"]);
    // A pattern, a replacement or flags that are none: an error.
    for wrong in ["CONCAT('(', ''), 'X'", "5, 'X'", "'b', 5", "'b', 'X', CONCAT('w', '')", "'b'@en, 'X'"] {
        assert_eq!(of(wrong), [""; 6], "{wrong}");
    }
    // Written in the query, a pattern or flags that are none are an error of the query, evaluated or not.
    for wrong in ["REPLACE(?o, '(', 'X')", "REPLACE(?o, 'b', 'X', 'w')", "REGEX(?o, '[')", "false && REGEX(?o, 'b', 'w')"] {
        let why =
            answer(&bg, &format!("ASK {{ ?s :none ?o FILTER({wrong}) }}").replace(":none", "<http://e/none>"), &QueryOptions::default());
        assert!(why.as_ref().is_err_and(|why| why.contains("of REGEX")), "{wrong}: {why:?}");
    }
    let tag = |f: &str| csv(&bg, &format!("SELECT ({f}(REPLACE('ab'@en--ltr, 'b', 'c')) AS ?x) {{}}"));
    assert_eq!((tag("LANG"), tag("LANGDIR"), tag("STR")), ("x\nen\n".into(), "x\nltr\n".into(), "x\nac\n".into()));
    let query = "SELECT * { ?s ?p ?o FILTER(isLiteral(?o) && REPLACE(STR(?o), CONCAT('a', 'b'), '') = '') }";
    assert_eq!(csv(&bg, query).lines().count(), 1 + 4);
}

/// The check a switch is given is asked as the evaluation goes, on every
/// thread, and stops it; one never true changes nothing.
#[test]
fn a_switch_asks_what_it_is_told_to() {
    let bg = open("sparql/sq.h5");
    let product = "SELECT * { ?a ?b ?c . ?d ?e ?f . ?g ?h ?i . ?j ?k ?l . ?m ?n ?o }";
    let count = "SELECT (COUNT(*) AS ?n) { ?a ?b ?c . ?d ?e ?f . ?g ?h ?i BIND(STRLEN(STR(?a)) AS ?z) FILTER(?z > 0) }";
    for (query, one_thread) in [(product, true), (product, false), (count, true), (count, false)] {
        let asked = Arc::new(AtomicUsize::new(0));
        let check = |most: usize| {
            let asked = Arc::clone(&asked);
            asked.store(0, Ordering::Relaxed);
            move || asked.fetch_add(1, Ordering::Relaxed) >= most
        };
        let switch = Cancellation::new().with_check(check(50));
        let mut options = stopped_by(switch.clone());
        options.one_thread = one_thread;
        let why = answer(&bg, query, &options).unwrap_err();
        assert!(why.contains("cancelled") && switch.is_cancelled() && !switch.is_spent(), "{query}: {why}");
        assert!((51..51 + 64).contains(&asked.load(Ordering::Relaxed)), "{query}: {}", asked.load(Ordering::Relaxed));
    }
    let never = stopped_by(Cancellation::after(u64::MAX).with_check(|| false));
    assert_eq!(answer(&bg, count, &never).unwrap(), "n\n19683\n");
    // What it holds is the caller's to tell: here, no more than 1,000 looks after steps enough for all.
    let spent = Cancellation::after(5_000).with_check(|| false);
    assert!(answer(&bg, count, &stopped_by(spent.clone())).is_err() && spent.is_spent());
}

/// Each of these planned, or was parsed, for longer than any time limit
/// allows, a limit that is looked at only once there is something to stop.
#[test]
fn a_short_query_is_planned_in_a_short_time() {
    let bg = store("short", "@prefix : <http://e/> . :a :p 1 . :b :p 2 . :g { :c :p 3 } :h { :d :p 4 }");
    let within = |n: usize, open: &str, inner: &str, close: &str| format!("{}{inner}{}", open.repeat(n), close.repeat(n));
    let filter = |e: String| format!("SELECT ?o {{ ?s ?p ?o FILTER({e}) }} ORDER BY ?o");
    let grouped = |n: usize| {
        let groups = (0..n).fold("?s ?p ?o".to_owned(), |g, i| format!("{{ SELECT ?s (COUNT(*) AS ?n{i}) {{ {g} }} GROUP BY ?s }}"));
        format!("SELECT ?s {{ {groups} }} ORDER BY ?s")
    };
    let sums = |n: usize| each(n, " ", |i| format!("(?v{i} + ?v{i} AS ?v{})", i + 1));
    let graphs = |n: usize| format!("SELECT (COUNT(*) AS ?n) {{ {} }}", within(n, "GRAPH ?g { ", "?s ?p ?o", " }"));
    let chained = |n: usize| graphs(n).replace("GRAPH ?g { ", "GRAPH ?g { ?s ?p ?o MINUS { ?s <urn:none> 1 } ");
    let read = |n: usize| graphs(n).replace("GRAPH ?g { ", "GRAPH ?g { ?s ?p ?o FILTER NOT EXISTS { ?s <urn:none> 1 } ");
    let chosen = |n: usize| (0..n).fold("?o".to_owned(), |e, _| format!("IF({e} = ?p, ?s, ?o)"));
    let answered = [
        // Comparisons of comparisons: a boolean is no date, and is not compared as one.
        (filter(within(40, "(", "?o", " = 1)") + " = true"), "o\n"),
        (filter(within(40, "!(", "?o = 1", ")")), "o\n1\n"),
        (filter(chosen(4) + " = 2"), "o\n2\n"),
        (grouped(8), "s\nhttp://e/a\nhttp://e/b\n"),
        (graphs(8), "n\n2\n"),
        (graphs(100), "n\n2\n"),
        (chained(60), "n\n2\n"),
        (read(6), "n\n2\n"),
        ("SELECT (?a + ?a AS ?b) (?b + ?b AS ?c) { BIND(1 AS ?a) }".to_owned(), "b,c\n2,4\n"),
    ];
    let refused = [
        (filter(chosen(30) + " = 2"), "its comparisons within one another"),
        (grouped(40), "with a GROUP BY within one another"),
        (read(40), "its GRAPH ?g within one another"),
        (format!("SELECT * {{ ?s ?p ?o FILTER({}", "!(".repeat(60)), "error at"),
        (filter(within(60, "!(", "?o = ", ")")), "error at"),
        (filter(within(60, "!(DISTINCT ", "?o", ")")), "error at"),
        (filter(within(60, "!STR(", "?o ?o", ")")), "error at"),
        (format!("SELECT * {{ ?s ?p ?o FILTER({}!", "!(".repeat(60)), "error at"),
        (format!("SELECT * {{ ?s ?p ?o FILTER <urn:f>({}", "!(".repeat(60)), "error at"),
        (format!("SELECT * {{ {{ SELECT ({} AS ?x) {{ ?s ?p ?o }} }} }}", within(60, "!(", "?o ?o", ")")), "error at"),
        (format!("SELECT * {{ ?s ?p ?o }} ORDER BY {}", within(60, "!(", "?o ?o", ")")), "error at"),
        (format!("SELECT ?s {{ ?s ?p ?o }} GROUP BY ?s HAVING ({})", within(60, "!(", "?s ?s", ")")), "error at"),
        (filter(within(60, "! ( ", "EXISTS { ?s !(<urn:a>|^<urn:b>)/!() ?o . ?s !(<urn:a>) } ", ")")), "error at"),
        // Wrong for the bracket it lacks: writing each sum into the next does not make it right.
        (format!("SELECT {} {{ BIND(1 AS ?v0)", sums(60)), "error at"),
    ];
    for (query, expected) in answered.iter().map(|(q, a)| (q, Ok(*a))).chain(refused.iter().map(|(q, w)| (q, Err(*w)))) {
        let began = Instant::now();
        let given = answer(&bg, query, &QueryOptions::default());
        match (&given, expected) {
            (Ok(given), Ok(expected)) => assert_eq!(given, expected, "{query:.200}"),
            (Err(why), Err(expected)) => assert!(why.contains(expected), "{query:.200}: {why}"),
            _ => panic!("{query:.200}: {given:?}"),
        }
        assert!(began.elapsed() < Duration::from_secs(20), "{query:.200}: {:?}", began.elapsed());
    }
    // Factors of ten were taken out one at a time.
    let (began, small) = (Instant::now(), format!("0.{}1", "0".repeat(100_000)));
    assert_eq!(csv(&bg, &format!("SELECT ({small} / 1 AS ?x) {{}}")), format!("x\n{small}\n"));
    assert!(began.elapsed() < Duration::from_secs(20), "{:?}", began.elapsed());
}

/// A `!` where it may stand is read as it is in a query read twice for it
/// (`syntax::parse`), a path's among them.
#[test]
fn a_query_of_many_nots_is_read() {
    let bg = store("nots", "@prefix : <http://e/> . :a :p 1 ; :q :b . :b :q 2 .");
    let deep = |inner: &str| format!("PREFIX : <http://e/> SELECT ?s {{ ?s ?p ?o FILTER({}{inner}{}) }}", "!(".repeat(20), ")".repeat(20));
    for (inner, rows) in [
        ("?o = 1", 1),
        ("!!(?o = 1)", 1),
        ("! ! !(?o = 1)", 2),
        ("!isIRI(?o) && !EXISTS { ?s :nothing ?x }", 2),
        ("!NOT EXISTS { ?s !(:p|:q) ?x }", 0),
        ("!NOT EXISTS { ?s :q/!(:p) ?x }", 2),
        ("!NOT EXISTS { ?s (!(:p)/!(^:p|:x)) ?x }", 3),
        ("!NOT EXISTS { ?s !:p ?x }", 3),
        ("!NOT EXISTS { ?s (!:p/!:q) ?x }", 0),
        ("!NOT EXISTS { ?s (!^:p) ?x }", 1),
        ("!NOT EXISTS { ?s (!a/!:p) ?x }", 2),
        ("!NOT EXISTS { ?s (!:p|!(:q)) ?x FILTER(!(!(?x = :b))) }", 2),
        ("!NOT EXISTS { SELECT ?s (!(!(COUNT(*) > 1)) AS ?n) { ?s ?p ?x } GROUP BY ?s HAVING (!(!(COUNT(*) > 1))) }", 2),
        ("<http://www.w3.org/2001/XMLSchema#boolean>(!(?o = 1))", 2),
        ("!(?o != 1)", 1),
        ("?o IN (!false, !(!(true)), 1)", 1),
        ("!-?o", 0),
        ("!'!(' && true", 0),
        ("!(!<http://e/f>(?o))", 0),
        ("!(?o = 1 # !((\n)", 2),
    ] {
        assert_eq!(csv(&bg, &deep(inner)).lines().count() - 1, rows, "{inner}");
    }
}

/// A pattern with several gaps against a long sequence has as many matches as
/// there are places for them: it is stopped as it finds them.
#[test]
fn the_places_of_a_sequence_patterns_gaps_are_stopped() {
    let ones = "1 ".repeat(120);
    let mut bg = store("gaps", &format!("@prefix : <http://e/> . :a :p ( {} ) . :b :q ( {ones} ) .", each(120, " ", |i| i.to_string())));
    bg.set_rdf_array(true);
    assert_eq!(csv(&bg, "SELECT ?x { ?s ?p ( ... 7 ?x ... ) }"), "x\n8\n");
    let gaps = |n: usize| format!("SELECT (COUNT(*) AS ?n) {{ ?s <http://e/p> ( {} ... ) }}", each(n, " ", |i| format!("... ?x{i}")));
    assert_eq!((csv(&bg, &gaps(1)), csv(&bg, &gaps(2))), ("n\n120\n".into(), "n\n7140\n".into()));
    // Between constants nothing is bound, and so nothing copied, wherever they are found.
    let ones = |n: usize, last: &str| format!("SELECT (COUNT(*) AS ?n) {{ <http://e/b> <http://e/q> ( {}{last} ) }}", "... 1 ".repeat(n));
    assert_eq!((csv(&bg, &ones(2, "...")), csv(&bg, &ones(2, "... 2"))), ("n\n7140\n".into(), "n\n0\n".into()));
    for endless in [gaps(9), ones(9, "... 2")] {
        let (why, late) = stopped(&bg, &endless, Duration::from_millis(300));
        assert!(why.contains("cancelled") && late < Duration::from_secs(5), "{endless}: {why} after {late:?}");
    }
}

/// The members of a container that RDF/XML writes as `rdf:li` are those from
/// `rdf:_1` on, as many as there are in a row; one far off held a table as
/// long as its number, 6.4 GB.
#[test]
fn a_containers_far_member_is_written() {
    use beakgraph::term::Term;
    let rdf = "http://www.w3.org/1999/02/22-rdf-syntax-ns#";
    let written = |members: &[u32]| {
        let member = |n: &u32| (Term::iri("urn:a"), Term::iri(format!("{rdf}_{n}")), Term::iri(format!("urn:m{n}")));
        let triples: Vec<_> = members.iter().map(member).collect();
        let mut out = Vec::new();
        beakgraph::export::write_graph_rdfxml(&triples, &[("rdf".into(), rdf.into())], &mut out).unwrap();
        String::from_utf8(out).unwrap()
    };
    let parts = |text: &str| (text.matches("<rdf:li ").count(), text.matches("<rdf:_").count());
    assert_eq!(parts(&written(&[2_000_000_000])), (0, 1));
    assert_eq!(parts(&written(&[3, 1, 2, 5, 2_147_483_647])), (3, 2));
    assert_eq!(parts(&written(&[2, 3])), (0, 2));
}

/// `DESCRIBE` of very many resources takes no longer for each than for one,
/// and its switch stops it where it reads what they are described with.
#[test]
fn a_large_description_is_made_and_stopped() {
    let resources = |n: usize| each(n, "\n", |i| format!("<http://e/{i}> <http://e/p> \"{i}\" ."));
    let told = |e: spareval::QueryEvaluationError| beakgraph::Error::Query(e.to_string());
    let count = |bg: &BeakGraph, query: &str, options: &QueryOptions| {
        bg.evaluate_then(&bg.parse_query(query).unwrap(), options, None, |a| match a? {
            Answer::Results(QueryResults::Graph(mut triples)) => triples.try_fold(0, |n, triple| triple.map(|_| n + 1)).map_err(told),
            Answer::Results(QueryResults::Solutions(mut rows)) => rows.try_fold(0, |n, row| row.map(|_| n + 1)).map_err(told),
            _ => panic!("triples or solutions"),
        })
        .map_err(|e: beakgraph::Error| e.to_string())
    };
    let (describe, select) = ("DESCRIBE ?s { ?s ?p ?o }", "SELECT ?s { ?s ?p ?o }");
    let many = store("describe", &resources(60_000));
    let began = Instant::now();
    assert_eq!(count(&many, describe, &QueryOptions::default()).unwrap(), 60_000);
    assert!(began.elapsed() < Duration::from_secs(12), "{:?}", began.elapsed());
    // The steps a query takes: past those of its solutions, one or more for each it describes and each triple of it.
    let few = store("described", &resources(2_000));
    let steps = |query: &str| {
        let (mut stopped, mut enough) = (0, 1 << 20);
        while enough - stopped > 64 {
            let most = (stopped + enough) / 2;
            if count(&few, query, &stopped_by(Cancellation::after(most))).is_ok() { enough = most } else { stopped = most }
        }
        enough
    };
    let (described, selected) = (steps(describe), steps(select));
    assert!((selected + 6_000..selected + 40_000).contains(&described), "{described} {selected}");
}

/// A sort is made before the evaluator has an explanation to give: stopped in
/// it, a query is told by its plan all the same.
#[test]
fn a_query_stopped_is_explained() {
    let bg = store("explained", &each(2_000, "\n", |i| format!("<http://e/{i}> <http://e/p> \"{i}\" .")));
    let explained = |query: &str, most: u64| {
        let began = Instant::now();
        let plan = bg.explain(&bg.parse_query(query).unwrap(), &stopped_by(Cancellation::after(most))).map_err(|e| e.to_string());
        assert!(began.elapsed() < Duration::from_secs(10), "{query}: {:?}", began.elapsed());
        plan
    };
    let sorted = "SELECT ?a ?b { ?a ?p ?x . ?b ?q ?y } ORDER BY ?x ?y";
    let plan = explained(sorted, 100_000).unwrap();
    assert!(plan.contains("Sort(") && plan.contains("stopped before its first row") && plan.contains("cancelled"), "{plan}");
    assert!(plan.contains("number of results: 0") && !plan.contains("number of results: 2000"), "{plan}");
    let plan = explained("SELECT ?a ?b { ?a ?p ?x . ?b ?q ?y }", 100_000).unwrap();
    assert!(plan.contains("number of results") && plan.contains("\nstopped: "), "{plan}");
    let plan = explained("SELECT ?a { ?a ?p ?x } ORDER BY ?x", 1 << 30).unwrap();
    assert!(plan.contains("Sort(") && !plan.contains("stopped"), "{plan}");
    // One that reads nothing.
    let rows = "0 ".repeat(300);
    let computes = format!("SELECT * {{ VALUES ?a {{ {rows} }} VALUES ?b {{ {rows} }} VALUES ?c {{ {rows} }} }} ORDER BY ?a");
    let plan = explained(&computes, 100_000).unwrap();
    assert!(plan.contains("Sort(") && plan.contains("stopped before its first row"), "{plan}");
}

/// A geometry collection within a geometry collection, and so on for as long
/// as its text goes: 50,000 ended the process, in a query and in a build.
#[test]
fn nested_geometry_collections_are_read() {
    const DEEP: usize = 100_000;
    let nested = |point: &str| format!("{}{point}{}", "GEOMETRYCOLLECTION(".repeat(DEEP), ")".repeat(DEEP));
    let prefixes = "PREFIX geo: <http://www.opengis.net/ont/geosparql#> PREFIX geof: <http://www.opengis.net/def/function/geosparql/> ";
    let meets = |point: &str, other: &str| {
        let query =
            format!("{prefixes} SELECT (geof:sfIntersects(\"{}\"^^geo:wktLiteral, \"{other}\"^^geo:wktLiteral) AS ?x) {{}}", nested(point));
        csv(&open("sparql/sq.h5"), &query)
    };
    let square = "POLYGON((0 0, 10 0, 10 10, 0 10, 0 0))";
    assert_eq!((meets("POINT(5 5)", square), meets("POINT(50 5)", square)), ("x\ntrue\n".into(), "x\nfalse\n".into()));
    let dir = scratch("nested-wkt");
    let feature = |n: usize, wkt: &str| format!("<http://e/f{n}> geo:asWKT \"{wkt}\"^^geo:wktLiteral .\n");
    let source = format!("@prefix geo: <http://www.opengis.net/ont/geosparql#> .\n{}{}", feature(1, &nested(square)), feature(2, square));
    std::fs::write(dir.join("a.ttl"), source).unwrap();
    let mut options = beakgraph::convert::BuildOptions::default();
    options.spatial = true;
    beakgraph::convert::convert_with(&[&dir.join("a.ttl")], None, &dir.join("a.h5"), None, &options).unwrap();
    let bg = BeakGraph::open(dir.join("a.h5")).unwrap().with_query_stack(STACK);
    let found =
        format!("{prefixes} SELECT ?f {{ ?f geo:asWKT ?w FILTER(geof:sfIntersects(?w, \"POINT(5 5)\"^^geo:wktLiteral)) }} ORDER BY ?f");
    assert_eq!(csv(&bg, &found), "f\nhttp://e/f1\nhttp://e/f2\n");
}
