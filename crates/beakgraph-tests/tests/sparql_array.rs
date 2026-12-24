//! SPARQL-array: the rdf-array contrib suite's SPARQL tests over stores built
//! here (`testdata/sparql-array`, from rdf-tests-contrib, branch `rdf-undef`,
//! commit `3f13149e`, by way of the reference's copy).
//!
//! Every query evaluation test runs over a store built from its data, and
//! its answer must be the expected one, term for term, blank nodes up to
//! their labels, rows in order where the query orders them - as the
//! reference's `RdfArrayContribSuiteTest` holds the reference, which passes
//! them all. The results-format tests hold what our writers write; a syntax
//! test is parsed, or refused.

#![cfg(feature = "sparql")]

use std::collections::{BTreeSet, HashMap};
use std::path::{Path, PathBuf};

use beakgraph::arrays::ArrayOptions;
use beakgraph::ingest::Normalizer;
use beakgraph::rdf::Syntax;
use beakgraph::sparql::{QueryOptions, QueryResults, QueryResultsFormat, sequence_of, write_results};
use beakgraph::writer::StoreBuilder;
use beakgraph::{BeakGraph, Term};
use beakgraph_tests::reading_sequences;
use oxrdf as ox;
use serde_json::Value;

const BASE: &str = "https://w3c.github.io/rdf-tests/contrib/sparql/";
const MF: &str = "http://www.w3.org/2001/sw/DataAccess/tests/test-manifest#";
const QT: &str = "http://www.w3.org/2001/sw/DataAccess/tests/test-query#";

fn root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../testdata/sparql-array")
}

fn url_of(path: &Path) -> String {
    let relative = path.strip_prefix(root()).unwrap();
    let segments: Vec<String> = relative.components().map(|c| c.as_os_str().to_string_lossy().into_owned()).collect();
    format!("{BASE}{}", segments.join("/"))
}

fn path_of(url: &str) -> PathBuf {
    root().join(url.strip_prefix(BASE).unwrap_or_else(|| panic!("not a document of the suite: {url}")))
}

/// A term as answers are compared: a sequence with its elements, `None` a slot.
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
enum T {
    Iri(String),
    Blank(String),
    Literal(String, String, Option<String>),
    Triple(Box<[T; 3]>),
    Seq(Vec<Option<T>>),
}

impl T {
    fn of_store(term: &Term) -> T {
        match term {
            Term::Iri(i) => T::Iri(i.to_string()),
            Term::Blank(b) => T::Blank(b.to_string()),
            Term::Literal(l) => T::Literal(
                l.lexical().to_owned(),
                if l.language().is_some() { String::new() } else { l.datatype().to_owned() },
                l.language().map(|t| t.to_ascii_lowercase()),
            ),
            Term::Triple(t) => T::Triple(Box::new([T::of_store(&t.subject), T::of_store(&t.predicate), T::of_store(&t.object)])),
            Term::Sequence(e) => T::Seq(e.iter().map(|x| x.as_ref().map(T::of_store)).collect()),
            _ => unreachable!("a kind of term this test does not know"),
        }
    }

    fn of_ox(term: &ox::Term) -> T {
        if let Some(seq) = sequence_of(term) {
            return T::of_store(&seq);
        }
        T::of_store(&Term::from_oxrdf(term))
    }

    fn of_json(v: &Value) -> Option<T> {
        let s = |k: &str| v.get(k).and_then(Value::as_str).unwrap_or("").to_owned();
        Some(match v.get("type").and_then(Value::as_str).unwrap_or("") {
            "uri" => T::Iri(s("value")),
            "bnode" => T::Blank(s("value")),
            "undef" => return None,
            "seq" => T::Seq(v["value"].as_array().unwrap().iter().map(T::of_json).collect()),
            "triple" => {
                let t = &v["value"];
                T::Triple(Box::new([T::of_json(&t["subject"])?, T::of_json(&t["predicate"])?, T::of_json(&t["object"])?]))
            }
            _ => {
                let lang = v.get("xml:lang").and_then(Value::as_str).map(str::to_ascii_lowercase);
                let datatype = if lang.is_some() {
                    String::new()
                } else {
                    v.get("datatype").and_then(Value::as_str).unwrap_or(beakgraph::term::XSD_STRING).to_owned()
                };
                T::Literal(s("value"), datatype, lang)
            }
        })
    }

    fn has_blank(&self) -> bool {
        match self {
            T::Blank(_) => true,
            T::Triple(t) => t.iter().any(T::has_blank),
            T::Seq(e) => e.iter().flatten().any(T::has_blank),
            _ => false,
        }
    }
}

type Row = Vec<Option<T>>;

#[derive(Debug, PartialEq)]
enum Answer {
    Boolean(bool),
    Solutions(Vec<String>, Vec<Row>),
    Graph(Vec<Row>),
}

#[derive(Default, Clone)]
struct Bijection(HashMap<String, String>, HashMap<String, String>);

fn unify(a: &T, b: &T, m: &mut Bijection) -> bool {
    match (a, b) {
        (T::Blank(x), T::Blank(y)) => match (m.0.get(x), m.1.get(y)) {
            (Some(p), Some(q)) => p == y && q == x,
            (None, None) => {
                m.0.insert(x.clone(), y.clone());
                m.1.insert(y.clone(), x.clone());
                true
            }
            _ => false,
        },
        (T::Triple(x), T::Triple(y)) => x.iter().zip(y.iter()).all(|(a, b)| unify(a, b, m)),
        (T::Seq(x), T::Seq(y)) => {
            x.len() == y.len()
                && x.iter().zip(y).all(|(a, b)| match (a, b) {
                    (None, None) => true,
                    (Some(a), Some(b)) => unify(a, b, m),
                    _ => false,
                })
        }
        _ => a == b,
    }
}

fn unify_row(a: &Row, b: &Row, m: &mut Bijection) -> bool {
    a.len() == b.len()
        && a.iter().zip(b).all(|(x, y)| match (x, y) {
            (None, None) => true,
            (Some(x), Some(y)) => unify(x, y, m),
            _ => false,
        })
}

fn same_rows(expected: &[Row], actual: &[Row], ordered: bool) -> bool {
    if expected.len() != actual.len() {
        return false;
    }
    if ordered {
        let mut m = Bijection::default();
        return expected.iter().zip(actual).all(|(e, a)| unify_row(e, a, &mut m));
    }
    let ground = |r: &&Row| !r.iter().flatten().any(T::has_blank);
    let (mut eg, mut ag): (Vec<&Row>, Vec<&Row>) = (expected.iter().filter(ground).collect(), actual.iter().filter(ground).collect());
    eg.sort();
    ag.sort();
    if eg != ag {
        return false;
    }
    let e: Vec<&Row> = expected.iter().filter(|r| !ground(r)).collect();
    let a: Vec<&Row> = actual.iter().filter(|r| !ground(r)).collect();
    fn search(e: &[&Row], a: &[&Row], used: &mut [bool], i: usize, m: &Bijection) -> bool {
        if i == e.len() {
            return true;
        }
        for j in 0..a.len() {
            if !used[j] {
                let mut m2 = m.clone();
                if unify_row(e[i], a[j], &mut m2) {
                    used[j] = true;
                    if search(e, a, used, i + 1, &m2) {
                        return true;
                    }
                    used[j] = false;
                }
            }
        }
        false
    }
    search(&e, &a, &mut vec![false; a.len()], 0, &Bijection::default())
}

fn same_answer(expected: &Answer, actual: &Answer, ordered: bool) -> bool {
    match (expected, actual) {
        (Answer::Boolean(a), Answer::Boolean(b)) => a == b,
        (Answer::Solutions(ev, er), Answer::Solutions(av, ar)) => {
            if ev.iter().collect::<BTreeSet<_>>() != av.iter().collect::<BTreeSet<_>>() {
                return false;
            }
            let index: Vec<usize> = ev.iter().map(|v| av.iter().position(|w| w == v).unwrap()).collect();
            let ar: Vec<Row> = ar.iter().map(|r| index.iter().map(|&i| r[i].clone()).collect()).collect();
            same_rows(er, &ar, ordered)
        }
        (Answer::Graph(e), Answer::Graph(a)) => {
            let set = |r: &[Row]| r.iter().cloned().collect::<BTreeSet<_>>().into_iter().collect::<Vec<_>>();
            same_rows(&set(e), &set(a), false)
        }
        _ => false,
    }
}

fn collect(results: QueryResults<'_>) -> Result<Answer, String> {
    Ok(match results {
        QueryResults::Boolean(b) => Answer::Boolean(b),
        QueryResults::Solutions(solutions) => {
            let vars: Vec<String> = solutions.variables().iter().map(|v| v.as_str().to_owned()).collect();
            let mut rows = Vec::new();
            for s in solutions {
                let s = s.map_err(|e| e.to_string())?;
                rows.push(vars.iter().map(|v| s.get(v.as_str()).map(T::of_ox)).collect());
            }
            Answer::Solutions(vars, rows)
        }
        QueryResults::Graph(triples) => {
            let mut rows = Vec::new();
            for t in triples {
                let t = t.map_err(|e| e.to_string())?;
                rows.push(vec![
                    Some(T::of_ox(&t.subject.into())),
                    Some(T::Iri(t.predicate.as_str().to_owned())),
                    Some(T::of_ox(&t.object)),
                ]);
            }
            Answer::Graph(rows)
        }
    })
}

fn srj(path: &Path) -> Answer {
    let j: Value = serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
    if let Some(b) = j.get("boolean").and_then(Value::as_bool) {
        return Answer::Boolean(b);
    }
    let vars: Vec<String> = j["head"]["vars"].as_array().unwrap().iter().map(|v| v.as_str().unwrap().to_owned()).collect();
    let rows =
        j["results"]["bindings"].as_array().unwrap().iter().map(|b| vars.iter().map(|v| b.get(v).and_then(T::of_json)).collect()).collect();
    Answer::Solutions(vars, rows)
}

/// SPARQL TSV results: a cell is a term in Turtle, read as one, the object of a triple of its own.
fn tsv(text: &str) -> Answer {
    let mut lines = text.lines();
    let vars: Vec<String> = lines.next().unwrap().split('\t').map(|v| v.strip_prefix('?').unwrap().to_owned()).collect();
    let mut rows: Vec<Row> = Vec::new();
    let mut document = String::new();
    for (i, line) in lines.enumerate() {
        rows.push(vec![None; vars.len()]);
        for (j, cell) in line.split('\t').enumerate().filter(|(_, cell)| !cell.is_empty()) {
            assert!(j < vars.len(), "a cell without a variable: {line}");
            document.push_str(&format!("<http://row/{i}> <http://column/{j}> {cell} .\n"));
        }
    }
    beakgraph::rdf::read_bytes(Syntax::Turtle, document.as_bytes(), BASE, Path::new("cells.ttl"), &reading_sequences(), |st| {
        let n = |t: &Term, of: &str| t.as_iri().unwrap().strip_prefix(of).unwrap().parse::<usize>().unwrap();
        rows[n(&st.subject, "http://row/")][n(&st.predicate, "http://column/")] = Some(T::of_store(&st.object));
        Ok(())
    })
    .unwrap();
    Answer::Solutions(vars, rows)
}

/// Two spellings of a term are one to [`tsv`], and two terms of one value two.
#[test]
fn tsv_is_read_as_terms() {
    let same = |a: &str, b: &str| same_answer(&tsv(&format!("?x\t?y\r\n{a}\t\r\n")), &tsv(&format!("?x\t?y\n{b}\t\n")), true);
    let full = |n: &str| format!("\"{n}\"^^<http://www.w3.org/2001/XMLSchema#integer>");
    assert!(same("( 1 undef ( 2 ) )", &format!("({} undef ({}))", full("1"), full("2"))));
    for other in ["( 1 undef ( 3 ) )", "( 01 undef ( 2 ) )", "( 1.0 undef ( 2 ) )", "( 1 ( 2 ) )", "( 1 undef 2 )", "()", ""] {
        assert!(!same("( 1 undef ( 2 ) )", other), "{other}");
    }
}

/// SPARQL XML results, with sequences: `<seq>`, and `<unbound/>` for a slot.
fn srx(text: &str) -> Answer {
    enum E {
        Open(String, HashMap<String, String>),
        Close,
        Text(String),
    }
    let decode = |s: &str| -> String {
        let mut out = String::new();
        let mut rest = s;
        while let Some(i) = rest.find('&') {
            out.push_str(&rest[..i]);
            let j = rest[i..].find(';').unwrap() + i;
            let entity = &rest[i + 1..j];
            match entity {
                "lt" => out.push('<'),
                "gt" => out.push('>'),
                "amp" => out.push('&'),
                "quot" => out.push('"'),
                "apos" => out.push('\''),
                e => out.push(char::from_u32(e.trim_start_matches('#').parse().unwrap()).unwrap()),
            }
            rest = &rest[j + 1..];
        }
        out.push_str(rest);
        out
    };
    let mut events = Vec::new();
    let mut rest = text;
    while let Some(i) = rest.find('<') {
        let between = &rest[..i];
        if !between.trim().is_empty() {
            events.push(E::Text(decode(between)));
        }
        let j = rest[i..].find('>').unwrap() + i;
        let tag = &rest[i + 1..j];
        rest = &rest[j + 1..];
        if tag.starts_with('?') {
            continue;
        }
        if tag.starts_with('/') {
            events.push(E::Close);
            continue;
        }
        let empty = tag.ends_with('/');
        let tag = tag.trim_end_matches('/');
        let (name, mut attributes) = tag.split_once(char::is_whitespace).unwrap_or((tag, ""));
        let mut attrs = HashMap::new();
        while let Some(eq) = attributes.find('=') {
            let key = attributes[..eq].trim().to_owned();
            let after = &attributes[eq + 1..];
            let quote = after.trim_start().chars().next().unwrap();
            let open = after.find(quote).unwrap();
            let close = after[open + 1..].find(quote).unwrap() + open + 1;
            attrs.insert(key, decode(&after[open + 1..close]));
            attributes = &after[close + 1..];
        }
        events.push(E::Open(name.to_owned(), attrs));
        if empty {
            events.push(E::Close);
        }
    }
    // A term from events[i] (an opening): the term, and the index past it.
    fn term(events: &[E], i: usize) -> (Option<T>, usize) {
        let E::Open(name, attrs) = &events[i] else { panic!("a term opens") };
        let (text, mut j) = match events.get(i + 1) {
            Some(E::Text(t)) => (t.clone(), i + 2),
            _ => (String::new(), i + 1),
        };
        let t = match name.as_str() {
            "uri" => Some(T::Iri(text)),
            "bnode" => Some(T::Blank(text)),
            "literal" => {
                let lang = attrs.get("xml:lang").map(|l| l.to_ascii_lowercase());
                let datatype = if lang.is_some() {
                    String::new()
                } else {
                    attrs.get("datatype").cloned().unwrap_or_else(|| beakgraph::term::XSD_STRING.to_owned())
                };
                Some(T::Literal(text, datatype, lang))
            }
            "unbound" => None,
            "seq" => {
                let mut elements = Vec::new();
                while !matches!(events[j], E::Close) {
                    let (e, k) = term(events, j);
                    elements.push(e);
                    j = k;
                }
                Some(T::Seq(elements))
            }
            other => panic!("a term of kind {other}"),
        };
        (t, j + 1)
    }
    let mut variables = Vec::new();
    let mut rows = Vec::new();
    let mut i = 0;
    while i < events.len() {
        match &events[i] {
            E::Open(name, attrs) if name == "variable" => variables.push(attrs["name"].clone()),
            E::Open(name, _) if name == "boolean" => {
                if let Some(E::Text(t)) = events.get(i + 1) {
                    return Answer::Boolean(t.trim() == "true");
                }
            }
            E::Open(name, _) if name == "result" => {
                let mut row = vec![None; variables.len()];
                i += 1;
                while !matches!(events[i], E::Close) {
                    let E::Open(_, attrs) = &events[i] else { panic!("a binding") };
                    let at = variables.iter().position(|v| *v == attrs["name"]).unwrap();
                    let (t, k) = term(&events, i + 1);
                    row[at] = t;
                    i = k + 1;
                }
                rows.push(row);
            }
            _ => {}
        }
        i += 1;
    }
    Answer::Solutions(variables, rows)
}

fn ntriples(path: &Path) -> Answer {
    let mut rows = Vec::new();
    beakgraph::rdf::read_file_with(path, &url_of(path), &reading_sequences(), |st| {
        rows.push(vec![Some(T::of_store(&st.subject)), Some(T::of_store(&st.predicate)), Some(T::of_store(&st.object))]);
        Ok(())
    })
    .unwrap();
    Answer::Graph(rows)
}

/// The statements of a manifest, by subject.
struct Graph(HashMap<Term, Vec<(String, Term)>>);

impl Graph {
    fn load(path: &Path) -> Graph {
        let mut g: HashMap<Term, Vec<(String, Term)>> = HashMap::new();
        beakgraph::rdf::read_file_with(path, &url_of(path), &reading_sequences(), |st| {
            g.entry(st.subject).or_default().push((st.predicate.as_iri().unwrap().to_owned(), st.object));
            Ok(())
        })
        .unwrap();
        Graph(g)
    }

    fn objects(&self, s: &Term, p: &str) -> Vec<Term> {
        self.0.get(s).into_iter().flatten().filter(|(q, _)| q == p).map(|(_, o)| o.clone()).collect()
    }

    fn object(&self, s: &Term, p: &str) -> Option<Term> {
        self.objects(s, p).into_iter().next()
    }
}

struct Test {
    name: String,
    kind: String,
    query: PathBuf,
    /// The documents, each with the named graph it goes into, `None` the default graph.
    data: Vec<(Option<String>, PathBuf)>,
    result: Option<PathBuf>,
}

fn tests(suite: &str) -> Vec<Test> {
    let manifest = root().join(suite).join("manifest.ttl");
    let g = Graph::load(&manifest);
    let this = Term::iri(url_of(&manifest));
    let Some(Term::Sequence(entries)) = g.object(&this, &format!("{MF}entries")) else { panic!("{suite}: no entries") };
    entries
        .into_iter()
        .flatten()
        .map(|entry| {
            let kind =
                g.object(&entry, "http://www.w3.org/1999/02/22-rdf-syntax-ns#type").unwrap().as_iri().unwrap()[MF.len()..].to_owned();
            let action = g.object(&entry, &format!("{MF}action")).unwrap();
            let file = |t: &Term| path_of(t.as_iri().unwrap());
            let (query, data) = match &action {
                Term::Iri(_) => (file(&action), Vec::new()),
                _ => {
                    let mut data: Vec<(Option<String>, PathBuf)> =
                        g.objects(&action, &format!("{QT}data")).iter().map(|d| (None, file(d))).collect();
                    for named in g.objects(&action, &format!("{QT}graphData")) {
                        data.push((named.as_iri().map(str::to_owned), file(&named)));
                    }
                    (file(&g.object(&action, &format!("{QT}query")).unwrap()), data)
                }
            };
            Test {
                name: format!("{suite}#{}", entry.as_iri().unwrap().rsplit('#').next().unwrap()),
                kind,
                query,
                data,
                result: g.object(&entry, &format!("{MF}result")).as_ref().map(file),
            }
        })
        .collect()
}

/// How the stores of a run are written: as the reference writes them by
/// default, or with their numeric sequences held only in the arrays
/// (`-arrays-only`, format v8), with or without the element index.
#[derive(Clone, Copy, PartialEq)]
enum Layout {
    Plain,
    ArraysOnly { seqindex: bool },
}

/// A store of `data`; the refusal when ingest refuses it.
fn build(data: &[(Option<String>, PathBuf)], dest: &Path, layout: Layout) -> Result<(), String> {
    let mut normalizer = Normalizer::new();
    let mut builder = StoreBuilder::new().rdf_array(true);
    if let Layout::ArraysOnly { seqindex } = layout {
        // Every numeric sequence its own class's row, however few share its shape.
        let options = {
            let mut o = ArrayOptions::default();
            o.min_rows = 1;
            o.min_leaves = 1;
            o.only = true;
            o
        };
        builder = builder.arrays(Some(options)).sequence_index(seqindex);
    }
    for (graph, path) in data {
        normalizer.new_document();
        beakgraph::rdf::read_file_with(path, &url_of(path), &reading_sequences(), |st| {
            let graph = st.graph.or_else(|| graph.as_ref().map(|g| Term::iri(g.as_str())));
            builder.add(&normalizer.quad(graph, st.subject, st.predicate, st.object)?);
            Ok(())
        })
        .map_err(|e| e.to_string())?;
    }
    builder.write(dest).map_err(|e| e.to_string())
}

fn orders(text: &str) -> bool {
    text.to_ascii_uppercase().contains("ORDER BY")
}

/// Runs `test`; with a store, counts its sequences held only in its arrays,
/// and those of them whose class shares no value with the dictionary.
fn run(dir: &Path, n: usize, test: &Test, layout: Layout, held: &mut [usize; 2]) -> Result<(), String> {
    let text = std::fs::read_to_string(&test.query).unwrap();
    match test.kind.as_str() {
        "PositiveSyntaxTest11" | "NegativeSyntaxTest11" => {
            let empty = dir.join("empty.h5");
            if !empty.exists() {
                StoreBuilder::new().write(&empty).unwrap();
            }
            let mut bg = BeakGraph::open(&empty).unwrap().with_rdf_array(true);
            bg.set_base(Some(&url_of(&test.query))).unwrap();
            return match (test.kind.starts_with("Positive"), bg.parse_query(&text)) {
                (true, Ok(_)) | (false, Err(_)) => Ok(()),
                (true, Err(e)) => Err(format!("refused: {e}")),
                (false, Ok(q)) => Err(format!("parsed: {q}")),
            };
        }
        "QueryEvaluationTest" | "CSVResultFormatTest" => {}
        other => return Err(format!("a test of kind {other}")),
    }
    let store = dir.join(format!("{n}.h5"));
    build(&test.data, &store, layout).map_err(|e| format!("data refused: {e}"))?;
    let mut bg = BeakGraph::open(&store).unwrap().with_rdf_array(true);
    for &id in bg.dictionary().held_sequences().unwrap() {
        held[0] += 1;
        held[1] += usize::from(!bg.dictionary().held_shares_dictionary(id).unwrap());
    }
    bg.set_base(Some(&url_of(&test.query))).unwrap();
    let query = bg.parse_query(&text).map_err(|e| format!("query refused: {e}"))?;
    let result = test.result.as_ref().expect("a result");
    let extension = result.extension().unwrap().to_str().unwrap();
    let written = |format| -> Result<String, String> {
        let mut out = Vec::new();
        write_results(bg.evaluate(&query, &QueryOptions::default()).map_err(|e| e.to_string())?, format, &mut out)
            .map_err(|e| e.to_string())?;
        Ok(String::from_utf8(out).unwrap())
    };
    let ours = match extension {
        "csv" => {
            let got = written(QueryResultsFormat::Csv)?.replace("\r\n", "\n");
            let want = std::fs::read_to_string(result).unwrap().replace("\r\n", "\n");
            return if got == want { Ok(()) } else { Err(format!("\n      expected:\n{want}      ours:\n{got}")) };
        }
        "tsv" => {
            // The same terms, as the reference holds itself to the file: it writes `( 1 2 3 )`, and so do we,
            // where the file has the numbers in full (`sparql/results.rs` holds the bytes to the reference's).
            let got = written(QueryResultsFormat::Tsv)?;
            let want = std::fs::read_to_string(result).unwrap();
            return if same_answer(&tsv(&want), &tsv(&got), orders(&text)) {
                Ok(())
            } else {
                Err(format!("\n      expected:\n{want}      ours:\n{got}"))
            };
        }
        "srx" => {
            let (got, want) = (srx(&written(QueryResultsFormat::Xml)?), srx(&std::fs::read_to_string(result).unwrap()));
            return if same_answer(&want, &got, orders(&text)) {
                Ok(())
            } else {
                Err(format!("\n      expected: {want:?}\n      ours:     {got:?}"))
            };
        }
        _ => collect(bg.evaluate(&query, &QueryOptions::default()).map_err(|e| format!("evaluation failed: {e}"))?)?,
    };
    let expected = match extension {
        "srj" => srj(result),
        "nt" => ntriples(result),
        other => return Err(format!("results in .{other}")),
    };
    if same_answer(&expected, &ours, orders(&text)) {
        Ok(())
    } else {
        Err(format!("\n      expected: {expected:?}\n      ours:     {ours:?}"))
    }
}

/// Runs the suites over stores of `layout`: the failures, the tests run, and
/// the sequences held only in the arrays, all and unshared.
fn run_suites(layout: Layout, suites: &[&str], tag: &str) -> (Vec<String>, usize, [usize; 2]) {
    let dir = std::env::temp_dir().join("beakgraph-tests").join(format!("sparql-array-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let (mut failures, mut count, mut held) = (Vec::new(), 0, [0; 2]);
    for suite in suites {
        for (n, test) in tests(suite).iter().enumerate() {
            count += 1;
            if let Err(e) = run(&dir, count * 1000 + n, test, layout, &mut held) {
                failures.push(format!("{} ({}): {e}", test.name, test.kind));
            }
        }
    }
    let _ = std::fs::remove_dir_all(&dir);
    (failures, count, held)
}

#[test]
fn rdf_array_contrib_sparql_suite() {
    let (failures, count, _) = run_suites(Layout::Plain, &["syntax-query", "eval", "results"], "plain");
    eprintln!("{count} tests, {} failed", failures.len());
    assert!(failures.is_empty(), "{} of {count} tests failed:\n{}", failures.len(), failures.join("\n"));
}

/// The same answers over stores that hold their numeric sequences only in
/// `/.BG/arrays` (format v8, SPEC §7.6e): matched by term, their prefixes
/// found by terms, their leaves bound by id only where a class shares values
/// with the dictionary, and the element index's candidates joined by the
/// sequences it has no entries for.
#[test]
fn rdf_array_contrib_sparql_suite_over_arrays_only_stores() {
    for (layout, tag) in [(Layout::ArraysOnly { seqindex: false }, "v8"), (Layout::ArraysOnly { seqindex: true }, "v8-seqindex")] {
        let (failures, count, [held, unshared]) = run_suites(layout, &["eval", "results"], tag);
        eprintln!("{tag}: {count} tests, {} failed, {held} sequences held only in the arrays, {unshared} of them unshared", failures.len());
        assert!(
            held >= 100 && unshared >= 10 && held - unshared >= 10,
            "{tag}: {held} sequences held only in the arrays, {unshared} unshared"
        );
        assert!(failures.is_empty(), "{tag}: {} of {count} tests failed:\n{}", failures.len(), failures.join("\n"));
    }
}

/// `SEQ` holds the terms it is given however many they are, and whatever is
/// evaluated between two of them: its first ones, past 64, came back as the
/// evaluator's stand-ins for them.
#[test]
fn a_long_sequence_holds_what_it_is_given() {
    // 200 `BIND`s are more than a debug build lets through on a test's own stack.
    const STACK: usize = 16 << 20;
    std::thread::Builder::new().stack_size(STACK).spawn(|| long_sequences(STACK)).unwrap().join().unwrap();
}

fn long_sequences(stack: usize) {
    let dir = std::env::temp_dir().join("beakgraph-tests").join(format!("long-seq-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let (source, store) = (dir.join("many.nt"), dir.join("many.h5"));
    let int = |i: usize| format!("\"{i}\"^^<http://www.w3.org/2001/XMLSchema#int>");
    let triples: String = (0..100).map(|i| format!("<http://e/s{i}> <http://e/p> {} .\n", int(i))).collect();
    std::fs::write(&source, triples).unwrap();
    beakgraph::convert::convert(&[source.as_path()], None, &store, None).unwrap();
    let bg = BeakGraph::open(&store).unwrap().with_rdf_array(true).with_query_stack(stack);
    let sequences = |q: &str| -> Vec<String> {
        let QueryResults::Solutions(solutions) = bg.query(q).unwrap() else { panic!("not a SELECT: {q}") };
        solutions.map(|s| sequence_of(s.unwrap().get("q").unwrap()).unwrap().to_string()).collect()
    };
    let list = |of: &dyn Fn(usize) -> String, n: usize| (0..n).map(of).collect::<Vec<_>>();
    for n in [64, 65, 200] {
        let variables = list(&|i| format!("?v{i}"), n).join(", ");
        let binds = list(&|i| format!("BIND({i} AS ?v{i})"), n).join(" ");
        let got = sequences(&format!("SELECT (SEQ({variables}) AS ?q) {{ {binds} }}"));
        let elements = list(&|i| i.to_string(), n).join(", ");
        assert_eq!(got, sequences(&format!("SELECT (SEQ({elements}) AS ?q) {{}}")), "{n}");
        assert!(!got[0].contains("urn:x-beakgraph:"), "{}", got[0]);
    }
    // Stored terms as they are stored, in every row; a sequence in a sequence; and an EXISTS that
    // makes sequences of its own after the first argument was read.
    let got = sequences(
        "SELECT (SEQ(?v, SEQ(?s, ?v), EXISTS { ?t <http://e/p> ?w FILTER(SEQLEN(SEQ(?t, ?w)) = 3) }, ?v) AS ?q) \
         { ?s <http://e/p> ?v } ORDER BY ?v",
    );
    let no = "\"false\"^^<http://www.w3.org/2001/XMLSchema#boolean>";
    let expected = list(&|i| format!("( {0} ( <http://e/s{i}> {0} ) {no} {0} )", int(i)), 100);
    assert_eq!(got, expected);
    let _ = std::fs::remove_dir_all(&dir);
}

/// `SEQ`, and a triple term, hold the literals the query writes as it writes
/// them, not their values: `"01"^^xsd:integer` came back as `"1"`. Each as
/// the reference answers it.
#[test]
fn a_literal_is_held_as_it_is_written() {
    let bg = BeakGraph::open(root().join("../sparql/first.h5")).unwrap().with_rdf_array(true);
    let first = |expression: &str| -> String {
        let query = format!(
            "PREFIX : <http://e/> PREFIX xsd: <http://www.w3.org/2001/XMLSchema#> \
             SELECT ({expression} AS ?q) {{ VALUES (?x ?y) {{ (\"42\"^^xsd:int \"007\"^^xsd:integer) }} }}"
        );
        let QueryResults::Solutions(mut solutions) = bg.query(&query).unwrap() else { panic!("not a SELECT: {query}") };
        let term = solutions.next().unwrap().unwrap().get("q").unwrap_or_else(|| panic!("no value: {query}")).clone();
        let term = sequence_of(&term).map_or_else(|| term.to_string(), |s| s.to_string());
        term.replace("http://www.w3.org/2001/XMLSchema#", "")
    };
    let triple = |object: &str| format!("<<( <http://e/a> <http://e/p> {object} )>>");
    for (expression, expected) in [
        (
            r#"SEQ("0"^^xsd:int, "01"^^xsd:integer, "1.50"^^xsd:decimal, 02)"#,
            r#"( "0"^^<int> "01"^^<integer> "1.50"^^<decimal> "02"^^<integer> )"#.to_owned(),
        ),
        (
            r#"SEQ("1e0"^^xsd:double, "1"^^xsd:boolean, "2020-01-01+00:00"^^xsd:date, "P0Y1M"^^xsd:duration)"#,
            r#"( "1e0"^^<double> "1"^^<boolean> "2020-01-01+00:00"^^<date> "P0Y1M"^^<duration> )"#.to_owned(),
        ),
        (r#"SEQ("a"@en, "a", "abc"^^xsd:integer, "a"^^:t)"#, r#"( "a"@en "a" "abc"^^<integer> "a"^^<http://e/t> )"#.to_owned()),
        // Through what gives a term it is given; not through what computes one.
        (
            r#"SEQ(IF(?x = 42, "042"^^xsd:integer, ?x), IF(?x < 42, 1, ?x), COALESCE(?z, "01"^^xsd:integer), 01 + 1)"#,
            r#"( "042"^^<integer> "42"^^<int> "01"^^<integer> "2"^^<integer> )"#.to_owned(),
        ),
        // A constant equal to the value read before it is not that value's term, nor the other way round.
        (r#"SEQ(?x, "42"^^xsd:short, ?x, ?z, ?y)"#, r#"( "42"^^<int> "42"^^<short> "42"^^<int> undef "007"^^<integer> )"#.to_owned()),
        (
            r#"SEQ(+"01"^^xsd:integer, xsd:integer("01"), xsd:decimal("1.500"), xsd:integer("01"^^xsd:integer), +xsd:double("1.50"))"#,
            r#"( "01"^^<integer> "01"^^<integer> "1.500"^^<decimal> "01"^^<integer> "1.50"^^<double> )"#.to_owned(),
        ),
        (r#"SEQ(SEQ("01"^^xsd:integer, ?x), "02"^^xsd:integer)"#, r#"( ( "01"^^<integer> "42"^^<int> ) "02"^^<integer> )"#.to_owned()),
        (
            r#"SEQ(TRIPLE(:a, :p, "01"^^xsd:integer), <<( :a :p ?y )>>)"#,
            format!("( {} {} )", triple(r#""01"^^<integer>"#), triple(r#""007"^^<integer>"#)),
        ),
        (r#"SEQ("01"^^xsd:integer)[1]"#, r#""01"^^<integer>"#.to_owned()),
        (r#"TRIPLE(:a, :p, "01"^^xsd:integer)"#, triple(r#""01"^^<integer>"#)),
        (r#"<<( :a :p <<( :a :p "01"^^xsd:integer )>> )>>"#, triple(&triple(r#""01"^^<integer>"#))),
        (r#"IF(?x = 1, 1, COALESCE(TRIPLE(:a, :p, ?z), TRIPLE(:a, :p, IF(true, ?x, 1))))"#, triple(r#""42"^^<int>"#)),
    ] {
        assert_eq!(first(expression), expected, "{expression}");
    }
}
