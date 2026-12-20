//! The W3C SPARQL 1.0, 1.1 and 1.2 query test suites over stores built here,
//! and the reference endpoint's answers to the same queries.
//!
//! `testdata/sparql-suites/` holds the suites (W3C rdf-tests, `sparql/`). A
//! query evaluation test builds a store here from its dataset - its
//! `qt:data` documents the default graph, each `qt:graphData` document a
//! named graph named by the document's IRI, and each document a `FROM` or
//! `FROM NAMED` of the query names a named graph too, for the query to choose
//! - and asks it the query. The answer is held to three others:
//!
//! - the suite's expected results: RDF terms, blank nodes up to their labels,
//!   language tags in any case (RDF's tags are), rows in order only where the
//!   query orders them. A literal the store keeps by value (SPEC §9.3:
//!   `xsd:int`, `xsd:long`, `xsd:float`, `xsd:double`) comes back in its
//!   canonical form, and a number computed is written as Jena writes it
//!   (`6.0`, `3.0e0`), where the suites write some as XSD 1.1 does (`6`):
//!   an answer that is right once both sides' numbers are compared as values
//!   passes "by value";
//! - spareval's answer over its own in-memory dataset of the same documents:
//!   a test that it fails too is the engine's, not the store's;
//! - the reference endpoint's answer, recorded in `reference.json` by
//!   `make_reference.py`: the same terms, written as the reference writes
//!   them, language tags in its case.
//!
//! `expected.txt` lists, with the reason, every test whose outcome is not a
//! pass that the reference shares; every other test must be one. With
//! `BEAKGRAPH_SUITE_DUMP=<dir>` the test also writes, for the reference, each
//! test's dataset as N-Quads and the queries (`README.md` there).
//!
//! All of it twice: with rdf-array off, the default, and on, when a collection
//! of the data or of a query is a sequence.

#![cfg(feature = "sparql")]

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fmt::Write as _;
use std::path::{Path, PathBuf};

use beakgraph::ingest::Normalizer;
use beakgraph::rdf::ReadOptions;
use beakgraph::rdf::ntriples::Statement;
use beakgraph::sparql::{QueryOptions, QueryResults, QueryResultsFormat, write_results};
use beakgraph::term::DEFAULT_GRAPH;
use beakgraph::writer::StoreBuilder;
use beakgraph::{BeakGraph, Quad, Term};
use beakgraph_tests::reading_sequences;
use oxrdf as ox;
use serde_json::Value;
use spargebra::algebra::GraphPattern;

/// Where the suites are published: their documents' IRIs, and their base.
const W3C: &str = "https://w3c.github.io/rdf-tests/sparql/";
const MF: &str = "http://www.w3.org/2001/sw/DataAccess/tests/test-manifest#";
const QT: &str = "http://www.w3.org/2001/sw/DataAccess/tests/test-query#";
const RS: &str = "http://www.w3.org/2001/sw/DataAccess/tests/result-set#";
const RDF_TYPE: &str = "http://www.w3.org/1999/02/22-rdf-syntax-ns#type";
const RDF_FIRST: &str = "http://www.w3.org/1999/02/22-rdf-syntax-ns#first";
const RDF_REST: &str = "http://www.w3.org/1999/02/22-rdf-syntax-ns#rest";
const RDFS_LABEL: &str = "http://www.w3.org/2000/01/rdf-schema#label";

/// The manifests the tests are collected from: the query language and the
/// results formats; not updates, federation, entailment or the protocols.
const MANIFESTS: &[&str] = &[
    "sparql10/manifest.ttl",
    "sparql11/manifest-sparql11-query.ttl",
    "sparql11/csv-tsv-res/manifest.ttl",
    "sparql11/json-res/manifest.ttl",
    "sparql12/manifest.ttl",
];

fn root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../testdata/sparql-suites")
}

/// The published IRI of a document of the suites.
fn url_of(path: &Path) -> String {
    let relative = path.strip_prefix(root()).expect("a document of the suites");
    let segments: Vec<String> = relative.components().map(|c| c.as_os_str().to_string_lossy().into_owned()).collect();
    format!("{W3C}{}", segments.join("/"))
}

/// The document of the suites an IRI names, if it names one.
fn path_of(url: &str) -> Option<PathBuf> {
    let path = root().join(url.strip_prefix(W3C)?);
    path.is_file().then_some(path)
}

/// The statements of an RDF document, by subject.
struct Graph(HashMap<Term, Vec<(String, Term)>>);

impl Graph {
    fn load(path: &Path) -> Graph {
        let mut by_subject: HashMap<Term, Vec<(String, Term)>> = HashMap::new();
        beakgraph::rdf::read_file_with(path, &url_of(path), &ReadOptions::default(), |st| {
            by_subject.entry(st.subject).or_default().push((st.predicate.as_iri().unwrap_or_default().to_owned(), st.object));
            Ok(())
        })
        .unwrap_or_else(|e| panic!("{}: {e}", path.display()));
        Graph(by_subject)
    }

    fn objects<'a>(&'a self, subject: &Term, predicate: &str) -> Vec<&'a Term> {
        self.0.get(subject).into_iter().flatten().filter(|(p, _)| p == predicate).map(|(_, o)| o).collect()
    }

    fn object<'a>(&'a self, subject: &Term, predicate: &str) -> Option<&'a Term> {
        self.objects(subject, predicate).first().copied()
    }

    /// A list: a chain of `rdf:first` and `rdf:rest`.
    fn list(&self, head: &Term) -> Vec<Term> {
        let mut items = Vec::new();
        let mut node = head.clone();
        while let Some(first) = self.object(&node, RDF_FIRST) {
            items.push(first.clone());
            node = self.object(&node, RDF_REST).expect("a list goes on").clone();
        }
        items
    }

    fn subjects_of_type<'a>(&'a self, class: &'a str) -> impl Iterator<Item = &'a Term> + 'a {
        self.0.iter().filter(move |(_, po)| po.iter().any(|(p, o)| p == RDF_TYPE && o.as_iri() == Some(class))).map(|(s, _)| s)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    Evaluation,
    Csv,
    PositiveSyntax,
    NegativeSyntax,
}

#[derive(Debug)]
struct Test {
    /// The manifest's directory and the test's name: `sparql11/aggregates#agg01`.
    key: String,
    kind: Kind,
    query: PathBuf,
    data: Vec<PathBuf>,
    graph_data: Vec<(String, PathBuf)>,
    result: Option<PathBuf>,
    /// `mf:LaxCardinality`: duplicates may or may not be removed (`REDUCED`).
    lax: bool,
}

fn tests() -> Vec<Test> {
    let mut tests = Vec::new();
    for manifest in MANIFESTS {
        collect(&root().join(manifest), &mut tests);
    }
    tests
}

fn collect(manifest: &Path, tests: &mut Vec<Test>) {
    let g = Graph::load(manifest);
    let this = Term::iri(url_of(manifest));
    if let Some(list) = g.object(&this, &format!("{MF}include")) {
        for included in g.list(list) {
            collect(&path_of(included.as_iri().unwrap()).expect("an included manifest"), tests);
        }
    }
    let dir = url_of(manifest.parent().unwrap()).strip_prefix(W3C).unwrap().to_owned();
    let Some(entries) = g.object(&this, &format!("{MF}entries")) else { return };
    for entry in g.list(entries) {
        let id = entry.as_iri().expect("a test is named");
        let name = id.rsplit_once('#').map_or_else(|| id.rsplit('/').next().unwrap(), |(_, n)| n);
        let ty = g.object(&entry, RDF_TYPE).and_then(Term::as_iri).and_then(|t| t.strip_prefix(MF)).unwrap_or("");
        let kind = match ty {
            "QueryEvaluationTest" => Kind::Evaluation,
            "CSVResultFormatTest" => Kind::Csv,
            "PositiveSyntaxTest" | "PositiveSyntaxTest11" => Kind::PositiveSyntax,
            "NegativeSyntaxTest" | "NegativeSyntaxTest11" => Kind::NegativeSyntax,
            // Updates: the store is read-only.
            _ => continue,
        };
        let action = g.object(&entry, &format!("{MF}action")).expect("a test has an action");
        let file = |t: &Term| path_of(t.as_iri().expect("a document")).unwrap_or_else(|| panic!("{id}: no document {t}"));
        let mut test = Test {
            key: format!("{dir}#{name}"),
            kind,
            query: PathBuf::new(),
            data: Vec::new(),
            graph_data: Vec::new(),
            result: g.object(&entry, &format!("{MF}result")).map(file),
            lax: g.object(&entry, &format!("{MF}resultCardinality")).and_then(Term::as_iri) == Some(&format!("{MF}LaxCardinality")),
        };
        if matches!(action, Term::Iri(_)) {
            test.query = file(action);
        } else {
            test.query = file(g.object(action, &format!("{QT}query")).expect("a query"));
            test.data = g.objects(action, &format!("{QT}data")).into_iter().map(file).collect();
            for graph in g.objects(action, &format!("{QT}graphData")) {
                test.graph_data.push(match graph {
                    Term::Iri(iri) => (iri.to_string(), file(graph)),
                    _ => {
                        let document = file(g.object(graph, &format!("{QT}graph")).expect("a graph's document"));
                        let name = g.object(graph, RDFS_LABEL).and_then(Term::as_literal).expect("a graph's name");
                        (name.lexical().to_owned(), document)
                    }
                });
            }
        }
        tests.push(test);
    }
}

// ---------------------------------------------------------------------------
// Terms, answers and their comparison

/// A term as answers are compared: blank nodes by label, to be matched.
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
enum T {
    Iri(String),
    Blank(String),
    /// A literal: datatype empty for a language-tagged string.
    Literal {
        lexical: String,
        datatype: String,
        language: Option<String>,
        direction: Option<String>,
    },
    Triple(Box<[T; 3]>),
}

impl T {
    fn of_ox(term: &ox::Term) -> T {
        match term {
            ox::Term::NamedNode(n) => T::Iri(n.as_str().to_owned()),
            ox::Term::BlankNode(b) => T::Blank(b.as_str().to_owned()),
            ox::Term::Literal(l) => T::Literal {
                lexical: l.value().to_owned(),
                datatype: if l.language().is_some() { String::new() } else { l.datatype().as_str().to_owned() },
                language: l.language().map(str::to_owned),
                direction: l.direction().map(|d| d.to_string()),
            },
            ox::Term::Triple(t) => {
                T::Triple(Box::new([T::of_ox(&t.subject.clone().into()), T::Iri(t.predicate.as_str().to_owned()), T::of_ox(&t.object)]))
            }
        }
    }

    fn of_store(term: &Term) -> T {
        match term {
            Term::Iri(i) => T::Iri(i.to_string()),
            Term::Blank(b) => T::Blank(b.to_string()),
            Term::Literal(l) => T::Literal {
                lexical: l.lexical().to_owned(),
                datatype: if l.language().is_some() { String::new() } else { l.datatype().to_owned() },
                language: l.language().map(str::to_owned),
                direction: l.direction().map(|d| d.as_str().to_owned()),
            },
            Term::Triple(t) => T::Triple(Box::new([T::of_store(&t.subject), T::of_store(&t.predicate), T::of_store(&t.object)])),
            Term::Sequence(_) => T::Iri(format!("{term}")),
            _ => unreachable!("a kind of term this test does not know"),
        }
    }

    /// A term of SPARQL JSON results, read as written: a language tag keeps its case.
    fn of_json(v: &Value) -> T {
        let s = |key: &str| v.get(key).and_then(Value::as_str).unwrap_or("").to_owned();
        match v.get("type").and_then(Value::as_str).unwrap_or("") {
            "uri" => T::Iri(s("value")),
            "bnode" => T::Blank(s("value")),
            "triple" => {
                let t = &v["value"];
                T::Triple(Box::new([T::of_json(&t["subject"]), T::of_json(&t["predicate"]), T::of_json(&t["object"])]))
            }
            _ => {
                let language = v.get("xml:lang").and_then(Value::as_str).map(str::to_owned);
                let datatype = match (&language, v.get("datatype").and_then(Value::as_str)) {
                    (Some(_), _) => String::new(),
                    (None, Some(dt)) => dt.to_owned(),
                    (None, None) => beakgraph::term::XSD_STRING.to_owned(),
                };
                let direction = v.get("its:dir").and_then(Value::as_str).map(str::to_owned);
                T::Literal { lexical: s("value"), datatype, language, direction }
            }
        }
    }

    /// The term as compared: language tags in lower case if `fold`, and the
    /// literals the store keeps by value in canonical form if `by_value`.
    fn normal(&self, fold: bool, by_value: bool) -> T {
        match self {
            T::Literal { lexical, datatype, language, direction } => {
                let mut lexical = lexical.clone();
                if by_value
                    && language.is_none()
                    && let Some(value) = numeric_value(&lexical, datatype)
                {
                    lexical = value;
                }
                T::Literal {
                    lexical,
                    datatype: datatype.clone(),
                    language: language.as_ref().map(|l| if fold { l.to_ascii_lowercase() } else { l.clone() }),
                    direction: direction.clone(),
                }
            }
            T::Triple(t) => T::Triple(Box::new([t[0].normal(fold, by_value), t[1].normal(fold, by_value), t[2].normal(fold, by_value)])),
            other => other.clone(),
        }
    }

    fn has_blank(&self) -> bool {
        match self {
            T::Blank(_) => true,
            T::Triple(t) => t.iter().any(T::has_blank),
            _ => false,
        }
    }

    /// The term with its blank nodes' labels left out.
    fn shape(&self) -> T {
        match self {
            T::Blank(_) => T::Blank(String::new()),
            T::Triple(t) => T::Triple(Box::new([t[0].shape(), t[1].shape(), t[2].shape()])),
            other => other.clone(),
        }
    }
}

/// The value of a number, as text two lexical forms of one value share: an
/// integer or decimal without sign, leading or trailing zeros; a double or
/// float as the double it is. `None` for anything else, or an ill-typed number.
fn numeric_value(lexical: &str, datatype: &str) -> Option<String> {
    let local = datatype.strip_prefix(beakgraph::term::XSD)?;
    match local {
        "double" | "float" => {
            let v: f64 = match lexical.trim() {
                "INF" | "+INF" => f64::INFINITY,
                "-INF" => f64::NEG_INFINITY,
                "NaN" => f64::NAN,
                t if local == "float" => f64::from(t.parse::<f32>().ok()?),
                t => t.parse().ok()?,
            };
            Some(format!("{v:e}"))
        }
        "decimal" | "integer" | "int" | "long" | "short" | "byte" | "nonNegativeInteger" | "nonPositiveInteger" | "positiveInteger"
        | "negativeInteger" | "unsignedLong" | "unsignedInt" | "unsignedShort" | "unsignedByte" => {
            let t = lexical.trim();
            let (negative, digits) = match t.strip_prefix('-') {
                Some(rest) => (true, rest),
                None => (false, t.strip_prefix('+').unwrap_or(t)),
            };
            let (whole, fraction) = digits.split_once('.').unwrap_or((digits, ""));
            if whole.is_empty() && fraction.is_empty()
                || !whole.bytes().chain(fraction.bytes()).all(|b| b.is_ascii_digit())
                || local != "decimal" && digits.contains('.')
            {
                return None;
            }
            let whole = whole.trim_start_matches('0');
            let fraction = fraction.trim_end_matches('0');
            let zero = whole.is_empty() && fraction.is_empty();
            Some(format!("{}{}.{}", if negative && !zero { "-" } else { "" }, if whole.is_empty() { "0" } else { whole }, fraction))
        }
        _ => None,
    }
}

impl std::fmt::Display for T {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            T::Iri(i) => write!(f, "<{i}>"),
            T::Blank(b) => write!(f, "_:{b}"),
            T::Literal { lexical, datatype, language, direction } => {
                write!(f, "{lexical:?}")?;
                match language {
                    Some(l) => write!(f, "@{l}{}", direction.as_ref().map(|d| format!("--{d}")).unwrap_or_default()),
                    None if datatype == beakgraph::term::XSD_STRING => Ok(()),
                    None => write!(f, "^^<{datatype}>"),
                }
            }
            T::Triple(t) => write!(f, "<<( {} {} {} )>>", t[0], t[1], t[2]),
        }
    }
}

type Row = Vec<Option<T>>;

#[derive(Debug)]
enum Answer {
    Boolean(bool),
    /// Rows hold the variables' values in the order of `variables`; `ordered`
    /// for expected results that say their order (`rs:index`, or a format
    /// that lists rows, for a query that orders them).
    Solutions {
        variables: Vec<String>,
        rows: Vec<Row>,
        ordered: bool,
    },
    Graph(Vec<Row>),
}

impl std::fmt::Display for Answer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let row = |r: &Row| r.iter().map(|t| t.as_ref().map_or("-".to_owned(), T::to_string)).collect::<Vec<_>>().join(" ");
        match self {
            Answer::Boolean(b) => write!(f, "{b}"),
            Answer::Solutions { variables, rows, .. } => {
                write!(f, "?{}", variables.join(" ?"))?;
                for r in rows.iter().take(12) {
                    write!(f, "\n        {}", row(r))?;
                }
                if rows.len() > 12 {
                    write!(f, "\n        ... {} rows", rows.len())?;
                }
                Ok(())
            }
            Answer::Graph(triples) => {
                for r in triples.iter().take(12) {
                    write!(f, "\n        {} .", row(r))?;
                }
                if triples.len() > 12 {
                    write!(f, "\n        ... {} triples", triples.len())?;
                }
                Ok(())
            }
        }
    }
}

/// The rows of two answers that the other lacks, blank nodes unlabelled:
/// `label` names `b`'s side.
fn differences(a: &Answer, b: &Answer, label: &str) -> String {
    let rows = |x: &Answer| -> Option<(Vec<String>, Vec<String>)> {
        let row = |r: &Row| r.iter().map(|t| t.as_ref().map_or("-".to_owned(), |t| t.shape().to_string())).collect::<Vec<_>>().join(" ");
        match x {
            Answer::Solutions { variables, rows, .. } => {
                // Columns in the order of the variables' names, for both sides alike.
                let mut order: Vec<usize> = (0..variables.len()).collect();
                order.sort_by_key(|&i| &variables[i]);
                let names = order.iter().map(|&i| variables[i].clone()).collect();
                Some((names, rows.iter().map(|r| row(&order.iter().map(|&i| r[i].clone()).collect())).collect()))
            }
            Answer::Graph(rows) => Some((Vec::new(), rows.iter().map(row).collect())),
            Answer::Boolean(_) => None,
        }
    };
    let (Some((va, ra)), Some((vb, rb))) = (rows(a), rows(b)) else { return format!("\n      {label}: {b}") };
    let mut out = String::new();
    if va != vb {
        let _ = write!(out, "\n      variables ?{} / {label} ?{}", va.join(" ?"), vb.join(" ?"));
    }
    fn count(rows: &[String]) -> BTreeMap<&str, i64> {
        let mut m: BTreeMap<&str, i64> = BTreeMap::new();
        for r in rows {
            *m.entry(r.as_str()).or_default() += 1;
        }
        m
    }
    let (ca, cb) = (count(&ra), count(&rb));
    for (r, n) in &ca {
        let k = n - cb.get(r).copied().unwrap_or(0);
        if k > 0 {
            let _ = write!(out, "\n      only the other's ({k}): {r}");
        }
    }
    for (r, n) in &cb {
        let k = n - ca.get(r).copied().unwrap_or(0);
        if k > 0 {
            let _ = write!(out, "\n      only {label}'s ({k}): {r}");
        }
    }
    if out.is_empty() {
        let _ = write!(out, "\n      the same rows, in another order ({} rows)", ra.len());
    }
    out
}

fn collect_results(results: QueryResults<'_>) -> Result<Answer, String> {
    Ok(match results {
        QueryResults::Boolean(b) => Answer::Boolean(b),
        QueryResults::Solutions(solutions) => {
            let variables: Vec<String> = solutions.variables().iter().map(|v| v.as_str().to_owned()).collect();
            let mut rows = Vec::new();
            for solution in solutions {
                let solution = solution.map_err(|e| e.to_string())?;
                rows.push(variables.iter().map(|v| solution.get(v.as_str()).map(T::of_ox)).collect());
            }
            Answer::Solutions { variables, rows, ordered: false }
        }
        QueryResults::Graph(triples) => {
            let mut rows = Vec::new();
            for triple in triples {
                let triple = triple.map_err(|e| e.to_string())?;
                rows.push(vec![
                    Some(T::of_ox(&triple.subject.into())),
                    Some(T::Iri(triple.predicate.as_str().to_owned())),
                    Some(T::of_ox(&triple.object)),
                ]);
            }
            Answer::Graph(rows)
        }
    })
}

/// A bijection between the blank nodes of two answers.
#[derive(Clone, Default)]
struct Bijection {
    forth: HashMap<String, String>,
    back: HashMap<String, String>,
}

fn unify(a: &T, b: &T, m: &mut Bijection) -> bool {
    match (a, b) {
        (T::Blank(x), T::Blank(y)) => match (m.forth.get(x), m.back.get(y)) {
            (Some(fx), Some(by)) => fx == y && by == x,
            (None, None) => {
                m.forth.insert(x.clone(), y.clone());
                m.back.insert(y.clone(), x.clone());
                true
            }
            _ => false,
        },
        (T::Triple(x), T::Triple(y)) => x.iter().zip(y.iter()).all(|(a, b)| unify(a, b, m)),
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

/// Whether two lists of rows are the same up to the labels of their blank
/// nodes: in order if `ordered`, as multisets if not.
fn same_rows(expected: &[Row], actual: &[Row], ordered: bool) -> bool {
    if expected.len() != actual.len() {
        return false;
    }
    if ordered {
        let mut m = Bijection::default();
        return expected.iter().zip(actual).all(|(e, a)| unify_row(e, a, &mut m));
    }
    let shape = |r: &Row| r.iter().map(|t| t.as_ref().map(T::shape)).collect::<Row>();
    let mut es: Vec<Row> = expected.iter().map(shape).collect();
    let mut as_: Vec<Row> = actual.iter().map(shape).collect();
    es.sort();
    as_.sort();
    if es != as_ {
        return false;
    }
    let blank = |r: &&Row| r.iter().flatten().any(T::has_blank);
    let e: Vec<&Row> = expected.iter().filter(blank).collect();
    let a: Vec<&Row> = actual.iter().filter(blank).collect();
    let mut budget = 2_000_000u64;
    search(&e, &a, &mut vec![false; a.len()], 0, &Bijection::default(), &mut budget)
}

fn search(e: &[&Row], a: &[&Row], used: &mut [bool], i: usize, m: &Bijection, budget: &mut u64) -> bool {
    if i == e.len() {
        return true;
    }
    for j in 0..a.len() {
        if used[j] || *budget == 0 {
            continue;
        }
        *budget -= 1;
        let mut m2 = m.clone();
        if unify_row(e[i], a[j], &mut m2) {
            used[j] = true;
            if search(e, a, used, i + 1, &m2, budget) {
                return true;
            }
            used[j] = false;
        }
    }
    false
}

/// Whether `actual` is `expected`: language tags folded if `fold`, the
/// store's by-value literals canonical if `by_value`, duplicates aside if `lax`.
fn same_answer(expected: &Answer, actual: &Answer, fold: bool, by_value: bool, lax: bool) -> bool {
    let normal = |rows: &[Row]| -> Vec<Row> {
        let mut rows: Vec<Row> = rows.iter().map(|r| r.iter().map(|t| t.as_ref().map(|t| t.normal(fold, by_value))).collect()).collect();
        if lax {
            let mut seen = BTreeSet::new();
            rows.retain(|r| seen.insert(r.clone()));
        }
        rows
    };
    match (expected, actual) {
        (Answer::Boolean(e), Answer::Boolean(a)) => e == a,
        (Answer::Solutions { variables: ev, rows: er, ordered }, Answer::Solutions { variables: av, rows: ar, .. }) => {
            let (es, as_): (BTreeSet<&String>, BTreeSet<&String>) = (ev.iter().collect(), av.iter().collect());
            if es != as_ {
                return false;
            }
            // The actual rows with their values in the expected variables' order.
            let index: Vec<usize> = ev.iter().map(|v| av.iter().position(|w| w == v).unwrap()).collect();
            let ar: Vec<Row> = ar.iter().map(|r| index.iter().map(|&i| r[i].clone()).collect()).collect();
            same_rows(&normal(er), &normal(&ar), *ordered)
        }
        (Answer::Graph(e), Answer::Graph(a)) => {
            let set = |rows: Vec<Row>| -> Vec<Row> { rows.into_iter().collect::<BTreeSet<_>>().into_iter().collect() };
            same_rows(&set(normal(e)), &set(normal(a)), false)
        }
        _ => false,
    }
}

// ---------------------------------------------------------------------------
// Expected results

fn expected_answer(path: &Path, ordered: bool, rdf_array: bool) -> Answer {
    let format = match path.extension().and_then(|e| e.to_str()) {
        Some("srx") => Some(QueryResultsFormat::Xml),
        Some("srj") => Some(QueryResultsFormat::Json),
        Some("tsv") => Some(QueryResultsFormat::Tsv),
        _ => None,
    };
    let Some(format) = format else { return rdf_answer(path, rdf_array) };
    let file = std::fs::File::open(path).unwrap();
    match sparesults::QueryResultsParser::from_format(format).for_reader(file).unwrap_or_else(|e| panic!("{}: {e}", path.display())) {
        sparesults::ReaderQueryResultsParserOutput::Boolean(b) => Answer::Boolean(b),
        sparesults::ReaderQueryResultsParserOutput::Solutions(solutions) => {
            let variables: Vec<String> = solutions.variables().iter().map(|v| v.as_str().to_owned()).collect();
            let mut rows = Vec::new();
            for solution in solutions {
                let solution = solution.unwrap_or_else(|e| panic!("{}: {e}", path.display()));
                rows.push(variables.iter().map(|v| solution.get(v.as_str()).map(T::of_ox)).collect());
            }
            Answer::Solutions { variables, rows, ordered }
        }
    }
}

/// How documents are read with rdf-array on or off.
fn reading(rdf_array: bool) -> ReadOptions {
    if rdf_array { reading_sequences() } else { ReadOptions::default() }
}

/// Expected results given as RDF: a result set in the `rs:` vocabulary, or a graph.
fn rdf_answer(path: &Path, rdf_array: bool) -> Answer {
    let mut statements = Vec::new();
    beakgraph::rdf::read_file_with(path, &url_of(path), &reading(rdf_array), |st| {
        statements.push(st);
        Ok(())
    })
    .unwrap_or_else(|e| panic!("{}: {e}", path.display()));
    let mut by_subject: HashMap<Term, Vec<(String, Term)>> = HashMap::new();
    for st in &statements {
        by_subject.entry(st.subject.clone()).or_default().push((st.predicate.as_iri().unwrap().to_owned(), st.object.clone()));
    }
    let g = Graph(by_subject);
    let result_set = format!("{RS}ResultSet");
    let Some(set) = g.subjects_of_type(&result_set).next() else {
        return Answer::Graph(
            statements
                .iter()
                .map(|st| vec![Some(T::of_store(&st.subject)), Some(T::of_store(&st.predicate)), Some(T::of_store(&st.object))])
                .collect(),
        );
    };
    if let Some(b) = g.object(set, &format!("{RS}boolean")) {
        return Answer::Boolean(b.as_literal().unwrap().lexical() == "true");
    }
    let name = |t: &Term| t.as_literal().unwrap().lexical().to_owned();
    let mut variables: Vec<String> = g.objects(set, &format!("{RS}resultVariable")).into_iter().map(name).collect();
    let mut solutions: Vec<(Option<i64>, BTreeMap<String, T>)> = Vec::new();
    for solution in g.objects(set, &format!("{RS}solution")) {
        let index = g.object(solution, &format!("{RS}index")).map(|i| i.as_literal().unwrap().lexical().parse().unwrap());
        let mut values = BTreeMap::new();
        for binding in g.objects(solution, &format!("{RS}binding")) {
            let variable = name(g.object(binding, &format!("{RS}variable")).unwrap());
            values.insert(variable, T::of_store(g.object(binding, &format!("{RS}value")).unwrap()));
        }
        solutions.push((index, values));
    }
    for (_, values) in &solutions {
        for v in values.keys() {
            if !variables.contains(v) {
                variables.push(v.clone());
            }
        }
    }
    let ordered = solutions.iter().all(|(i, _)| i.is_some()) && !solutions.is_empty();
    if ordered {
        solutions.sort_by_key(|(i, _)| *i);
    }
    let rows = solutions.iter().map(|(_, values)| variables.iter().map(|v| values.get(v).cloned()).collect()).collect();
    Answer::Solutions { variables, rows, ordered }
}

/// Whether the query orders its rows.
fn orders(query: &spargebra::Query) -> bool {
    fn ordered(p: &GraphPattern) -> bool {
        match p {
            GraphPattern::OrderBy { .. } => true,
            GraphPattern::Slice { inner, .. }
            | GraphPattern::Distinct { inner }
            | GraphPattern::Reduced { inner }
            | GraphPattern::Project { inner, .. }
            | GraphPattern::Extend { inner, .. } => ordered(inner),
            _ => false,
        }
    }
    match query {
        spargebra::Query::Select { pattern, .. } => ordered(pattern),
        _ => false,
    }
}

// ---------------------------------------------------------------------------
// The stores

/// A test's documents: the default graph's, and each named graph's with its name.
fn documents(test: &Test, query: Option<&spargebra::Query>) -> Vec<(Option<String>, PathBuf)> {
    let mut documents: Vec<(Option<String>, PathBuf)> = test.data.iter().map(|d| (None, d.clone())).collect();
    documents.extend(test.graph_data.iter().map(|(name, d)| (Some(name.clone()), d.clone())));
    // What FROM and FROM NAMED name, for the query to choose from the store's named graphs.
    if let Some(dataset) = query.and_then(|q| match q {
        spargebra::Query::Select { dataset, .. }
        | spargebra::Query::Construct { dataset, .. }
        | spargebra::Query::Describe { dataset, .. }
        | spargebra::Query::Ask { dataset, .. } => dataset.as_ref(),
    }) {
        for graph in dataset.default.iter().chain(dataset.named.iter().flatten()) {
            let name = graph.as_str().to_owned();
            if documents.iter().all(|(n, _)| n.as_deref() != Some(&name))
                && let Some(path) = path_of(&name)
            {
                documents.push((Some(name), path));
            }
        }
    }
    documents
}

/// A blank node of document `doc`, labelled apart from every other document's.
fn apart(term: Term, doc: usize) -> Term {
    match term {
        Term::Blank(label) => Term::blank(format!("d{doc}x{label}")),
        Term::Triple(t) => {
            let t = *t;
            Term::triple(apart(t.subject, doc), t.predicate, apart(t.object, doc))
        }
        other => other,
    }
}

/// Builds the store of `documents` at `dest`, and spareval's dataset of
/// them; and says whether they hold a sequence, as a collection is with
/// rdf-array on, which spareval's dataset leaves out.
fn build(documents: &[(Option<String>, PathBuf)], dest: &Path, rdf_array: bool) -> Result<(ox::Dataset, bool), String> {
    let mut normalizer = Normalizer::new();
    let mut builder = StoreBuilder::new().rdf_array(rdf_array);
    let mut dataset = ox::Dataset::new();
    let mut sequences = false;
    for (doc, (graph, path)) in documents.iter().enumerate() {
        normalizer.new_document();
        beakgraph::rdf::read_file_with(path, &url_of(path), &reading(rdf_array), |st: Statement| {
            let graph = st.graph.clone().or_else(|| graph.as_ref().map(|g| Term::iri(g.as_str())));
            let raw = Quad {
                graph: graph.clone().map_or_else(|| Term::iri(DEFAULT_GRAPH), |g| apart(g, doc)),
                subject: apart(st.subject.clone(), doc),
                predicate: st.predicate.clone(),
                object: apart(st.object.clone(), doc),
            };
            match raw.to_oxrdf() {
                Ok(quad) => {
                    dataset.insert(&quad);
                }
                Err(_) => sequences = true,
            }
            builder.add(&normalizer.quad(graph, st.subject, st.predicate, st.object)?);
            Ok(())
        })
        .map_err(|e| format!("data refused: {e}"))?;
    }
    builder.write(dest).map_err(|e| format!("store not written: {e}"))?;
    Ok((dataset, sequences))
}

// ---------------------------------------------------------------------------
// Outcomes

/// What a test came to, against the suite and against the reference.
#[derive(Debug, Default)]
struct Outcome {
    /// `PASS`, `VALUE` (by value), `FAIL`, `ERROR`; `ENGINE` when spareval
    /// alone, on its own dataset, gives the same wrong answer; `ARRAY` when
    /// the data or the expected graph holds a collection, read as an RDF-array
    /// sequence.
    w3c: &'static str,
    /// `SAME`, `DIFF`, `REF-FAILS`, `OURS-FAILS`, `-` when the reference was not asked.
    reference: &'static str,
    /// Whether the reference's own answer is the suite's (by value), when it was asked: for the record.
    reference_passes: Option<bool>,
    detail: String,
}

struct Run {
    /// The reference's recorded answers, by test.
    reference: HashMap<String, Value>,
    dump: Option<PathBuf>,
    corpus: Vec<Value>,
    dir: PathBuf,
    rdf_array: bool,
}

impl Run {
    fn evaluation(&mut self, n: usize, test: &Test) -> Outcome {
        let mut outcome = Outcome::default();
        let text = std::fs::read_to_string(&test.query).unwrap();
        let query_url = url_of(&test.query);
        let parsed = spargebra::SparqlParser::new().with_base_iri(&query_url).unwrap().parse_query(&text);
        let store = self.dir.join(format!("{n}.h5"));
        let (dataset, sequences) = match build(&documents(test, parsed.as_ref().ok()), &store, self.rdf_array) {
            Ok(d) => d,
            Err(e) => {
                outcome.w3c = "ERROR";
                outcome.reference = "-";
                outcome.detail = e;
                return outcome;
            }
        };
        let ordered = parsed.as_ref().is_ok_and(orders);
        let expected = test.result.as_ref().filter(|_| test.kind == Kind::Evaluation).map(|r| expected_answer(r, ordered, self.rdf_array));

        // Ours: the answer, and for a CSV test also its CSV, the suite's question.
        let ask = |csv: bool| -> Result<Answer, String> {
            let mut bg = BeakGraph::open(&store).map_err(|e| e.to_string())?.with_rdf_array(self.rdf_array);
            bg.set_base(Some(&query_url)).map_err(|e| e.to_string())?;
            let query = bg.parse_query(&text).map_err(|e| e.to_string())?;
            let results = bg.evaluate(&query, &QueryOptions::default()).map_err(|e| e.to_string())?;
            if csv {
                let mut csv = Vec::new();
                write_results(results, QueryResultsFormat::Csv, &mut csv).map_err(|e| e.to_string())?;
                return Ok(csv_answer(&String::from_utf8(csv).unwrap()));
            }
            collect_results(results)
        };
        let ours = ask(false);
        let ours_for_suite = if test.kind == Kind::Csv { ask(true) } else { ask(false) };

        if let Some(dump) = &self.dump {
            let bg = BeakGraph::open(&store).unwrap();
            let mut nq = Vec::new();
            beakgraph::export::write_lines(&bg, &mut nq, true, None).unwrap();
            if nq.is_empty() {
                // The reference passes an empty file over; a comment it builds a store of.
                nq.extend_from_slice(b"# an empty dataset\n");
            }
            std::fs::write(dump.join("data").join(format!("{n}.nq")), nq).unwrap();
            let form = match &parsed {
                Ok(spargebra::Query::Select { .. }) => "select",
                Ok(spargebra::Query::Ask { .. }) => "ask",
                Ok(spargebra::Query::Construct { .. }) => "construct",
                Ok(spargebra::Query::Describe { .. }) => "describe",
                Err(_) => "unparsed",
            };
            self.corpus.push(serde_json::json!({
                "key": test.key,
                "store": format!("{n}.h5"),
                "empty": bg.num_quads() == 0,
                "form": form,
                "query": format!("BASE <{query_url}>\n{text}"),
            }));
        }

        // Against the suite.
        let expected = match (test.kind, &test.result) {
            (Kind::Csv, Some(path)) => csv_answer(&std::fs::read_to_string(path).unwrap()),
            _ => expected.expect("an evaluation test has results"),
        };
        outcome.w3c = match &ours_for_suite {
            Ok(a) if same_answer(&expected, a, true, false, test.lax) => "PASS",
            Ok(a) if same_answer(&expected, a, true, true, test.lax) => "VALUE",
            Ok(a) => {
                let _ = write!(outcome.detail, "\n    against the suite:{}", differences(&expected, a, "ours"));
                "FAIL"
            }
            Err(e) => {
                let _ = write!(outcome.detail, "\n      ours: {e}");
                "ERROR"
            }
        };
        // An expected graph with a collection, which is a sequence with rdf-array on.
        let expected_sequences = test.kind == Kind::Evaluation
            && test.result.as_ref().is_some_and(|r| {
                let mut found = false;
                if !matches!(r.extension().and_then(|e| e.to_str()), Some("srx" | "srj" | "tsv")) {
                    let _ = beakgraph::rdf::read_file_with(r, &url_of(r), &reading(self.rdf_array), |st| {
                        found |= matches!(st.object, Term::Sequence(_)) || matches!(st.subject, Term::Sequence(_));
                        Ok(())
                    });
                }
                found
            });
        if matches!(outcome.w3c, "FAIL" | "ERROR") && (sequences || expected_sequences) {
            outcome.w3c = "ARRAY";
        } else if matches!(outcome.w3c, "FAIL" | "ERROR") && test.kind == Kind::Evaluation {
            // spareval alone, over its own dataset of the same documents: the
            // engine's failure if it gives the same answer, or the same refusal.
            let control = parsed
                .as_ref()
                .map_err(|e| e.to_string())
                .and_then(|q| spareval::QueryEvaluator::new().prepare(q).execute(&dataset).map_err(|e| e.to_string()))
                .and_then(collect_results);
            match (&control, &ours) {
                (Ok(c), Ok(a)) if same_answer(c, a, true, true, test.lax) => outcome.w3c = "ENGINE",
                (Err(_), Err(_)) => outcome.w3c = "ENGINE",
                _ => {}
            }
            match control {
                Ok(c) => {
                    let _ = write!(outcome.detail, "\n      spareval: {c}");
                }
                Err(e) => {
                    let _ = write!(outcome.detail, "\n      spareval: {e}");
                }
            }
        }

        // Against the reference.
        if let (Some(recorded), Kind::Evaluation) = (self.reference.get(&test.key), test.kind) {
            outcome.reference_passes =
                Some(reference_answer(recorded, ordered).is_ok_and(|r| same_answer(&expected, &r, true, true, test.lax)));
        }
        outcome.reference = match self.reference.get(&test.key) {
            None => "-",
            Some(recorded) => match (reference_answer(recorded, ordered), &ours) {
                (Err(r), Err(_)) => {
                    let _ = write!(outcome.detail, "\n      reference: {r}");
                    "SAME"
                }
                (Err(r), Ok(_)) => {
                    let _ = write!(outcome.detail, "\n      reference: {r}");
                    "REF-FAILS"
                }
                (Ok(r), Err(_)) => {
                    let _ = write!(outcome.detail, "\n      reference: {r}");
                    "OURS-FAILS"
                }
                (Ok(r), Ok(a)) if same_answer(&r, a, false, false, test.lax) => "SAME",
                (Ok(r), Ok(a)) => {
                    let _ = write!(outcome.detail, "\n    against the reference:{}", differences(&r, a, "ours"));
                    "DIFF"
                }
            },
        };
        outcome
    }
}

/// SPARQL CSV results as rows of text, a blank node a blank node.
fn csv_answer(text: &str) -> Answer {
    let mut lines = Vec::new();
    let mut fields = Vec::new();
    let mut field = String::new();
    let (mut quoted, mut chars) = (false, text.chars().peekable());
    while let Some(c) = chars.next() {
        match c {
            '"' if quoted && chars.peek() == Some(&'"') => {
                chars.next();
                field.push('"');
            }
            '"' => quoted = !quoted,
            ',' if !quoted => fields.push(std::mem::take(&mut field)),
            '\r' if !quoted => {}
            '\n' if !quoted => {
                fields.push(std::mem::take(&mut field));
                lines.push(std::mem::take(&mut fields));
            }
            c => field.push(c),
        }
    }
    if !field.is_empty() || !fields.is_empty() {
        fields.push(field);
        lines.push(fields);
    }
    let mut lines = lines.into_iter();
    let variables = lines.next().unwrap_or_default();
    let rows = lines
        .map(|l| {
            l.into_iter()
                .map(|f| match f.strip_prefix("_:") {
                    Some(label) => Some(T::Blank(label.to_owned())),
                    None if f.is_empty() => None,
                    None => Some(T::Iri(f)),
                })
                .collect()
        })
        .collect();
    Answer::Solutions { variables, rows, ordered: true }
}

/// The reference's recorded answer: results as JSON, a graph as N-Triples, or the error it gave.
fn reference_answer(recorded: &Value, ordered: bool) -> Result<Answer, String> {
    if let Some(error) = recorded.get("error") {
        return Err(error.as_str().unwrap_or("").to_owned());
    }
    if let Some(nt) = recorded.get("nt").and_then(Value::as_str) {
        let mut rows = Vec::new();
        beakgraph::rdf::ntriples::parse(nt.as_bytes(), true, |st| {
            rows.push(vec![Some(T::of_store(&st.subject)), Some(T::of_store(&st.predicate)), Some(T::of_store(&st.object))]);
            Ok(())
        })
        .map_err(|e| format!("the reference's N-Triples: {e}"))?;
        return Ok(Answer::Graph(rows));
    }
    let srj = &recorded["srj"];
    // A graph the endpoint wrote as JSON-LD, asked for JSON results (a CONSTRUCT
    // that the corpus did not know for one, since spargebra refused it then).
    if srj.get("@graph").is_some() || srj.get("@context").is_some() {
        let mut rows = Vec::new();
        let text = serde_json::to_vec(srj).unwrap();
        beakgraph::rdf::jsonld::parse(&text, "http://beakgraph.invalid/", std::path::Path::new("answer.jsonld"), |st| {
            rows.push(vec![Some(T::of_store(&st.subject)), Some(T::of_store(&st.predicate)), Some(T::of_store(&st.object))]);
            Ok(())
        })
        .map_err(|e| format!("the reference's JSON-LD: {e}"))?;
        return Ok(Answer::Graph(rows));
    }
    if let Some(b) = srj.get("boolean").and_then(Value::as_bool) {
        return Ok(Answer::Boolean(b));
    }
    let variables: Vec<String> = srj["head"]["vars"].as_array().into_iter().flatten().map(|v| v.as_str().unwrap().to_owned()).collect();
    let rows = srj["results"]["bindings"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|b| variables.iter().map(|v| b.get(v).map(T::of_json)).collect())
        .collect();
    Ok(Answer::Solutions { variables, rows, ordered })
}

/// Holds a syntax test: the query parses, or does not.
fn syntax(empty: &mut BeakGraph, test: &Test) -> Outcome {
    let text = std::fs::read(&test.query).unwrap();
    let parsed = String::from_utf8(text).map_err(|e| e.to_string()).and_then(|text| {
        empty.set_base(Some(&url_of(&test.query))).unwrap();
        empty.parse_query(&text).map(|_| ()).map_err(|e| e.to_string())
    });
    let (mut w3c, detail) = match (test.kind, &parsed) {
        (Kind::PositiveSyntax, Ok(())) | (Kind::NegativeSyntax, Err(_)) => ("PASS", String::new()),
        (Kind::PositiveSyntax, Err(e)) => ("FAIL", format!("\n      refused: {e}")),
        _ => ("FAIL", "\n      parsed".to_owned()),
    };
    // spargebra alone: the parser's failure if it does the same.
    if w3c == "FAIL" {
        let alone = std::fs::read_to_string(&test.query).map_err(|e| e.to_string()).and_then(|text| {
            spargebra::SparqlParser::new()
                .with_base_iri(url_of(&test.query))
                .unwrap()
                .parse_query(&text)
                .map(|_| ())
                .map_err(|e| e.to_string())
        });
        if alone.is_ok() == parsed.is_ok() {
            w3c = "ENGINE";
        }
    }
    Outcome { w3c, reference: "-", reference_passes: None, detail }
}

/// `expected.txt`: a test's key, its outcome against the suite and against
/// the reference, and why, for every test that is not `PASS SAME`.
/// With rdf-array off no test is `ARRAY`: one that is so with it on must pass.
fn expected_outcomes(rdf_array: bool) -> BTreeMap<String, (String, String)> {
    let text = std::fs::read_to_string(root().join("expected.txt")).unwrap_or_default();
    let mut outcomes = BTreeMap::new();
    for line in text.lines().map(str::trim).filter(|l| !l.is_empty() && !l.starts_with('#')) {
        let line = line.split_once(" #").map_or(line, |(l, _)| l);
        let fields: Vec<&str> = line.split_whitespace().collect();
        let [key, w3c, reference] = fields[..] else { panic!("expected.txt: not a key and two outcomes: {line}") };
        if w3c == "ARRAY" && !rdf_array {
            continue;
        }
        assert!(outcomes.insert(key.to_owned(), (w3c.to_owned(), reference.to_owned())).is_none(), "expected.txt: {key} twice");
    }
    outcomes
}

#[test]
fn w3c_sparql_query_suites() {
    hold_to_the_suites(false);
}

#[test]
fn w3c_sparql_query_suites_with_rdf_array_on() {
    hold_to_the_suites(true);
}

/// The reference's recorded answers, by test: to `reference.json`, recorded with
/// rdf-array on, `reference-off.json` has those that are others with it off.
fn recorded_answers(rdf_array: bool) -> HashMap<String, Value> {
    let read = |name: &str| -> HashMap<String, Value> {
        let text = std::fs::read_to_string(root().join(name));
        text.ok().map(|t| serde_json::from_str(&t).unwrap_or_else(|e| panic!("{name}: {e}"))).unwrap_or_default()
    };
    let mut answers = read("reference.json");
    if !rdf_array {
        answers.extend(read("reference-off.json"));
    }
    answers
}

fn hold_to_the_suites(rdf_array: bool) {
    let mode = if rdf_array { "on" } else { "off" };
    let tests = tests();
    let mut keys = BTreeSet::new();
    for t in &tests {
        assert!(keys.insert(&t.key), "two tests are {}", t.key);
    }
    let dir = std::env::temp_dir().join("beakgraph-tests").join(format!("sparql-suites-{mode}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let dump = std::env::var_os("BEAKGRAPH_SUITE_DUMP").map(|d| PathBuf::from(d).join(mode));
    if let Some(d) = &dump {
        std::fs::create_dir_all(d.join("data")).unwrap();
    }
    let mut run = Run { reference: recorded_answers(rdf_array), dump, corpus: Vec::new(), dir: dir.clone(), rdf_array };

    let empty_store = dir.join("empty.h5");
    StoreBuilder::new().write(&empty_store).unwrap();
    let mut empty = BeakGraph::open(&empty_store).unwrap().with_rdf_array(rdf_array);

    let expected = expected_outcomes(rdf_array);
    let mut counts: BTreeMap<String, usize> = BTreeMap::new();
    let mut wrong = Vec::new();
    let mut listing = String::new();
    for (n, test) in tests.iter().enumerate() {
        let outcome = match test.kind {
            Kind::Evaluation | Kind::Csv => run.evaluation(n, test),
            Kind::PositiveSyntax | Kind::NegativeSyntax => syntax(&mut empty, test),
        };
        *counts.entry(format!("{} {}", outcome.w3c, outcome.reference)).or_default() += 1;
        let got = (outcome.w3c.to_owned(), outcome.reference.to_owned());
        let ok_outcome = matches!(outcome.w3c, "PASS" | "VALUE") && matches!(outcome.reference, "SAME" | "-");
        let fine = match expected.get(&test.key) {
            Some(e) => *e == got,
            None => ok_outcome,
        };
        if let Some(passes) = outcome.reference_passes {
            *counts.entry(format!("reference {}", if passes { "passes" } else { "fails" })).or_default() += 1;
        }
        if !ok_outcome {
            let theirs = match outcome.reference_passes {
                Some(true) => "reference-passes",
                Some(false) => "reference-fails",
                None => "",
            };
            let _ = writeln!(listing, "{} {} {} {theirs}", test.key, outcome.w3c, outcome.reference);
        }
        if !fine {
            let was = expected.get(&test.key).map_or("PASS SAME".to_owned(), |(w, r)| format!("{w} {r}"));
            wrong.push(format!("{} {} {} (expected.txt: {was}){}", test.key, outcome.w3c, outcome.reference, outcome.detail));
        }
    }
    for key in expected.keys() {
        if !keys.contains(key) {
            wrong.push(format!("{key}: in expected.txt, not in the suites"));
        }
    }
    if let Some(d) = &run.dump {
        std::fs::write(d.join("corpus.json"), serde_json::to_string_pretty(&run.corpus).unwrap()).unwrap();
    }
    if let Some(out) = std::env::var_os("BEAKGRAPH_SUITE_LISTING") {
        std::fs::write(PathBuf::from(out).with_extension(mode), &listing).unwrap();
    }
    let _ = std::fs::remove_dir_all(&dir);
    eprintln!("rdf-array {mode}, {} tests: {counts:?}", tests.len());
    assert!(wrong.is_empty(), "{} tests are not as expected.txt says:\n{}", wrong.len(), wrong.join("\n"));
}
