//! `-export JSON-LD`, as the reference writes it.
//!
//! The reference copies the store's statements into an in-memory Jena
//! dataset and hands that to Jena's JSON-LD writer, which has Titanium turn
//! the statements into JSON-LD (`fromRdf`), compact it against a context of
//! the dataset's prefixes - none - and writes the result pretty-printed by
//! the Jakarta JSON library (Parsson). Each step is followed here:
//!
//! - the statements are read as the reference's dataset gives them (the
//!   default graph, then the named graphs in id order, each in subject,
//!   predicate, object order) and put in the order Jena's in-memory dataset
//!   gives them back: graphs by the hash order of a `java.util.HashMap` of
//!   their names, subjects last in first out, a subject's statements last in
//!   first out - but for a subject with more than sixteen, whose sixteenth
//!   and earlier come after the rest, first in first out (`GraphMemFast`);
//! - Titanium's `fromRdf` (1.7.0, `QuadsToJsonld`): lists made of
//!   `rdf:first` and `rdf:rest`, `rdf:type` as `@type`, `rdf:JSON` as `@json`,
//!   a base direction as an `i18n` datatype (the reference sets no
//!   `rdfDirection`);
//! - expansion and compaction against an empty context: a property that is
//!   not an absolute IRI is dropped, a language tag lowercased, a single
//!   value unwrapped, `<>` written as `"@id": null`;
//! - Parsson's pretty printer: four spaces an indent, numbers as Java's
//!   `int`, `long` or `BigDecimal` print them.
//!
//! Triple terms and sequences have no JSON-LD form: such a store is refused,
//! as the reference refuses it.
//!
//! [`write_graph_jsonld`] writes a `CONSTRUCT`'s or `DESCRIBE`'s answer as the
//! reference's endpoint does: the triples into a Jena graph in the order they
//! came, the same steps, but compaction against a context of the query's
//! prefixes - in the order of the `java.util.HashMap` Jena copies them into,
//! the empty prefix as `@vocab` - written after the graph.

use std::collections::{HashMap, HashSet};
use std::io::Write;

use indexmap::IndexMap;

use super::java::{bucket, string_hash as java_string_hash};
use super::{Exported, Resolver, is_metadata_graph};
use crate::dict::IdSpace;
use crate::rdf::jsonld::context::{Loader, Runtime};
use crate::rdf::jsonld::expand::expand_document;
use crate::rdf::jsonld::json::{self, Json, Object};
use crate::rdf::jsonld::nodemap::blank_well_formed;
use crate::rdf::jsonld::uri::{JavaUri, is_absolute};
use crate::rdf::jsonld::{DEEPEST, on_a_stack, too_deep};
use crate::store::BeakGraph;
use crate::term::{DEFAULT_GRAPH, DEFAULT_GRAPH_NODE, Literal, RDF_FIRST, RDF_NIL, RDF_REST, Term, UNION_GRAPH, XSD_STRING};
use crate::{Error, Result};

const I18N_BASE: &str = "https://www.w3.org/ns/i18n#";
const RDF_JSON: &str = "http://www.w3.org/1999/02/22-rdf-syntax-ns#JSON";
const RDF_TYPE: &str = "http://www.w3.org/1999/02/22-rdf-syntax-ns#type";
const RDF_LIST: &str = "http://www.w3.org/1999/02/22-rdf-syntax-ns#List";

/// Writes the store as JSON-LD, its relative IRIs resolved against `base`
/// when there is one and written as stored when not.
pub fn write_jsonld(bg: &BeakGraph, out: impl Write, base: Option<&str>) -> Result<Exported> {
    let (text, exported) = on_a_stack(|| {
        let resolver = Resolver::new(base);
        let (dataset, exported) = copy(bg, &resolver)?;
        let mut from_rdf = FromRdf::default();
        for (graph, s, p, o) in dataset.stream() {
            from_rdf.quad(graph, s, p, o)?;
        }
        let text = document(from_rdf.into_json_ld()?, &Context::default())?;
        Ok((text, Exported { relative_iris: resolver.unresolved.get(), ..exported }))
    })?;
    write_document(&text, out)?;
    Ok(exported)
}

/// Writes a graph - the answer of a `CONSTRUCT` or a `DESCRIBE`, its triples
/// in the order the query gave them - as the reference's endpoint writes it
/// (`RDFDataMgr.write(out, model, RDFFormat.JSONLD)`, the model's prefixes the
/// query's): compacted against a context of `prefixes`, the query's `PREFIX`
/// declarations in their order. A triple term or a sequence is refused.
pub fn write_graph_jsonld(triples: &[(Term, Term, Term)], prefixes: &[(String, String)], out: impl Write) -> Result<()> {
    let text = on_a_stack(|| {
        let mut graph = ValueGraph::default();
        for (s, p, o) in triples {
            let refuse = |t: &Term| matches!(t, Term::Triple(_) | Term::Sequence(_));
            if refuse(s) || refuse(o) {
                return Err(Error::unsupported("JSON-LD cannot represent RDF 1.2 triple terms or RDF-array sequences"));
            }
            graph.add(s, p, o);
        }
        let mut from_rdf = FromRdf::default();
        for (s, p, o) in graph.triples() {
            from_rdf.quad(None, s, p, o)?;
        }
        document(from_rdf.into_json_ld()?, &Context::of(prefixes))
    })?;
    write_document(&text, out)
}

fn write_document(text: &str, mut out: impl Write) -> Result<()> {
    out.write_all(text.as_bytes())?;
    out.flush()?;
    Ok(())
}

/// The steps after `fromRdf`: the JSON-LD expanded with `context`, compacted
/// against it, printed.
fn document(array: Vec<Json>, context: &Context) -> Result<String> {
    let mut document = Object::new();
    document.insert("@context".into(), Json::Object(context.json()));
    document.insert("@graph".into(), Json::Array(array));
    let runtime = Runtime { loader: &NoContexts, context_cache: Default::default() };
    let expanded = expand_document(&runtime, &Json::Object(document), None::<JavaUri>)?;
    let compacted = compact_document(expanded.into_array(), context)?;
    let mut text = crate::rdf::jsonld::json::pretty(&compacted)?;
    text.push('\n');
    Ok(text)
}

/// A context of prefixes, as Jena's JSON-LD writer makes one of a prefix map
/// and Titanium holds it.
#[derive(Default)]
struct Context {
    /// Each prefix and its IRI, in the order the context lists them.
    terms: Vec<(String, String)>,
    /// Each prefix, with whether Titanium makes compact IRIs with it (its "prefix flag").
    names: HashMap<String, bool>,
    /// The prefixes of each IRI.
    iris: HashMap<String, Names>,
    /// How long those IRIs are, each length once.
    lengths: Vec<usize>,
    /// The empty prefix's IRI.
    vocab: Option<String>,
}

/// The prefixes that name one IRI.
#[derive(Default)]
struct Names {
    /// The term for the IRI itself: the shortest, then the least (the inverse context's choice).
    term: Option<String>,
    /// Those that make compact IRIs, the least first. None has a `:` in it, so that what follows theirs
    /// changes nothing in their order.
    compact: Vec<String>,
}

impl Context {
    /// The context of a query's prefixes, in the order Jena gives them back
    /// (`java::prefix_map`).
    fn of(prefixes: &[(String, String)]) -> Context {
        let entries = super::java::prefix_map(prefixes);
        let mut context = Context::default();
        for (name, iri) in &entries {
            if name.is_empty() {
                context.vocab = Some(iri.clone());
                continue;
            }
            // TermDefinitionBuilder 14.2.5: a simple term, its IRI ending with a gen-delim.
            let delimited = iri.ends_with([':', '/', '?', '#', '[', ']', '@']) && JavaUri::parse(&iri[..iri.len() - 1]).is_some();
            let prefix = !name.contains(':') && !name.contains('/') && (delimited || iri.starts_with("_:"));
            context.terms.push((name.clone(), iri.clone()));
            context.names.insert(name.clone(), prefix);
            let names = context.iris.entry(iri.clone()).or_default();
            let shorter =
                |a: &str, b: &str| a.encode_utf16().count().cmp(&b.encode_utf16().count()).then_with(|| java_compare(a, b)).is_lt();
            if names.term.as_ref().is_none_or(|term| shorter(name, term)) {
                names.term = Some(name.clone());
            }
            if prefix {
                names.compact.push(name.clone());
            }
        }
        for names in context.iris.values_mut() {
            names.compact.sort_by(|a, b| java_compare(&format!("{a}:"), &format!("{b}:")));
        }
        context.lengths = context.iris.keys().map(String::len).collect();
        context.lengths.sort_unstable();
        context.lengths.dedup();
        context
    }

    /// The context as the document holds it: the prefixes, then `@vocab`.
    fn json(&self) -> Object {
        let mut o = Object::new();
        for (name, iri) in &self.terms {
            o.insert(name.clone(), Json::string(iri.clone()));
        }
        if let Some(vocab) = &self.vocab {
            o.insert("@vocab".into(), Json::string(vocab.clone()));
        }
        o
    }

    fn is_empty(&self) -> bool {
        self.terms.is_empty() && self.vocab.is_none()
    }

    fn has_term(&self, name: &str) -> bool {
        self.names.contains_key(name)
    }

    /// Titanium's IRI compaction (`UriCompaction`) against prefixes: a term
    /// for the IRI itself, then (for a property or a type) what follows
    /// `@vocab`, then the compact IRI that sorts first.
    fn iri(&self, iri: &str, vocab: bool) -> Result<String> {
        if self.is_empty() {
            return Ok(iri.to_owned());
        }
        if vocab {
            if let Some(term) = self.iris.get(iri).and_then(|names| names.term.as_ref()) {
                return Ok(term.clone());
            }
            if let Some(v) = &self.vocab
                && iri.len() > v.len()
                && iri.starts_with(v.as_str())
                && !self.has_term(&iri[v.len()..])
            {
                return Ok(iri[v.len()..].to_owned());
            }
        }
        let mut compact: Option<String> = None;
        for &length in self.lengths.iter().take_while(|&&length| length < iri.len()) {
            let Some(names) = iri.get(..length).and_then(|start| self.iris.get(start)) else { continue };
            let candidate = names.compact.iter().map(|name| format!("{name}:{}", &iri[length..])).find(|c| !self.has_term(c));
            if let Some(candidate) = candidate
                && compact.as_ref().is_none_or(|c| java_compare(&candidate, c).is_lt())
            {
                compact = Some(candidate);
            }
        }
        if let Some(c) = compact {
            return Ok(c);
        }
        // An absolute IRI without an authority whose scheme is a prefix would read back as a compact IRI.
        if let Some((scheme, rest)) = iri.split_once(':') {
            let is_scheme = scheme.starts_with(|c: char| c.is_ascii_alphabetic())
                && scheme.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.'));
            if is_scheme && !rest.starts_with("//") && self.names.get(scheme) == Some(&true) {
                return Err(Error::invalid(format!(
                    "JSON-LD: the IRI <{iri}> is confused with the prefix {scheme}: (IRI_CONFUSED_WITH_PREFIX)"
                )));
            }
        }
        Ok(iri.to_owned())
    }
}

/// Java's `String.compareTo`: by UTF-16 code units.
fn java_compare(a: &str, b: &str) -> std::cmp::Ordering {
    a.encode_utf16().cmp(b.encode_utf16())
}

/// No context is loaded: the one compacted against is empty.
struct NoContexts;

impl Loader for NoContexts {
    fn load(&self, uri: &JavaUri) -> Result<Json> {
        Err(Error::invalid(format!("no context is loaded: {}", uri.as_str())))
    }
}

/// A term as the reference's export maps it: its IRIs, and a literal's datatype, resolved against the base.
fn mapped(term: Term, resolver: &Resolver<'_>) -> Result<Term> {
    Ok(match term {
        Term::Iri(i) => Term::Iri(resolver.map(&i).into_owned().into()),
        Term::Literal(l) if l.language().is_none() => {
            let dt = resolver.map(l.datatype()).into_owned();
            if dt == l.datatype() { Term::Literal(l) } else { Term::Literal(Literal::typed(l.lexical(), dt)) }
        }
        Term::Triple(_) => {
            return Err(Error::unsupported(format!(
                "JSON-LD cannot represent RDF 1.2 triple terms (the store holds {term}); export as NT, NQ, TTL or TRIG instead"
            )));
        }
        Term::Sequence(_) => {
            return Err(Error::unsupported(format!(
                "JSON-LD cannot represent RDF-array sequences (the store holds {term}); export as NT, NQ, TTL or TRIG instead"
            )));
        }
        other => other,
    })
}

/// The statements as the reference's export copies them into Jena's in-memory dataset.
fn copy(bg: &BeakGraph, resolver: &Resolver<'_>) -> Result<(JenaDataset, Exported)> {
    let dictionary = bg.dictionary();
    let mut dataset = JenaDataset::default();
    let mut exported = Exported::default();
    let mut graphs: Vec<(u64, Option<Term>)> = Vec::new();
    if let Some(g) = bg.default_graph_id()? {
        graphs.push((g, None));
    }
    let mut sentinels = Vec::new();
    for name in [DEFAULT_GRAPH, DEFAULT_GRAPH_NODE, UNION_GRAPH] {
        sentinels.extend(dictionary.locate(IdSpace::Entity, &Term::iri(name))?);
    }
    for g in bg.graph_ids_raw() {
        if sentinels.contains(&g) {
            continue;
        }
        let name = dictionary.entity(g)?;
        if is_metadata_graph(&name) {
            continue;
        }
        graphs.push((g, Some(mapped(name, resolver)?)));
    }
    for (g, name) in graphs {
        let mut any = false;
        for ids in bg.quad_ids_raw(g, None, None, None) {
            let s = mapped(dictionary.term(IdSpace::Entity, ids.subject)?, resolver)?;
            let p = mapped(dictionary.term(IdSpace::Predicate, ids.predicate)?, resolver)?;
            let o = mapped(dictionary.term(IdSpace::Object, ids.object)?, resolver)?;
            dataset.add(name.as_ref(), s, p, o);
            exported.quads += 1;
            any = true;
        }
        if any {
            exported.graphs += 1;
            exported.named_graphs |= name.is_some();
        }
    }
    Ok((dataset, exported))
}

/// A graph as Jena's `GraphMemFast` holds it: what comes out, and in what order.
struct JenaGraph<N = Term> {
    /// Each subject's statements, subjects in the order they came.
    subjects: IndexMap<N, Bunch<N>>,
}

impl<N> Default for JenaGraph<N> {
    fn default() -> Self {
        JenaGraph { subjects: IndexMap::new() }
    }
}

/// The statements of one subject: an array of up to sixteen, then a hash set.
enum Bunch<N> {
    Array(Vec<(N, N)>),
    Hashed(Vec<(N, N)>, HashSet<(N, N)>),
}

impl<N: Clone + Eq + std::hash::Hash> JenaGraph<N> {
    fn add(&mut self, s: N, p: N, o: N) {
        let t = (p, o);
        let Some(bunch) = self.subjects.get_mut(&s) else {
            self.subjects.insert(s, Bunch::Array(vec![t]));
            return;
        };
        // A full array becomes a hash set, which takes the array's statements last first.
        if let Bunch::Array(v) = bunch
            && v.len() == 16
        {
            let reversed: Vec<(N, N)> = v.iter().rev().cloned().collect();
            let set = reversed.iter().cloned().collect();
            *bunch = Bunch::Hashed(reversed, set);
        }
        match bunch {
            Bunch::Array(v) => {
                if !v.contains(&t) {
                    v.push(t);
                }
            }
            Bunch::Hashed(v, set) => {
                if set.insert(t.clone()) {
                    v.push(t);
                }
            }
        }
    }

    /// The statements as `stream()` gives them: every container read from its end.
    fn triples(&self) -> impl Iterator<Item = (&N, &N, &N)> {
        self.subjects.iter().rev().flat_map(|(s, bunch)| {
            let v = match bunch {
                Bunch::Array(v) | Bunch::Hashed(v, _) => v,
            };
            v.iter().rev().map(move |(p, o)| (s, p, o))
        })
    }
}

/// A graph as Jena's `GraphMemValue` holds it - the graph of
/// `ModelFactory.createDefaultModel()`, which the reference's endpoint puts a
/// `CONSTRUCT`'s answer in: subjects in a `HashCommon` table, each subject's
/// statements in an array of up to nine, read from its end, then in a
/// `HashCommon` table of their own. A table probes down from
/// `hash × 127 mod capacity`, is half full at most, grows to a prime past twice
/// its size, and is read from its last slot to its first.
///
/// A literal's hash takes in its datatype object's identity hash, which
/// changes from one run of the reference to the next: the order of the
/// statements of a subject with more than nine, some of them literals, is
/// not one the reference keeps either. The datatype IRI's hash stands in.
#[derive(Default)]
pub(super) struct ValueGraph {
    subjects: Option<Table<Term, ValueBunch>>,
}

enum ValueBunch {
    Array(Vec<(Term, Term)>),
    Hashed(Table<(Term, Term), ()>),
}

/// Jena's `HashCommon`: keys with their hashes, and a value each.
struct Table<K, V> {
    slots: Vec<Option<(K, i32, V)>>,
    size: usize,
    threshold: usize,
}

impl<K: PartialEq, V> Table<K, V> {
    fn new(capacity: usize) -> Self {
        Table { slots: (0..capacity).map(|_| None).collect(), size: 0, threshold: capacity / 2 }
    }

    /// `Ok` the slot `key` is in, or `Err` the free slot it would go in.
    fn find(&self, key: &K, hash: i32) -> std::result::Result<usize, usize> {
        let capacity = self.slots.len();
        let mut i = (hash.wrapping_mul(127) & 0x7fff_ffff) as usize % capacity;
        loop {
            match &self.slots[i] {
                None => return Err(i),
                Some((k, _, _)) if k == key => return Ok(i),
                Some(_) => i = if i == 0 { capacity - 1 } else { i - 1 },
            }
        }
    }

    fn grow(&mut self) {
        let capacity = next_size(self.slots.len() * 2);
        let old = std::mem::replace(&mut self.slots, (0..capacity).map(|_| None).collect());
        self.threshold = capacity / 2;
        for (key, hash, value) in old.into_iter().flatten() {
            let i = self.find(&key, hash).expect_err("keys are distinct");
            self.slots[i] = Some((key, hash, value));
        }
    }

    /// The entries from the last slot to the first.
    fn entries(&self) -> impl Iterator<Item = &(K, i32, V)> {
        self.slots.iter().rev().flatten()
    }
}

/// `HashCommon.nextSize`: the first of its primes past `at_least`.
fn next_size(at_least: usize) -> usize {
    const PRIMES: [usize; 28] = [
        7,
        19,
        37,
        79,
        149,
        307,
        617,
        1237,
        2477,
        4957,
        9923,
        19_853,
        39_709,
        79_423,
        158_849,
        317_701,
        635_413,
        1_270_849,
        2_541_701,
        5_083_423,
        10_166_857,
        20_333_759,
        40_667_527,
        81_335_047,
        162_670_111,
        325_340_233,
        650_680_469,
        982_451_653,
    ];
    PRIMES.into_iter().find(|&p| p > at_least).unwrap_or(at_least | 1)
}

/// Jena's `Node.hashCode` (see [`ValueGraph`] for a literal's).
fn value_node_hash(t: &Term) -> i32 {
    match t {
        Term::Literal(l) => {
            let lang = l.language().unwrap_or("");
            let datatype = l.language().map_or(l.datatype(), |_| "http://www.w3.org/1999/02/22-rdf-syntax-ns#langString");
            // Objects.hash(lexicalForm, lang, dtype)
            let h = 31i32.wrapping_add(java_string_hash(l.lexical()));
            let h = h.wrapping_mul(31).wrapping_add(java_string_hash(lang));
            h.wrapping_mul(31).wrapping_add(java_string_hash(datatype))
        }
        other => java_node_hash(other),
    }
}

impl ValueGraph {
    pub(super) fn add(&mut self, s: &Term, p: &Term, o: &Term) {
        let subjects = self.subjects.get_or_insert_with(|| Table::new(10));
        let hash = value_node_hash(s);
        let i = match subjects.find(s, hash) {
            Ok(i) => i,
            Err(i) => {
                subjects.slots[i] = Some((s.clone(), hash, ValueBunch::Array(Vec::new())));
                subjects.size += 1;
                if subjects.size == subjects.threshold {
                    subjects.grow();
                }
                subjects.find(s, hash).expect("just put")
            }
        };
        let bunch = &mut subjects.slots[i].as_mut().expect("found").2;
        let t = (p.clone(), o.clone());
        let triple_hash = |(p, o): &(Term, Term)| (hash >> 1) ^ value_node_hash(p) ^ value_node_hash(o).wrapping_shl(1);
        if let ValueBunch::Array(v) = bunch {
            if v.contains(&t) {
                return;
            }
            if v.len() == 9 {
                // HashedTripleBunch(arrayBunch): the array's statements put in from its end.
                let mut table = Table::new(next_size(18));
                for e in v.iter().rev() {
                    let h = triple_hash(e);
                    let at = table.find(e, h).expect_err("distinct");
                    table.slots[at] = Some((e.clone(), h, ()));
                    table.size += 1;
                    if table.size > table.threshold {
                        table.grow();
                    }
                }
                *bunch = ValueBunch::Hashed(table);
            }
        }
        match bunch {
            ValueBunch::Array(v) => v.push(t),
            ValueBunch::Hashed(table) => {
                let h = triple_hash(&t);
                if let Err(at) = table.find(&t, h) {
                    table.slots[at] = Some((t, h, ()));
                    table.size += 1;
                    if table.size > table.threshold {
                        table.grow();
                    }
                }
            }
        }
    }

    /// The statements of subject `s`, predicate and object, as `find(s, ANY, ANY)` gives them.
    pub(super) fn of(&self, s: &Term) -> Vec<(&Term, &Term)> {
        let Some(subjects) = &self.subjects else { return Vec::new() };
        let Ok(i) = subjects.find(s, value_node_hash(s)) else { return Vec::new() };
        match &subjects.slots[i].as_ref().expect("found").2 {
            ValueBunch::Array(v) => v.iter().rev().map(|(p, o)| (p, o)).collect(),
            ValueBunch::Hashed(table) => table.entries().map(|((p, o), _, _)| (p, o)).collect(),
        }
    }

    /// The statements as `find(ANY, ANY, ANY)` gives them.
    pub(super) fn triples(&self) -> Vec<(&Term, &Term, &Term)> {
        let mut out = Vec::new();
        for (s, _, bunch) in self.subjects.iter().flat_map(Table::entries) {
            match bunch {
                ValueBunch::Array(v) => out.extend(v.iter().rev().map(|(p, o)| (s, p, o))),
                ValueBunch::Hashed(table) => out.extend(table.entries().map(|((p, o), _, _)| (s, p, o))),
            }
        }
        out
    }
}

/// Jena's `DatasetGraphMap`: the default graph, and the named graphs in a `java.util.HashMap`.
#[derive(Default)]
struct JenaDataset {
    default: JenaGraph,
    named: IndexMap<Term, JenaGraph>,
}

impl JenaDataset {
    fn add(&mut self, graph: Option<&Term>, s: Term, p: Term, o: Term) {
        match graph {
            None => self.default.add(s, p, o),
            Some(g) => {
                if !self.named.contains_key(g) {
                    self.named.insert(g.clone(), JenaGraph::default());
                }
                self.named.get_mut(g).expect("inserted above").add(s, p, o);
            }
        }
    }

    /// The quads as `stream()` gives them: the default graph, then the named graphs in hash order.
    fn stream(&self) -> impl Iterator<Item = (Option<&Term>, &Term, &Term, &Term)> {
        // The table grows to keep three quarters of it at most in use.
        let mut capacity = 16usize;
        while self.named.len() > capacity * 3 / 4 {
            capacity *= 2;
        }
        let mut order: Vec<usize> = (0..self.named.len()).collect();
        let keys: Vec<&Term> = self.named.keys().collect();
        order.sort_by_key(|&i| (bucket(java_node_hash(keys[i]), capacity), i));
        let named = order.into_iter().map(move |i| self.named.get_index(i).expect("in range"));
        self.default
            .triples()
            .map(|(s, p, o)| (None, s, p, o))
            .chain(named.flat_map(|(g, graph)| graph.triples().map(move |(s, p, o)| (Some(g), s, p, o))))
    }
}

/// `triples`, added in this order to Jena's default graph (`GraphMemFast`), as
/// it gives them back: what a `DESCRIBE` answers with, in Jena.
#[cfg(feature = "sparql")]
pub(crate) fn graph_mem_fast_order<N: Clone + Eq + std::hash::Hash>(triples: impl IntoIterator<Item = (N, N, N)>) -> Vec<(N, N, N)> {
    let mut graph = JenaGraph::default();
    for (s, p, o) in triples {
        graph.add(s, p, o);
    }
    graph.triples().map(|(s, p, o)| (s.clone(), p.clone(), o.clone())).collect()
}

/// The order a `java.util.HashSet<Node>` of `size` nodes gives back `nodes`,
/// IRIs and blank nodes among them, put in in this order: the indexes of
/// `nodes`. The resources a `DESCRIBE` describes, in Jena.
#[cfg(feature = "sparql")]
pub(crate) fn hash_set_order(nodes: &[Term], size: usize) -> Vec<usize> {
    let mut capacity = 16usize;
    while size > capacity * 3 / 4 {
        capacity *= 2;
    }
    let mut order: Vec<usize> = (0..nodes.len()).collect();
    order.sort_by_key(|&i| (bucket(java_node_hash(&nodes[i]), capacity), i));
    order
}

/// The order a `java.util.HashSet` (or a `HashMap`'s keys) gives back
/// `nodes`, put in in this order: the indexes of `nodes`.
pub(super) fn java_hash_order(nodes: &[Term]) -> Vec<usize> {
    let mut capacity = 16usize;
    while nodes.len() > capacity * 3 / 4 {
        capacity *= 2;
    }
    let mut order: Vec<usize> = (0..nodes.len()).collect();
    order.sort_by_key(|&i| (bucket(value_node_hash(&nodes[i]), capacity), i));
    order
}

/// Jena's `Node.hashCode` of a graph name, or of any IRI or blank node.
pub(super) fn java_node_hash(t: &Term) -> i32 {
    match t {
        Term::Iri(i) => 30i32.wrapping_add(java_string_hash(i)),
        // Node.hashBNode + Objects.hash(label)
        Term::Blank(b) => 25i32.wrapping_add(31i32.wrapping_add(java_string_hash(b))),
        other => java_string_hash(&other.to_string()),
    }
}

/// A use of a node from another node's property, as Titanium remembers it:
/// `value` is the one object both hold, which Titanium changes in place.
struct Reference {
    graph: String,
    subject: String,
    property: String,
    value: usize,
}

/// A value Titanium holds by reference: a node reference or a value object,
/// or what a list's head becomes - shared by every array it was put in.
enum Val {
    Object(Object),
    List(Vec<usize>),
}

/// A member of a node: its id, its types, or a property's values.
enum Field {
    Id(String),
    Types(Vec<String>),
    Values(Values),
}

/// The values of a property of a node, no two equal.
#[derive(Default)]
struct Values {
    ids: Vec<usize>,
    /// What tells each from the others ([`Json::same`]), once there are [`Values::MANY`].
    texts: HashSet<String>,
}

impl Values {
    /// As many as are compared one by one.
    const MANY: usize = 16;

    fn text(value: &Object) -> String {
        let mut text = String::new();
        // As `Json::Object(value)` has it, whose object is not `value` itself.
        for key in ["@id", "@language", "@type", "@value"] {
            match value.get(key) {
                Some(v) => v.same(&mut text),
                None => text.push('-'),
            }
        }
        text
    }

    /// Adds `value`, which is `id` among `values`, unless there is one equal to
    /// it: a property may have as many values as the graph has statements.
    fn add(&mut self, value: &Object, id: usize, values: &[Val]) {
        // No list is one yet (`into_json_ld`).
        let object = |i: usize| match &values[i] {
            Val::Object(o) => Some(o),
            Val::List(_) => None,
        };
        if self.ids.len() < Self::MANY {
            if self.ids.iter().any(|&i| object(i) == Some(value)) {
                return;
            }
        } else {
            if self.texts.is_empty() {
                self.texts.extend(self.ids.iter().filter_map(|&i| object(i)).map(Self::text));
            }
            if !self.texts.insert(Self::text(value)) {
                return;
            }
        }
        self.ids.push(id);
    }
}

type Node = IndexMap<String, Field>;

/// Titanium's `QuadsToJsonld`, the statements fed one by one.
#[derive(Default)]
struct FromRdf {
    graphs: IndexMap<String, IndexMap<String, Node>>,
    usages: IndexMap<String, IndexMap<String, Vec<Reference>>>,
    referenced_once: IndexMap<String, Option<Reference>>,
    values: Vec<Val>,
}

fn id_of(t: &Term) -> String {
    match t {
        Term::Blank(b) => format!("_:{b}"),
        Term::Iri(i) => i.to_string(),
        other => other.to_string(),
    }
}

impl FromRdf {
    fn node(&mut self, graph: &str, subject: &str) -> &mut Node {
        let graph = self.graphs.entry(graph.to_owned()).or_default();
        graph.entry(subject.to_owned()).or_insert_with(|| {
            let mut n = Node::new();
            n.insert("@id".into(), Field::Id(subject.to_owned()));
            n
        })
    }

    /// The node `usage` is of, unless a list has taken it: one that has been
    /// left without a member until its graph's lists are all made.
    fn user(&self, usage: &Reference) -> Option<&Node> {
        self.graphs.get(&usage.graph)?.get(&usage.subject).filter(|node| !node.is_empty())
    }

    fn contains(&self, graph: &str, subject: &str) -> bool {
        self.graphs.get(graph).is_some_and(|g| g.contains_key(subject))
    }

    /// A value as JSON, what it is now; `within` that many lists.
    fn materialize(&self, id: usize, within: usize) -> Result<Json> {
        // Each is an array in an object.
        if within > DEEPEST / 2 {
            return Err(too_deep());
        }
        Ok(match &self.values[id] {
            Val::Object(o) => Json::Object(o.clone()),
            Val::List(items) => {
                let mut o = Object::new();
                let items = items.iter().map(|&i| self.materialize(i, within + 1)).collect::<Result<_>>()?;
                o.insert("@list".into(), Json::Array(items));
                Json::Object(o)
            }
        })
    }

    fn quad(&mut self, graph: Option<&Term>, s: &Term, p: &Term, o: &Term) -> Result<()> {
        if self.graphs.is_empty() {
            self.graphs.insert("@default".into(), IndexMap::new());
        }
        let graph_name = graph.map_or_else(|| "@default".to_owned(), id_of);
        let subject = id_of(s);
        let predicate = id_of(p);
        crate::par::step();
        // What Jena hands over: an IRI or blank node, or a literal's lexical form, datatype, language, direction.
        let (object, mut datatype, mut language, direction) = match o {
            Term::Literal(l) => (
                l.lexical().to_owned(),
                Some(l.datatype().to_owned()),
                l.language().filter(|t| !t.is_empty()).map(str::to_owned),
                l.direction().map(|d| d.as_str().to_owned()),
            ),
            other => (id_of(other), None, None, None),
        };
        if direction.is_some() || datatype.as_deref().is_some_and(|d| d.starts_with(I18N_BASE)) {
            let mut dt = I18N_BASE.to_owned();
            if let Some(lang) = language.take() {
                dt.push_str(&lang);
            }
            if let Some(dir) = &direction {
                dt.push('_');
                dt.push_str(dir);
            }
            datatype = Some(dt);
        }
        let literal = datatype.is_some() || language.is_some();
        if graph_name != "@default" && !self.contains("@default", &graph_name) {
            self.node("@default", &graph_name);
        }
        if !self.contains(&graph_name, &subject) {
            self.node(&graph_name, &subject);
        }
        if !literal && !self.contains(&graph_name, &object) {
            self.node(&graph_name, &object);
        }
        if predicate == RDF_TYPE && !literal {
            let node = self.node(&graph_name, &subject);
            match node.get_mut("@type") {
                Some(Field::Types(types)) => types.push(object),
                _ => {
                    node.insert("@type".into(), Field::Types(vec![object]));
                }
            }
            return Ok(());
        }
        let value = to_object(&object, datatype.as_deref(), language.as_deref())?;
        let id = self.values.len();
        let held = {
            let node = self.graphs.get_mut(&graph_name).and_then(|g| g.get_mut(&subject)).expect("put in above");
            if !matches!(node.get(&predicate), Some(Field::Values(_))) {
                node.insert(predicate.clone(), Field::Values(Values::default()));
            }
            let Some(Field::Values(held)) = node.get_mut(&predicate) else { unreachable!("put in above") };
            held
        };
        held.add(&value, id, &self.values);
        self.values.push(Val::Object(value));
        let reference = Reference { graph: graph_name.clone(), subject, property: predicate, value: id };
        if object == RDF_NIL {
            self.usages.entry(graph_name).or_default().entry(object).or_default().push(reference);
        } else if self.referenced_once.contains_key(&object) {
            self.referenced_once.insert(object, None);
        } else if object.starts_with("_:") {
            self.referenced_once.insert(object, Some(reference));
        }
        Ok(())
    }

    fn into_json_ld(mut self) -> Result<Vec<Json>> {
        if self.graphs.is_empty() {
            self.graphs.insert("@default".into(), IndexMap::new());
        }
        let single = |node: &Node, key: &str| match node.get(key) {
            Some(Field::Values(v)) if v.ids.len() == 1 => Some(v.ids[0]),
            _ => None,
        };
        fn id(node: &Node) -> Option<&str> {
            match node.get("@id") {
                Some(Field::Id(i)) => Some(i),
                _ => None,
            }
        }
        let names: Vec<String> = self.graphs.keys().cloned().collect();
        for graph_name in &names {
            if !self.contains(graph_name, RDF_NIL) {
                continue;
            }
            let usages = self.usages.get_mut(graph_name).and_then(|u| u.get_mut(RDF_NIL)).map(std::mem::take).unwrap_or_default();
            for first_usage in &usages {
                crate::par::step();
                let mut usage = first_usage;
                // A list node taken into a list before: Titanium asks it for its id, and fails.
                let Some(mut node) = self.user(usage) else {
                    return Err(Error::invalid(format!(
                        "Exception while writing JSON-LD 1.1: Titanium's fromRdf cannot write the list that ends at {}: its node is part of another list (a NullPointerException in the reference)",
                        usage.subject
                    )));
                };
                let mut list: Vec<usize> = Vec::new();
                let mut list_nodes: Vec<String> = Vec::new();
                let mut node_id = id(node).unwrap_or_default();
                while usage.property == RDF_REST
                    && blank_well_formed(node_id)
                    && let Some(Some(user)) = self.referenced_once.get(node_id)
                    && let Some(first) = single(node, RDF_FIRST)
                    && single(node, RDF_REST).is_some()
                    && (node.len() == 3
                        || (node.len() == 4 && matches!(node.get("@type"), Some(Field::Types(t)) if t == &[RDF_LIST.to_owned()])))
                {
                    crate::par::step();
                    list.push(first);
                    list_nodes.push(node_id.to_owned());
                    usage = user;
                    let Some(next) = self.user(usage) else { break };
                    node = next;
                    let Some(next_id) = id(node) else { break };
                    node_id = next_id;
                    if is_absolute(node_id) {
                        break;
                    }
                }
                // Gone through from its end.
                list.reverse();
                // The use of the list's head becomes the list, wherever that object is.
                self.values[usage.value] = Val::List(list);
                if let Some(g) = self.graphs.get_mut(graph_name) {
                    for n in &list_nodes {
                        if let Some(node) = g.get_mut(n) {
                            *node = Node::new();
                        }
                    }
                }
            }
            if let Some(g) = self.graphs.get_mut(graph_name) {
                g.retain(|_, node| !node.is_empty());
            }
        }
        let mut result = Vec::new();
        for (subject, node) in self.graphs.get("@default").into_iter().flatten() {
            let mut out = self.node_json(node)?;
            if let Some(graph) = self.graphs.get(subject) {
                let entries: Vec<Json> = graph
                    .values()
                    .filter(|e| e.len() > 1 || !e.contains_key("@id"))
                    .map(|e| self.node_json(e).map(Json::Object))
                    .collect::<Result<_>>()?;
                out.insert("@graph".into(), Json::Array(entries));
            }
            if out.len() > 1 || !out.contains_key("@id") {
                result.push(Json::Object(out));
            }
        }
        Ok(result)
    }

    fn node_json(&self, node: &Node) -> Result<Object> {
        let mut o = Object::new();
        for (key, field) in node {
            let v = match field {
                Field::Id(i) => Json::string(i.clone()),
                Field::Types(t) => Json::Array(t.iter().map(|s| Json::string(s.clone())).collect()),
                Field::Values(v) => Json::Array(v.ids.iter().map(|&i| self.materialize(i, 0)).collect::<Result<_>>()?),
            };
            o.insert(key.clone(), v);
        }
        Ok(o)
    }
}

/// Titanium's `toObject`: a node reference, or a value object.
fn to_object(object: &str, datatype: Option<&str>, language: Option<&str>) -> Result<Object> {
    let mut result = Object::new();
    if datatype.is_none() && language.is_none() {
        result.insert("@id".into(), Json::string(object));
        return Ok(result);
    }
    let mut value = Json::string(object);
    let mut type_ = None;
    if datatype == Some(RDF_JSON) {
        value = json::parse(object)
            .map_err(|e| Error::invalid(format!("Exception while writing JSON-LD 1.1: an invalid rdf:JSON literal: {e}")))?;
        type_ = Some("@json".to_owned());
    } else if let Some(lang) = language {
        result.insert("@language".into(), Json::string(lang));
    } else if let Some(dt) = datatype.filter(|d| *d != XSD_STRING) {
        type_ = Some(dt.to_owned());
    }
    result.insert("@value".into(), value);
    if let Some(t) = type_ {
        result.insert("@type".into(), Json::string(t));
    }
    Ok(result)
}

/// Titanium's compaction of an expanded document against `context`
/// (`CompactionProcessor`): the context goes last, and not on an empty document.
fn compact_document(expanded: Vec<Json>, context: &Context) -> Result<Json> {
    let mut items = Vec::new();
    for e in &expanded {
        let c = compact(e, None, context)?;
        if !c.is_null() {
            items.push(c);
        }
    }
    let mut document = match items.len() {
        0 => return Ok(Json::Object(Object::new())),
        1 => match items.into_iter().next().expect("one") {
            Json::Object(o) => o,
            other => {
                let mut o = Object::new();
                o.insert(context.iri("@graph", true)?, Json::Array(vec![other]));
                o
            }
        },
        _ => {
            let mut o = Object::new();
            o.insert(context.iri("@graph", true)?, Json::Array(items));
            o
        }
    };
    if document.is_empty() {
        return Ok(Json::Object(document));
    }
    if !context.is_empty() {
        document.insert("@context".into(), Json::Object(context.json()));
    }
    Ok(Json::Object(document))
}

/// JSON-LD's "add value": several values of a key make an array.
fn add_value(result: &mut Object, key: &str, value: Json, as_array: bool) {
    if as_array {
        match result.get_mut(key) {
            Some(Json::Array(_)) => {}
            Some(existing) => {
                let original = std::mem::replace(existing, Json::Null);
                *existing = Json::Array(vec![original]);
            }
            None => {
                result.insert(key.to_owned(), Json::Array(Vec::new()));
            }
        }
    }
    if let Json::Array(items) = value {
        for item in items {
            add_value(result, key, item, as_array);
        }
        return;
    }
    match result.get_mut(key) {
        None => {
            result.insert(key.to_owned(), value);
        }
        Some(Json::Array(items)) => items.push(value),
        Some(existing) => {
            let original = std::mem::replace(existing, Json::Null);
            *existing = Json::Array(vec![original, value]);
        }
    }
}

/// Java's `StringUtils.isBlank`.
fn blank(s: &str) -> bool {
    s.chars().all(crate::rdf::jsonld::uri::java_whitespace)
}

fn compact(element: &Json, active_property: Option<&str>, context: &Context) -> Result<Json> {
    crate::par::step();
    Ok(match element {
        Json::Array(items) => {
            let mut result = Vec::new();
            for i in items {
                let c = compact(i, active_property, context)?;
                if !c.is_null() {
                    result.push(c);
                }
            }
            if result.is_empty() || result.len() > 1 || matches!(active_property, Some("@graph" | "@set")) {
                Json::Array(result)
            } else {
                result.into_iter().next().expect("one")
            }
        }
        Json::Object(o) => {
            // A value whose compacted form is a bare string.
            if o.contains_key("@value")
                && !o.contains_key("@type")
                && !o.contains_key("@language")
                && !o.contains_key("@direction")
                && !o.contains_key("@index")
                && let Some(v) = o.get("@value")
            {
                return Ok(v.clone());
            }
            if o.contains_key("@value")
                && !o.contains_key("@type")
                && !matches!(o.get("@value"), Some(Json::String(_)))
                && !o.contains_key("@index")
            {
                return Ok(o["@value"].clone());
            }
            let mut result = Object::new();
            for (key, value) in o {
                match key.as_str() {
                    "@id" => {
                        let v = match value {
                            Json::String(s) if !blank(s) => Json::string(context.iri(s, false)?),
                            _ => Json::Null,
                        };
                        result.insert("@id".into(), v);
                    }
                    "@type" => {
                        let compacted = match value {
                            Json::String(t) => Json::string(context.iri(t, true)?),
                            Json::Array(types) => Json::Array(
                                types
                                    .iter()
                                    .map(|t| {
                                        Ok(t.as_str().map(|t| context.iri(t, true)).transpose()?.map_or_else(|| t.clone(), Json::string))
                                    })
                                    .collect::<Result<_>>()?,
                            ),
                            other => other.clone(),
                        };
                        add_value(&mut result, "@type", compacted, false)
                    }
                    "@direction" | "@index" | "@language" | "@value" => {
                        result.insert(key.clone(), value.clone());
                    }
                    expanded => {
                        let compacted_property = context.iri(expanded, true)?;
                        let property = compacted_property.as_str();
                        let items = value.items();
                        if items.is_empty() {
                            // Titanium's two-argument add: as an array.
                            add_value(&mut result, property, Json::Array(Vec::new()), true);
                        }
                        let as_array = matches!(property, "@graph" | "@list");
                        for item in items {
                            if let Some(list) = item.get("@list").filter(|_| item.as_object().is_some_and(|i| i.contains_key("@list"))) {
                                let compacted = match compact(list, Some(property), context)? {
                                    Json::Array(a) => a,
                                    single => vec![single],
                                };
                                let mut wrapped = Object::new();
                                wrapped.insert("@list".into(), Json::Array(compacted));
                                add_value(&mut result, property, Json::Object(wrapped), as_array);
                            } else {
                                let compacted = compact(item, Some(property), context)?;
                                add_value(&mut result, property, compacted, as_array);
                            }
                        }
                    }
                }
            }
            Json::Object(result)
        }
        other => other.clone(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hashes_are_javas() {
        assert_eq!(java_string_hash(""), 0);
        assert_eq!(java_string_hash("a"), 97);
        assert_eq!(java_string_hash("hello"), 99162322);
        // Past i32: Java wraps.
        assert_eq!(
            java_string_hash("http://ex/graph1"),
            "http://ex/graph1".encode_utf16().fold(0i32, |h, u| h.wrapping_mul(31).wrapping_add(u as i32))
        );
    }

    #[test]
    fn a_full_bunch_turns_round() {
        let mut g = JenaGraph::default();
        let s = Term::iri("s");
        for i in 0..18 {
            g.add(s.clone(), Term::iri(format!("p{i:02}")), Term::iri("o"));
        }
        let order: Vec<String> = g.triples().map(|(_, p, _)| p.as_iri().unwrap().to_owned()).collect();
        let mut expected = vec!["p17".to_owned(), "p16".to_owned()];
        expected.extend((0..16).map(|i| format!("p{i:02}")));
        assert_eq!(order, expected);
    }
}
