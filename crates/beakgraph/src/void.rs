//! The VoID statistics graph a build may add (`-void`, `-voidsketch`, SPEC §10.1).
//!
//! The statistics are the reference's (`BGVoIDSD`): for the default graph
//! and for each named graph named by an IRI, the statements, predicates,
//! classes, distinct subjects and objects, typed entities, a partition per
//! predicate and per class, the vocabularies the predicates and classes come
//! from and, when the subjects' IRIs share a long enough prefix, its
//! `void:uriSpace`. They are counted over the quads as they are stored -
//! relabelled, numbers canonical - and each source quad counts, a repeated
//! one too. The graph they make is put in [`VOID_GRAPH`] as quads the
//! indexes hold and `numQuads` does not count.
//!
//! Distinct subjects, objects and class members are counted exactly, or, in
//! [`VoidMode::Sketch`], exactly up to 65,536 nodes a counter and estimated
//! past that by a HyperLogLog sketch whose registers, hash and estimate are
//! the reference's, so that the two report the same numbers.

use std::collections::{HashMap, HashSet};

use indexmap::IndexMap;

use crate::term::{Literal, Quad, RDF, Term, XSD, has_scheme};

pub use crate::export::VOID_GRAPH;

/// The `sd:Dataset` the statistics describe unless `-voidbase` names another.
pub const VOID_DATASET_IRI: &str = "urn:x-beakgraph:dataset";

const VOID: &str = "http://rdfs.org/ns/void#";
const SD: &str = "http://www.w3.org/ns/sparql-service-description#";

/// How distinct nodes are counted.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum VoidMode {
    /// Every node held: exact counts (`-void`).
    Exact,
    /// Exact up to [`SKETCH_EXACT_LIMIT`] nodes a counter, then estimated (`-voidsketch`).
    Sketch,
}

/// Distinct nodes a counter holds in [`VoidMode::Sketch`] before it spills into a sketch.
#[doc(hidden)]
pub const SKETCH_EXACT_LIMIT: usize = 1 << 16;

/// The statistics of a build, quad by quad.
#[derive(Debug)]
#[doc(hidden)]
pub struct VoidStats {
    dataset: String,
    limit: usize,
    default: Stats,
    named: IndexMap<Term, Stats>,
}

impl VoidStats {
    /// Statistics counted as `mode` says, describing the dataset `dataset`
    /// ([`VOID_DATASET_IRI`] unless the build names another).
    pub fn new(mode: VoidMode, dataset: &str) -> Self {
        let limit = match mode {
            VoidMode::Exact => usize::MAX,
            VoidMode::Sketch => SKETCH_EXACT_LIMIT,
        };
        VoidStats { dataset: dataset.to_owned(), limit, default: Stats::new(limit), named: IndexMap::new() }
    }

    /// Counts a quad as it is stored.
    pub fn add(&mut self, quad: &Quad) {
        let stats = if quad.graph.is_default_graph() || matches!(&quad.graph, Term::Iri(i) if &**i == crate::term::DEFAULT_GRAPH_NODE) {
            &mut self.default
        } else {
            if !self.named.contains_key(&quad.graph) {
                self.named.insert(quad.graph.clone(), Stats::new(self.limit));
            }
            self.named.get_mut(&quad.graph).expect("inserted above")
        };
        stats.add(quad);
    }

    /// The statements of the statistics graph, in [`VOID_GRAPH`]. Its blank
    /// nodes are labelled `v` and a number, after every label a build gives
    /// the source's blank nodes, so that theirs keep the ids they would have
    /// without the statistics.
    pub fn quads(&self) -> Vec<Quad> {
        let mut out = Out { quads: Vec::new(), next: 0 };
        let dataset = Term::iri(self.dataset.as_str());
        out.add(&dataset, &rdf("type"), sd("Dataset"));
        let default = out.blank();
        out.add(&default, &rdf("type"), sd("Graph"));
        self.default.describe(&default, &mut out);
        out.add(&dataset, &sd("defaultGraph"), default);
        for (graph, stats) in &self.named {
            if !matches!(graph, Term::Iri(_)) {
                continue; // a graph named by a blank node has no name to describe it by
            }
            let named = out.blank();
            out.add(&named, &rdf("type"), sd("NamedGraph"));
            out.add(&named, &sd("name"), graph.clone());
            let description = out.blank();
            out.add(&description, &rdf("type"), sd("Graph"));
            stats.describe(&description, &mut out);
            out.add(&named, &sd("graph"), description);
            out.add(&dataset, &sd("namedGraph"), named);
        }
        // A model is a set: a statement made twice is one.
        let mut seen = HashSet::new();
        out.quads.retain(|q| seen.insert(q.clone()));
        out.quads
    }
}

struct Out {
    quads: Vec<Quad>,
    next: u64,
}

impl Out {
    fn blank(&mut self) -> Term {
        let label = format!("v{:020}", self.next);
        self.next += 1;
        Term::blank(label)
    }

    fn add(&mut self, subject: &Term, predicate: &Term, object: Term) {
        self.quads.push(Quad { graph: Term::iri(VOID_GRAPH), subject: subject.clone(), predicate: predicate.clone(), object });
    }
}

fn rdf(local: &str) -> Term {
    Term::iri(format!("{RDF}{local}"))
}

fn sd(local: &str) -> Term {
    Term::iri(format!("{SD}{local}"))
}

fn void(local: &str) -> Term {
    Term::iri(format!("{VOID}{local}"))
}

/// A count as Jena's `addLiteral(long)` writes it: an `xsd:long`.
fn long(n: u64) -> Term {
    Term::Literal(Literal::typed(n.to_string(), format!("{XSD}long")))
}

/// The statistics of one graph.
#[derive(Debug)]
struct Stats {
    limit: usize,
    triples: u64,
    predicates: IndexMap<Term, u64>,
    classes: IndexMap<Term, Distinct>,
    subjects: Distinct,
    objects: Distinct,
    /// Subjects with a class: an entity counts once, however many classes it has.
    typed: Distinct,
    /// The longest common prefix of the absolute subject IRIs; `None` before the first.
    prefix: Option<String>,
}

impl Stats {
    fn new(limit: usize) -> Self {
        Stats {
            limit,
            triples: 0,
            predicates: IndexMap::new(),
            classes: IndexMap::new(),
            subjects: Distinct::new(limit),
            objects: Distinct::new(limit),
            typed: Distinct::new(limit),
            prefix: None,
        }
    }

    fn add(&mut self, quad: &Quad) {
        self.triples += 1;
        match self.predicates.get_mut(&quad.predicate) {
            Some(n) => *n += 1,
            None => {
                self.predicates.insert(quad.predicate.clone(), 1);
            }
        }
        self.subjects.add(&quad.subject);
        self.objects.add(&quad.object);
        if let Term::Iri(iri) = &quad.subject {
            if has_scheme(iri) {
                self.shorten_prefix(iri);
            }
        }
        let is_type = matches!(&quad.predicate, Term::Iri(p) if p.strip_prefix(RDF) == Some("type"));
        if is_type && matches!(quad.object, Term::Iri(_)) && matches!(quad.subject, Term::Iri(_)) {
            if !self.classes.contains_key(&quad.object) {
                self.classes.insert(quad.object.clone(), Distinct::new(self.limit));
            }
            self.classes.get_mut(&quad.object).expect("inserted above").add(&quad.subject);
            self.typed.add(&quad.subject);
        }
    }

    fn shorten_prefix(&mut self, iri: &str) {
        match &mut self.prefix {
            None => self.prefix = Some(iri.to_owned()),
            Some(prefix) => {
                let common: usize = prefix.chars().zip(iri.chars()).take_while(|(a, b)| a == b).map(|(a, _)| a.len_utf8()).sum();
                prefix.truncate(common);
            }
        }
    }

    fn describe(&self, graph: &Term, out: &mut Out) {
        out.add(graph, &rdf("type"), void("Dataset"));
        out.add(graph, &void("triples"), long(self.triples));
        out.add(graph, &void("classes"), long(self.classes.len() as u64));
        out.add(graph, &void("properties"), long(self.predicates.len() as u64));
        out.add(graph, &void("distinctSubjects"), long(self.subjects.count()));
        out.add(graph, &void("distinctObjects"), long(self.objects.count()));
        out.add(graph, &void("entities"), long(self.typed.count()));
        // The namespaces of the predicates and the classes: the vocabularies the data draws on.
        let mut vocabularies: Vec<String> = Vec::new();
        for (predicate, n) in &self.predicates {
            if let Term::Iri(iri) = predicate {
                if has_scheme(iri) {
                    vocabularies.push(namespace(iri));
                }
                let partition = out.blank();
                out.add(graph, &void("propertyPartition"), partition.clone());
                out.add(&partition, &void("property"), predicate.clone());
                out.add(&partition, &void("triples"), long(*n));
            }
        }
        for (class, members) in &self.classes {
            if let Term::Iri(iri) = class {
                if has_scheme(iri) {
                    vocabularies.push(namespace(iri));
                }
                let partition = out.blank();
                out.add(graph, &void("classPartition"), partition.clone());
                out.add(&partition, &void("class"), class.clone());
                out.add(&partition, &void("entities"), long(members.count()));
            }
        }
        for vocabulary in vocabularies {
            out.add(graph, &void("vocabulary"), Term::iri(vocabulary));
        }
        if let Some(space) = self.prefix.as_deref().map(trim_to_namespace) {
            if space.encode_utf16().count() > 10 {
                out.add(graph, &void("uriSpace"), Term::Literal(Literal::simple(space)));
                out.add(graph, &void("uriRegexPattern"), Term::Literal(Literal::simple(format!("^{}.*$", java_quote(space)))));
            }
        }
    }
}

/// An IRI's namespace as the reference takes it: up to its last `#`, or its
/// last `/` when it has none, or the IRI and a `#` when it has neither.
fn namespace(iri: &str) -> String {
    match iri.rfind('#').or_else(|| iri.rfind('/')) {
        Some(i) => iri[..=i].to_owned(),
        None => format!("{iri}#"),
    }
}

/// A prefix cut back to its last `/` or `#`, unless that is its first character.
fn trim_to_namespace(prefix: &str) -> &str {
    match prefix.rfind(['/', '#']) {
        Some(cut) if cut > 0 => &prefix[..=cut],
        _ => prefix,
    }
}

/// Java's `Pattern.quote`: the text between `\Q` and `\E`, a `\E` in it broken out.
fn java_quote(s: &str) -> String {
    if !s.contains("\\E") {
        return format!("\\Q{s}\\E");
    }
    let mut out = String::from("\\Q");
    let mut rest = s;
    while let Some(i) = rest.find("\\E") {
        out.push_str(&rest[..i]);
        out.push_str("\\E\\\\E\\Q");
        rest = &rest[i + 2..];
    }
    out.push_str(rest);
    out.push_str("\\E");
    out
}

/// A count of distinct nodes: exact up to its limit, a sketch past it.
#[derive(Debug)]
enum Distinct {
    Exact { nodes: HashSet<Term>, limit: usize },
    Sketch(Box<HyperLogLog>),
}

impl Distinct {
    fn new(limit: usize) -> Self {
        Distinct::Exact { nodes: HashSet::new(), limit }
    }

    fn add(&mut self, node: &Term) {
        match self {
            Distinct::Exact { nodes, limit } => {
                if nodes.contains(node) {
                    return;
                }
                nodes.insert(node.clone());
                if nodes.len() > *limit {
                    let mut sketch = HyperLogLog::new();
                    for n in nodes.iter() {
                        sketch.add(node_hash(n));
                    }
                    *self = Distinct::Sketch(Box::new(sketch));
                }
            }
            Distinct::Sketch(sketch) => sketch.add(node_hash(node)),
        }
    }

    fn count(&self) -> u64 {
        match self {
            Distinct::Exact { nodes, .. } => nodes.len() as u64,
            Distinct::Sketch(sketch) => sketch.estimate(),
        }
    }
}

const P: u32 = 14;
const M: usize = 1 << P;

/// The reference's HyperLogLog: 2^14 registers, the top 14 bits of a hash
/// choosing one and the rest's leading zeros its rank, with linear counting
/// for small cardinalities.
#[derive(Debug)]
#[doc(hidden)]
pub struct HyperLogLog {
    registers: Box<[u8]>,
}

impl Default for HyperLogLog {
    fn default() -> Self {
        Self::new()
    }
}

impl HyperLogLog {
    /// A sketch that has seen nothing.
    pub fn new() -> Self {
        HyperLogLog { registers: vec![0; M].into_boxed_slice() }
    }

    /// Records a well-mixed 64-bit hash.
    pub fn add(&mut self, hash: u64) {
        let index = (hash >> (64 - P)) as usize;
        let w = hash << P;
        let rank = if w == 0 { (64 - P + 1) as u8 } else { (w.leading_zeros() + 1) as u8 };
        if self.registers[index] < rank {
            self.registers[index] = rank;
        }
    }

    /// The estimate, rounded as Java's `Math.round` rounds.
    pub fn estimate(&self) -> u64 {
        let m = M as f64;
        let alpha = 0.7213 / (1.0 + 1.079 / m);
        let mut sum = 0.0;
        let mut zeros = 0u32;
        for &r in self.registers.iter() {
            sum += 1.0 / (1u64 << r) as f64;
            if r == 0 {
                zeros += 1;
            }
        }
        let mut e = alpha * m * m / sum;
        if e <= 2.5 * m && zeros > 0 {
            e = m * (m / f64::from(zeros)).ln();
        }
        (e + 0.5).floor() as u64
    }
}

/// splitmix64's finalizer.
#[doc(hidden)]
pub fn mix64(z: u64) -> u64 {
    let z = (z ^ (z >> 30)).wrapping_mul(0xBF58476D1CE4E5B9);
    let z = (z ^ (z >> 27)).wrapping_mul(0x94D049BB133111EB);
    z ^ (z >> 31)
}

const GOLDEN: u64 = 0x9E3779B97F4A7C15;

/// A rolling polynomial over the text's UTF-16 code units, as Java's chars.
fn poly(seed: u64, s: &str) -> u64 {
    let mut h = seed.wrapping_mul(GOLDEN);
    for unit in s.encode_utf16() {
        h = h.wrapping_mul(31).wrapping_add(u64::from(unit));
    }
    h
}

/// The reference's hash of a node (`DistinctNodeCounter.hash`): a polynomial
/// over its kind and text, structural for triple terms and sequences,
/// finished by [`mix64`].
#[doc(hidden)]
pub fn node_hash(term: &Term) -> u64 {
    let h = match term {
        Term::Iri(iri) => poly(11, iri),
        Term::Blank(label) => poly(13, label),
        Term::Literal(l) => {
            let mut h = poly(17, l.lexical());
            h = h.wrapping_mul(31).wrapping_add(poly(19, l.datatype()));
            if let Some(lang) = l.language().filter(|l| !l.is_empty()) {
                h = h.wrapping_mul(31).wrapping_add(poly(23, lang));
            }
            if let Some(d) = l.direction() {
                h = h.wrapping_mul(31).wrapping_add(if d == crate::term::Direction::Ltr { 37 } else { 41 });
            }
            h
        }
        Term::Triple(t) => {
            let mut h = 43u64.wrapping_mul(GOLDEN);
            for part in [&t.subject, &t.predicate, &t.object] {
                h = h.wrapping_mul(31).wrapping_add(node_hash(part));
            }
            h
        }
        Term::Sequence(elements) => {
            let mut h = 47u64.wrapping_mul(GOLDEN);
            for e in elements {
                h = h.wrapping_mul(31).wrapping_add(e.as_ref().map_or(53, node_hash));
            }
            h
        }
    };
    mix64(h)
}

/// Counts what the statistics of `quads` would say, by predicate: a helper
/// for tests and tools that read a statistics graph back.
#[doc(hidden)]
pub fn counts(quads: &[Quad]) -> HashMap<String, Vec<String>> {
    let mut out: HashMap<String, Vec<String>> = HashMap::new();
    for q in quads {
        if let (Term::Iri(p), Term::Literal(l)) = (&q.predicate, &q.object) {
            out.entry(p.to_string()).or_default().push(l.lexical().to_owned());
        }
    }
    for v in out.values_mut() {
        v.sort();
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn quad(g: Option<&str>, s: &str, p: &str, o: Term) -> Quad {
        let term = |t: &str| if let Some(b) = t.strip_prefix("_:") { Term::blank(b) } else { Term::iri(t) };
        Quad { graph: term(g.unwrap_or(crate::term::DEFAULT_GRAPH)), subject: term(s), predicate: Term::iri(p), object: o }
    }

    #[test]
    fn the_hash_reads_text_as_java_does() {
        assert_eq!(mix64(0), 0);
        assert_eq!(poly(11, ""), 11u64.wrapping_mul(GOLDEN));
        // A character outside the BMP is two UTF-16 units, as in Java.
        assert_eq!(poly(11, "\u{1F600}"), poly(11, "").wrapping_mul(31).wrapping_add(0xD83D).wrapping_mul(31).wrapping_add(0xDE00));
        // A slot is a constant of its own, not the hash of anything.
        let seq = |e: Option<Term>| node_hash(&Term::Sequence(vec![e]));
        assert_ne!(seq(None), seq(Some(Term::iri(""))));
    }

    #[test]
    fn small_sketches_count_exactly() {
        let mut h = HyperLogLog::new();
        for i in 0..1000u64 {
            h.add(mix64(i.wrapping_mul(GOLDEN)));
        }
        assert!((990..=1010).contains(&h.estimate()), "{}", h.estimate());
    }

    #[test]
    fn namespaces_and_prefixes_are_cut_as_the_reference_cuts_them() {
        assert_eq!(namespace("http://ex.org/a#b"), "http://ex.org/a#");
        assert_eq!(namespace("http://ex.org/a/b"), "http://ex.org/a/");
        assert_eq!(namespace("urn:x:y"), "urn:x:y#");
        assert_eq!(trim_to_namespace("http://ex.org/s1"), "http://ex.org/");
        assert_eq!(trim_to_namespace("/abc"), "/abc");
        assert_eq!(java_quote("a.b"), "\\Qa.b\\E");
        assert_eq!(java_quote("a\\Eb"), "\\Qa\\E\\\\E\\Qb\\E");
    }

    #[test]
    fn statistics_describe_each_graph() {
        let mut v = VoidStats::new(VoidMode::Exact, VOID_DATASET_IRI);
        let t = "http://www.w3.org/1999/02/22-rdf-syntax-ns#type";
        v.add(&quad(None, "http://example.org/data/s1", t, Term::iri("http://example.org/ns#C")));
        v.add(&quad(None, "http://example.org/data/s1", t, Term::iri("http://example.org/ns#D")));
        v.add(&quad(None, "http://example.org/data/s2", "http://example.org/ns#p", Term::Literal(Literal::simple("x"))));
        v.add(&quad(None, "http://example.org/data/s2", "http://example.org/ns#p", Term::Literal(Literal::simple("x"))));
        v.add(&quad(Some("http://example.org/g"), "_:b1", "http://example.org/ns#p", Term::iri("http://example.org/data/s1")));
        v.add(&quad(Some("_:g"), "_:b1", "http://example.org/ns#p", Term::iri("http://example.org/data/s1")));
        let quads = v.quads();
        let c = counts(&quads);
        assert_eq!(c[&format!("{VOID}triples")], ["1", "1", "2", "2", "4"]);
        assert_eq!(c[&format!("{VOID}entities")], ["0", "1", "1", "1"]);
        assert_eq!(c[&format!("{VOID}distinctSubjects")], ["1", "2"]);
        assert_eq!(c[&format!("{VOID}uriSpace")], ["http://example.org/data/"]);
        // The default graph and one named graph; the one named by a blank node is not described.
        assert_eq!(quads.iter().filter(|q| q.predicate == sd("graph")).count(), 1);
        assert!(quads.iter().all(|q| q.graph == Term::iri(VOID_GRAPH)));
    }
}
