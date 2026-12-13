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

use std::collections::HashSet;
use std::io::Write;

use indexmap::IndexMap;

use super::{Exported, Resolver, is_metadata_graph};
use crate::dict::IdSpace;
use crate::rdf::jsonld::context::{Loader, Runtime};
use crate::rdf::jsonld::expand::expand_document;
use crate::rdf::jsonld::json::{self, Json, Object};
use crate::rdf::jsonld::nodemap::blank_well_formed;
use crate::rdf::jsonld::uri::{JavaUri, is_absolute};
use crate::store::BeakGraph;
use crate::term::{DEFAULT_GRAPH, DEFAULT_GRAPH_NODE, Literal, Term, UNION_GRAPH, XSD_STRING};
use crate::{Error, Result};

const I18N_BASE: &str = "https://www.w3.org/ns/i18n#";
const RDF_JSON: &str = "http://www.w3.org/1999/02/22-rdf-syntax-ns#JSON";
const RDF_TYPE: &str = "http://www.w3.org/1999/02/22-rdf-syntax-ns#type";
const RDF_FIRST: &str = "http://www.w3.org/1999/02/22-rdf-syntax-ns#first";
const RDF_REST: &str = "http://www.w3.org/1999/02/22-rdf-syntax-ns#rest";
const RDF_NIL: &str = "http://www.w3.org/1999/02/22-rdf-syntax-ns#nil";
const RDF_LIST: &str = "http://www.w3.org/1999/02/22-rdf-syntax-ns#List";

/// Writes the store as JSON-LD, its relative IRIs resolved against `base`
/// when there is one and written as stored when not.
pub fn write_jsonld(bg: &BeakGraph, mut out: impl Write, base: Option<&str>) -> Result<Exported> {
    let resolver = Resolver::new(base);
    let (dataset, exported) = copy(bg, &resolver)?;
    let mut from_rdf = FromRdf::default();
    for (graph, s, p, o) in dataset.stream() {
        from_rdf.quad(graph, s, p, o)?;
    }
    let array = from_rdf.into_json_ld()?;
    let mut document = Object::new();
    document.insert("@context".into(), Json::Object(Object::new()));
    document.insert("@graph".into(), Json::Array(array));
    let runtime = Runtime { loader: &NoContexts, context_cache: Default::default() };
    let expanded = expand_document(&runtime, &Json::Object(document), None::<JavaUri>)?;
    let compacted = compact_document(expanded.into_array());
    let mut text = String::new();
    pretty(&compacted, 0, &mut text);
    text.push('\n');
    out.write_all(text.as_bytes())?;
    out.flush()?;
    Ok(Exported { relative_iris: resolver.unresolved.get(), ..exported })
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
    for g in bg.graph_ids() {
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
        for ids in bg.quad_ids(g, None, None, None) {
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
#[derive(Default)]
struct JenaGraph {
    /// Each subject's statements, subjects in the order they came.
    subjects: IndexMap<Term, Bunch>,
}

/// The statements of one subject: an array of up to sixteen, then a hash set.
enum Bunch {
    Array(Vec<(Term, Term)>),
    Hashed(Vec<(Term, Term)>, HashSet<(Term, Term)>),
}

impl JenaGraph {
    fn add(&mut self, s: Term, p: Term, o: Term) {
        let t = (p, o);
        let Some(bunch) = self.subjects.get_mut(&s) else {
            self.subjects.insert(s, Bunch::Array(vec![t]));
            return;
        };
        // A full array becomes a hash set, which takes the array's statements last first.
        if let Bunch::Array(v) = bunch {
            if v.len() == 16 {
                let reversed: Vec<(Term, Term)> = v.iter().rev().cloned().collect();
                let set = reversed.iter().cloned().collect();
                *bunch = Bunch::Hashed(reversed, set);
            }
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
    fn triples(&self) -> impl Iterator<Item = (&Term, &Term, &Term)> {
        self.subjects.iter().rev().flat_map(|(s, bunch)| {
            let v = match bunch {
                Bunch::Array(v) | Bunch::Hashed(v, _) => v,
            };
            v.iter().rev().map(move |(p, o)| (s, p, o))
        })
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

/// Java's `String.hashCode`: over UTF-16 code units.
fn java_string_hash(s: &str) -> i32 {
    s.encode_utf16().fold(0i32, |h, u| h.wrapping_mul(31).wrapping_add(i32::from(u)))
}

/// Jena's `Node.hashCode` of a graph name.
fn java_node_hash(t: &Term) -> i32 {
    match t {
        Term::Iri(i) => 30i32.wrapping_add(java_string_hash(i)),
        // Node.hashBNode + Objects.hash(label)
        Term::Blank(b) => 25i32.wrapping_add(31i32.wrapping_add(java_string_hash(b))),
        other => java_string_hash(&other.to_string()),
    }
}

/// The bucket of `java.util.HashMap` a hash falls in.
fn bucket(h: i32, capacity: usize) -> usize {
    let spread = h ^ ((h as u32) >> 16) as i32;
    (spread as u32 as usize) & (capacity - 1)
}

/// A use of a node from another node's property, as Titanium remembers it:
/// `value` is the one object both hold, which Titanium changes in place.
#[derive(Clone)]
struct Reference {
    graph: String,
    subject: String,
    property: String,
    value: usize,
}

/// A value Titanium holds by reference: a node reference or a value object,
/// or what a list's head becomes - shared by every array it was put in.
#[derive(Clone)]
enum Val {
    Object(Object),
    List(Vec<usize>),
}

/// A member of a node: its id, its types, or a property's values.
#[derive(Clone)]
enum Field {
    Id(String),
    Types(Vec<String>),
    Values(Vec<usize>),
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

    fn contains(&self, graph: &str, subject: &str) -> bool {
        self.graphs.get(graph).is_some_and(|g| g.contains_key(subject))
    }

    /// A value as JSON, what it is now.
    fn materialize(&self, id: usize) -> Json {
        match &self.values[id] {
            Val::Object(o) => Json::Object(o.clone()),
            Val::List(items) => {
                let mut o = Object::new();
                o.insert("@list".into(), Json::Array(items.iter().map(|&i| self.materialize(i)).collect()));
                Json::Object(o)
            }
        }
    }

    fn quad(&mut self, graph: Option<&Term>, s: &Term, p: &Term, o: &Term) -> Result<()> {
        if self.graphs.is_empty() {
            self.graphs.insert("@default".into(), IndexMap::new());
        }
        let graph_name = graph.map_or_else(|| "@default".to_owned(), id_of);
        let subject = id_of(s);
        let predicate = id_of(p);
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
        self.values.push(Val::Object(value.clone()));
        let present = match self.graphs.get(&graph_name).and_then(|g| g.get(&subject)).and_then(|n| n.get(&predicate)) {
            Some(Field::Values(ids)) => ids.iter().any(|&i| self.materialize(i) == Json::Object(value.clone())),
            _ => false,
        };
        {
            let node = self.node(&graph_name, &subject);
            match node.get_mut(&predicate) {
                Some(Field::Values(ids)) => {
                    if !present {
                        ids.push(id);
                    }
                }
                _ => {
                    node.insert(predicate.clone(), Field::Values(vec![id]));
                }
            }
        }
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
        let single = |node: &Node, key: &str| matches!(node.get(key), Some(Field::Values(v)) if v.len() == 1);
        let names: Vec<String> = self.graphs.keys().cloned().collect();
        for graph_name in &names {
            if !self.contains(graph_name, RDF_NIL) {
                continue;
            }
            let usages = self.usages.get(graph_name).and_then(|u| u.get(RDF_NIL)).cloned().unwrap_or_default();
            for first_usage in usages {
                let mut usage = first_usage;
                // A list node taken into a list before: Titanium asks it for its id, and fails.
                let Some(mut node) = self.graphs.get(&usage.graph).and_then(|g| g.get(&usage.subject)).cloned() else {
                    return Err(Error::invalid(format!(
                        "Exception while writing JSON-LD 1.1: Titanium's fromRdf cannot write the list that ends at {}: its node is part of another list (a NullPointerException in the reference)",
                        usage.subject
                    )));
                };
                let mut list: Vec<usize> = Vec::new();
                let mut list_nodes: Vec<String> = Vec::new();
                let id = |n: &Node| match n.get("@id") {
                    Some(Field::Id(i)) => Some(i.clone()),
                    _ => None,
                };
                let mut node_id = id(&node).unwrap_or_default();
                while usage.property == RDF_REST
                    && blank_well_formed(&node_id)
                    && self.referenced_once.get(&node_id).is_some_and(Option::is_some)
                    && single(&node, RDF_FIRST)
                    && single(&node, RDF_REST)
                    && (node.len() == 3
                        || (node.len() == 4 && matches!(node.get("@type"), Some(Field::Types(t)) if t == &[RDF_LIST.to_owned()])))
                {
                    let Some(Field::Values(first)) = node.get(RDF_FIRST) else { unreachable!("tested") };
                    list.insert(0, first[0]);
                    list_nodes.push(node_id.clone());
                    usage = self.referenced_once[&node_id].clone().expect("tested");
                    let Some(next) = self.graphs.get(&usage.graph).and_then(|g| g.get(&usage.subject)).cloned() else { break };
                    node = next;
                    let Some(next_id) = id(&node) else { break };
                    node_id = next_id;
                    if is_absolute(&node_id) {
                        break;
                    }
                }
                // The use of the list's head becomes the list, wherever that object is.
                self.values[usage.value] = Val::List(list);
                if let Some(g) = self.graphs.get_mut(graph_name) {
                    for n in &list_nodes {
                        g.shift_remove(n);
                    }
                }
            }
        }
        let mut result = Vec::new();
        let default = self.graphs.get("@default").cloned().unwrap_or_default();
        for (subject, node) in &default {
            let mut out = self.node_json(node);
            if let Some(graph) = self.graphs.get(subject) {
                let entries: Vec<Json> =
                    graph.values().filter(|e| e.len() > 1 || !e.contains_key("@id")).map(|e| Json::Object(self.node_json(e))).collect();
                out.insert("@graph".into(), Json::Array(entries));
            }
            if out.len() > 1 || !out.contains_key("@id") {
                result.push(Json::Object(out));
            }
        }
        Ok(result)
    }

    fn node_json(&self, node: &Node) -> Object {
        let mut o = Object::new();
        for (key, field) in node {
            let v = match field {
                Field::Id(i) => Json::string(i.clone()),
                Field::Types(t) => Json::Array(t.iter().map(|s| Json::string(s.clone())).collect()),
                Field::Values(ids) => Json::Array(ids.iter().map(|&i| self.materialize(i)).collect()),
            };
            o.insert(key.clone(), v);
        }
        o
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

/// Titanium's compaction of an expanded document against an empty context.
fn compact_document(expanded: Vec<Json>) -> Json {
    let items: Vec<Json> = expanded.iter().map(|e| compact(e, None)).filter(|c| !c.is_null()).collect();
    match items.len() {
        0 => Json::Object(Object::new()),
        1 => items.into_iter().next().expect("one"),
        _ => {
            let mut o = Object::new();
            o.insert("@graph".into(), Json::Array(items));
            Json::Object(o)
        }
    }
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

fn compact(element: &Json, active_property: Option<&str>) -> Json {
    match element {
        Json::Array(items) => {
            let result: Vec<Json> = items.iter().map(|i| compact(i, active_property)).filter(|c| !c.is_null()).collect();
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
            {
                if let Some(v) = o.get("@value") {
                    return v.clone();
                }
            }
            if o.contains_key("@value")
                && !o.contains_key("@type")
                && !matches!(o.get("@value"), Some(Json::String(_)))
                && !o.contains_key("@index")
            {
                return o["@value"].clone();
            }
            let mut result = Object::new();
            for (key, value) in o {
                match key.as_str() {
                    "@id" => {
                        let v = match value {
                            Json::String(s) if !blank(s) => Json::string(s.clone()),
                            _ => Json::Null,
                        };
                        result.insert("@id".into(), v);
                    }
                    "@type" => add_value(&mut result, "@type", value.clone(), false),
                    "@direction" | "@index" | "@language" | "@value" => {
                        result.insert(key.clone(), value.clone());
                    }
                    property => {
                        let items = value.items();
                        if items.is_empty() {
                            // Titanium's two-argument add: as an array.
                            add_value(&mut result, property, Json::Array(Vec::new()), true);
                        }
                        let as_array = matches!(property, "@graph" | "@list");
                        for item in items {
                            if let Some(list) = item.get("@list").filter(|_| item.as_object().is_some_and(|i| i.contains_key("@list"))) {
                                let compacted = match compact(list, Some(property)) {
                                    Json::Array(a) => a,
                                    single => vec![single],
                                };
                                let mut wrapped = Object::new();
                                wrapped.insert("@list".into(), Json::Array(compacted));
                                add_value(&mut result, property, Json::Object(wrapped), as_array);
                            } else {
                                let compacted = compact(item, Some(property));
                                add_value(&mut result, property, compacted, as_array);
                            }
                        }
                    }
                }
            }
            Json::Object(result)
        }
        other => other.clone(),
    }
}

/// Parsson's pretty printer: four spaces an indent, a space after a colon.
fn pretty(value: &Json, indent: usize, out: &mut String) {
    let pad = |n: usize, out: &mut String| {
        for _ in 0..n {
            out.push_str("    ");
        }
    };
    match value {
        Json::Null => out.push_str("null"),
        Json::Bool(b) => out.push_str(if *b { "true" } else { "false" }),
        Json::Number(n) => out.push_str(&n.parsson_text()),
        Json::String(s) => escaped(s, out),
        Json::Array(items) => {
            out.push('[');
            for (i, item) in items.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                out.push('\n');
                pad(indent + 1, out);
                pretty(item, indent + 1, out);
            }
            out.push('\n');
            pad(indent, out);
            out.push(']');
        }
        Json::Object(members) => {
            out.push('{');
            for (i, (key, item)) in members.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                out.push('\n');
                pad(indent + 1, out);
                escaped(key, out);
                out.push_str(": ");
                pretty(item, indent + 1, out);
            }
            out.push('\n');
            pad(indent, out);
            out.push('}');
        }
    }
}

/// A string as Parsson writes one.
fn escaped(s: &str, out: &mut String) {
    out.push('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\u{8}' => out.push_str("\\b"),
            '\u{c}' => out.push_str("\\f"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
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
