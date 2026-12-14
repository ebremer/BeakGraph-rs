//! From expanded JSON-LD to quads: the node map, and what is stated from it.
//!
//! Titanium's `NodeMapBuilder` and `JsonLdToRdf`, step for step. The order
//! matters as much as the content: blank nodes are named `_:b0`, `_:b1`, ...
//! as the walk over the expanded document meets them; graphs, subjects and
//! properties are then stated in the order of their names; and the reference
//! numbers the blank nodes of a store in the order the quads arrive.

use std::collections::HashMap;

use indexmap::IndexMap;

use super::json::{self, Json, Object};
use super::uri::{is_absolute, is_blank};
use crate::order::utf16;
use crate::term::{RDF, XSD};
use crate::{Error, Result};

/// The words Titanium knows as keywords (`Keywords.contains`).
const KEYWORDS: [&str; 36] = [
    "@any",
    "@base",
    "@container",
    "@context",
    "@direction",
    "@graph",
    "@id",
    "@import",
    "@included",
    "@index",
    "@json",
    "@language",
    "@list",
    "@nest",
    "@none",
    "@prefix",
    "@preserve",
    "@propagate",
    "@protected",
    "@reverse",
    "@set",
    "@type",
    "@value",
    "@version",
    "@vocab",
    "@default",
    "@embed",
    "@always",
    "@once",
    "@never",
    "@explicit",
    "@null",
    "@omitDefault",
    "@requireAll",
    "@merged",
    "@annotation",
];

/// Whether `word` is one of the keywords of JSON-LD, as Titanium lists them.
pub fn is_keyword(word: &str) -> bool {
    KEYWORDS.contains(&word)
}

/// Whether `word` has the form of a keyword: `@` and letters (Titanium's
/// `Keywords.matchForm`, Java's `Character.isAlphabetic` each).
pub fn is_keyword_form(word: &str) -> bool {
    let mut chars = word.chars();
    chars.next() == Some('@') && word.len() >= 2 && chars.all(char::is_alphabetic)
}

/// An object that is neither a value, nor a list, nor a set - or that holds only a context and a graph.
pub fn is_node_object(value: &Json) -> bool {
    value.as_object().is_some_and(|o| {
        !(o.contains_key("@value") || o.contains_key("@list") || o.contains_key("@set"))
            || o.keys().all(|k| k == "@context" || k == "@graph")
    })
}

/// `{"@list": ...}`, with an `@index` or without.
pub fn is_list_object(value: &Json) -> bool {
    value.as_object().is_some_and(|o| o.contains_key("@list") && (o.len() == 1 || (o.len() == 2 && o.contains_key("@index"))))
}

/// An object with `@value`.
pub fn is_value_object(value: &Json) -> bool {
    value.has("@value")
}

/// An object with `@graph` and at most `@id`, `@index` and `@context` beside it.
pub fn is_graph_object(value: &Json) -> bool {
    value
        .as_object()
        .is_some_and(|o| o.contains_key("@graph") && o.keys().all(|k| matches!(k.as_str(), "@graph" | "@id" | "@index" | "@context")))
}

fn pn_chars_base(c: char) -> bool {
    matches!(c,
        'a'..='z' | 'A'..='Z' | '\u{C0}'..='\u{D6}' | '\u{D8}'..='\u{F6}' | '\u{F8}'..='\u{2FF}' | '\u{370}'..='\u{37D}' | '\u{37F}'..='\u{1FFF}'
        | '\u{200C}'..='\u{200D}' | '\u{2070}'..='\u{218F}' | '\u{2C00}'..='\u{2FEF}' | '\u{3001}'..='\u{D7FF}' | '\u{F900}'..='\u{FDCF}'
        | '\u{FDF0}'..='\u{FFFD}' | '\u{10000}'..='\u{EFFFF}')
}

/// A blank node identifier Titanium takes for well-formed: `_:`, a first
/// character a label may start with, no full stop at the end. It does not
/// look at the last character otherwise.
pub fn blank_well_formed(id: &str) -> bool {
    let chars: Vec<char> = id.chars().collect();
    if id.encode_utf16().count() < 3 || chars[0] != '_' || chars[1] != ':' {
        return false;
    }
    let first = chars[2];
    if !(pn_chars_base(first) || first == '_' || first == ':' || first.is_ascii_digit()) || chars[chars.len() - 1] == '.' {
        return false;
    }
    let pn_chars = |c: char| {
        pn_chars_base(c)
            || matches!(c, '_' | ':' | '-' | '.' | '\u{B7}' | '\u{300}'..='\u{36F}' | '\u{203F}'..='\u{2040}')
            || c.is_ascii_digit()
    };
    chars.len() == 3 || chars[3..chars.len() - 1].iter().all(|&c| pn_chars(c))
}

/// A language tag Titanium takes for well-formed (its `LanguageTagParser`, as a verifier).
pub fn language_well_formed(tag: &str) -> bool {
    let stripped = tag.trim_matches(|c: char| c <= ' ');
    if !stripped.starts_with(|c: char| c.is_ascii_alphabetic()) || !stripped.ends_with(|c: char| c.is_ascii_alphanumeric()) {
        return false;
    }
    let tags: Vec<&str> = stripped.split('-').collect();
    let mut at = 0usize;
    // The subtag at `at`, if it is of `min` to `max` characters of one kind.
    fn accept(tags: &[&str], at: &mut usize, min: usize, max: usize, test: fn(&u8) -> bool) -> bool {
        let ok = tags.get(*at).is_some_and(|t| (min..=max).contains(&t.len()) && t.bytes().all(|b| test(&b)));
        if ok {
            *at += 1;
        }
        ok
    }
    let alpha: fn(&u8) -> bool = u8::is_ascii_alphabetic;
    let digit: fn(&u8) -> bool = u8::is_ascii_digit;
    let alphanum: fn(&u8) -> bool = u8::is_ascii_alphanumeric;
    // "x" and at least one subtag of one to eight letters and digits.
    fn private_use(tags: &[&str], at: &mut usize) -> bool {
        if tags.get(*at).is_some_and(|t| t.eq_ignore_ascii_case("x")) {
            *at += 1;
            if !accept(tags, at, 1, 8, u8::is_ascii_alphanumeric) {
                *at -= 1;
                return false;
            }
            while accept(tags, at, 1, 8, u8::is_ascii_alphanumeric) {}
            return true;
        }
        false
    }
    if accept(&tags, &mut at, 2, 3, alpha) {
        if accept(&tags, &mut at, 3, 3, alpha) {
            accept(&tags, &mut at, 3, 3, alpha);
            accept(&tags, &mut at, 3, 3, alpha);
        }
    } else if accept(&tags, &mut at, 4, 8, alpha) {
    } else {
        return private_use(&tags, &mut at) && at == tags.len();
    }
    accept(&tags, &mut at, 4, 4, alpha);
    if !accept(&tags, &mut at, 2, 2, alpha) {
        accept(&tags, &mut at, 3, 3, digit);
    }
    loop {
        if accept(&tags, &mut at, 5, 8, alphanum) {
            continue;
        }
        let variant = tags
            .get(at)
            .is_some_and(|t| t.len() == 4 && t.as_bytes()[0].is_ascii_digit() && t.bytes().skip(1).all(|b| b.is_ascii_alphanumeric()));
        if !variant {
            break;
        }
        at += 1;
    }
    loop {
        let singleton = tags.get(at).is_some_and(|t| {
            t.len() == 1 && (t.as_bytes()[0].is_ascii_digit() || (t.as_bytes()[0].is_ascii_alphabetic() && !t.eq_ignore_ascii_case("x")))
        });
        if !singleton {
            break;
        }
        at += 1;
        if !accept(&tags, &mut at, 2, 8, alphanum) {
            at -= 1;
            break;
        }
        while accept(&tags, &mut at, 2, 8, alphanum) {}
    }
    private_use(&tags, &mut at);
    at == tags.len()
}

/// Graph name to subject to property to value: what a JSON-LD document says, node by node.
pub struct NodeMap {
    graphs: IndexMap<String, IndexMap<String, Object>>,
    /// Blank node identifiers given so far, by the label the document used.
    labels: HashMap<String, String>,
    counter: u64,
    /// For each property of many values, where each of them is, by hash: a
    /// value is added once without being compared with all those before it.
    index: HashMap<String, HashMap<String, HashMap<String, Positions>>>,
}

/// The values of a property up to `indexed`, by [`Json::equality_hash`].
#[derive(Default)]
struct Positions {
    indexed: usize,
    by_hash: HashMap<u64, Vec<usize>>,
}

/// A property of fewer values than this is searched value by value.
const INDEXED_FROM: usize = 32;

impl NodeMap {
    /// The node map of an expanded document: Titanium's `NodeMapBuilder` over a new `NodeMap`.
    pub fn of(expanded: &Json) -> Result<NodeMap> {
        let mut map = NodeMap::new();
        walk(&mut map, expanded, At { graph: "@default", subject: None, property: None, referenced: None }, None)?;
        Ok(map)
    }

    /// The graphs, by name, each its subjects' nodes in the order the map met them.
    pub fn graphs(&self) -> &IndexMap<String, IndexMap<String, Object>> {
        &self.graphs
    }

    /// The node `subject` of `graph`.
    pub fn node(&self, graph: &str, subject: &str) -> Option<&Object> {
        self.graphs.get(graph)?.get(subject)
    }

    /// Adds the graph `@merged`, every graph's nodes merged (Titanium's
    /// `NodeMap.merge`): a node's keyword entries but `@type` are the last
    /// graph's, its other entries every graph's values, one after another.
    pub fn merge(&mut self) {
        let mut merged: IndexMap<String, Object> = IndexMap::new();
        for nodes in self.graphs.values() {
            for (subject, node) in nodes {
                let target = merged.entry(subject.clone()).or_insert_with(|| {
                    let mut o = Object::new();
                    o.insert("@id".to_owned(), Json::string(subject.as_str()));
                    o
                });
                for (property, value) in node {
                    if property != "@type" && is_keyword_form(property) {
                        target.insert(property.clone(), value.clone());
                    } else {
                        let mut values = target.get(property).map(|v| v.items().to_vec()).unwrap_or_default();
                        values.extend(value.items().iter().cloned());
                        target.insert(property.clone(), Json::Array(values));
                    }
                }
            }
        }
        if !merged.is_empty() {
            self.graphs.insert("@merged".to_owned(), merged);
        }
    }

    fn new() -> Self {
        let mut graphs = IndexMap::new();
        graphs.insert("@default".to_owned(), IndexMap::new());
        NodeMap { graphs, labels: HashMap::new(), counter: 0, index: HashMap::new() }
    }

    /// A blank node identifier no node has yet.
    fn fresh(&mut self) -> String {
        self.counter += 1;
        format!("_:b{}", self.counter - 1)
    }

    /// The identifier that stands for the document's `label`, one for each label.
    fn identifier(&mut self, label: &str) -> String {
        if is_blank(label) {
            return self.fresh();
        }
        if let Some(id) = self.labels.get(label) {
            return id.clone();
        }
        let id = self.fresh();
        self.labels.insert(label.to_owned(), id.clone());
        id
    }

    fn get_mut(&mut self, graph: &str, subject: &str, property: &str) -> Option<&mut Json> {
        self.graphs.get_mut(graph)?.get_mut(subject)?.get_mut(property)
    }

    fn contains(&self, graph: &str, subject: &str, property: &str) -> bool {
        self.graphs.get(graph).and_then(|g| g.get(subject)).is_some_and(|s| s.contains_key(property))
    }

    fn set(&mut self, graph: &str, subject: &str, property: &str, value: Json) {
        if let Some(properties) = self.index.get_mut(graph).and_then(|g| g.get_mut(subject)) {
            properties.remove(property);
        }
        self.graphs.entry(graph.to_owned()).or_default().entry(subject.to_owned()).or_default().insert(property.to_owned(), value);
    }

    /// Adds `value` to the values of a property; with `unique`, only if it is not one of them.
    fn add(&mut self, graph: &str, subject: Option<&str>, property: Option<&str>, value: Json, unique: bool) {
        let (Some(subject), Some(property)) = (subject, property) else {
            return;
        };
        let values = self.graphs.get_mut(graph).and_then(|g| g.get_mut(subject)).and_then(|s| s.get_mut(property));
        let Some(Json::Array(values)) = values else {
            return self.set(graph, subject, property, Json::Array(vec![value]));
        };
        if unique && values.len() < INDEXED_FROM {
            if !values.contains(&value) {
                values.push(value);
            }
        } else if unique {
            // As Titanium does, a value equal to one before is left out - found by its hash.
            if !self.index.get(graph).and_then(|g| g.get(subject)).is_some_and(|s| s.contains_key(property)) {
                self.index
                    .entry(graph.to_owned())
                    .or_default()
                    .entry(subject.to_owned())
                    .or_default()
                    .insert(property.to_owned(), Positions::default());
            }
            let positions =
                self.index.get_mut(graph).and_then(|g| g.get_mut(subject)).and_then(|s| s.get_mut(property)).expect("just made");
            if positions.indexed > values.len() {
                *positions = Positions::default();
            }
            for (i, v) in values.iter().enumerate().skip(positions.indexed) {
                positions.by_hash.entry(v.equality_hash()).or_default().push(i);
            }
            let hash = value.equality_hash();
            if !positions.by_hash.get(&hash).is_some_and(|at| at.iter().any(|&i| values[i] == value)) {
                positions.by_hash.entry(hash).or_default().push(values.len());
                values.push(value);
            }
            positions.indexed = values.len();
        } else {
            values.push(value);
        }
    }
}

/// Where the element being walked hangs.
#[derive(Clone, Copy)]
struct At<'a> {
    graph: &'a str,
    subject: Option<&'a str>,
    property: Option<&'a str>,
    /// The node a reverse property points back to.
    referenced: Option<&'a Json>,
}

/// The node map generation algorithm: one element of expanded JSON-LD, and all below it.
fn walk(map: &mut NodeMap, element: &Json, at: At, mut list: Option<&mut Vec<Json>>) -> Result<()> {
    let object = match element {
        Json::Array(items) => {
            for item in items {
                if item.is_scalar() {
                    return Err(Error::invalid("JSON-LD: a scalar where expanded JSON-LD has an object"));
                }
                walk(map, item, at, list.as_deref_mut())?;
            }
            return Ok(());
        }
        Json::Object(object) => object,
        _ => return Err(Error::invalid("JSON-LD: a scalar where expanded JSON-LD has an object")),
    };
    let mut object: Object = object.clone();
    // Types that are blank nodes get the identifiers of this map.
    if let Some(types) = object.get("@type") {
        let types: Vec<Json> = types
            .items()
            .iter()
            .map(|t| match t.as_str() {
                Some(label) if label.starts_with("_:") => Json::string(map.identifier(label)),
                _ => t.clone(),
            })
            .collect();
        object.insert("@type".to_owned(), Json::Array(types));
    }
    if object.contains_key("@value") {
        match list {
            None => {
                // Titanium compares, and adds, the element as it came; the first value of a property is the one with its types redone.
                let first = at.subject.zip(at.property).is_some_and(|(s, p)| !map.contains(at.graph, s, p));
                map.add(at.graph, at.subject, at.property, if first { Json::Object(object) } else { element.clone() }, true);
            }
            Some(list) => list.push(element.clone()),
        }
    } else if let Some(items) = object.get("@list") {
        let mut inner = Vec::new();
        walk(map, items, at, Some(&mut inner))?;
        let mut result = Object::new();
        result.insert("@list".to_owned(), Json::Array(inner));
        match list {
            None => map.add(at.graph, at.subject, at.property, Json::Object(result), false),
            Some(list) => list.push(Json::Object(result)),
        }
    } else if is_node_object(element) {
        let id = match object.shift_remove("@id") {
            Some(Json::String(id)) if id.starts_with("_:") => map.identifier(&id),
            Some(Json::String(id)) => id,
            Some(_) => return Ok(()),
            None => map.fresh(),
        };
        if !map.graphs.get(at.graph).is_some_and(|g| g.contains_key(&id)) {
            map.set(at.graph, &id, "@id", Json::string(id.as_str()));
        }
        let mut reference = Object::new();
        reference.insert("@id".to_owned(), Json::string(id.as_str()));
        if let Some(referenced) = at.referenced {
            map.add(at.graph, Some(&id), at.property, referenced.clone(), true);
        } else if at.property.is_some() {
            match list {
                None => map.add(at.graph, at.subject, at.property, Json::Object(reference.clone()), true),
                Some(list) => list.push(Json::Object(reference.clone())),
            }
        }
        if let Some(types) = object.shift_remove("@type") {
            let mut merged: Vec<Json> = Vec::new();
            let existing = map.get_mut(at.graph, &id, "@type").map(|v| v.clone());
            for t in existing.iter().flat_map(|e| e.items().iter()).chain(types.items().iter()) {
                if !t.is_null() && !merged.contains(t) {
                    merged.push(t.clone());
                }
            }
            map.set(at.graph, &id, "@type", Json::Array(merged));
        }
        if let Some(index) = object.shift_remove("@index") {
            if map.contains(at.graph, &id, "@index") {
                return Err(Error::invalid("JSON-LD: conflicting indexes: a node has two @index"));
            }
            map.set(at.graph, &id, "@index", index);
        }
        if let Some(reverse) = object.shift_remove("@reverse") {
            let referenced = Json::Object(reference);
            for (property, values) in reverse.as_object().into_iter().flatten() {
                for value in values.items() {
                    walk(map, value, At { graph: at.graph, subject: None, property: Some(property), referenced: Some(&referenced) }, None)?;
                }
            }
        }
        if let Some(graph) = object.shift_remove("@graph") {
            walk(map, &graph, At { graph: &id, subject: None, property: None, referenced: None }, None)?;
        }
        if let Some(included) = object.shift_remove("@included") {
            walk(map, &included, At { graph: at.graph, subject: None, property: None, referenced: None }, None)?;
        }
        let mut properties: Vec<&String> = object.keys().collect();
        properties.sort_by(|a, b| utf16::cmp(a, b));
        for property in properties {
            let value = &object[property];
            if value.is_scalar() {
                continue;
            }
            let property = if property.starts_with("_:") { map.identifier(property) } else { property.clone() };
            if !map.contains(at.graph, &id, &property) {
                map.set(at.graph, &id, &property, Json::Array(Vec::new()));
            }
            walk(map, value, At { graph: at.graph, subject: Some(&id), property: Some(&property), referenced: None }, None)?;
        }
    }
    Ok(())
}

/// The object of a quad.
pub enum Value<'a> {
    /// An IRI, or a blank node: `_:` and its label.
    Node(&'a str),
    /// A literal: its lexical form and its datatype.
    Typed(&'a str, &'a str),
    /// A literal: its lexical form and its language.
    Language(&'a str, &'a str),
}

struct Emitter<'a, F> {
    map: &'a mut NodeMap,
    sink: F,
}

impl<F: FnMut(&str, &str, Value, Option<&str>) -> Result<()>> Emitter<'_, F> {
    /// States what one value of a property says.
    fn object(&mut self, item: &Json, subject: &str, predicate: &str, graph: Option<&str>) -> Result<()> {
        if is_node_object(item) {
            if let Some(id) = item.get("@id").and_then(Json::as_str) {
                if blank_well_formed(id) || is_absolute(id) {
                    (self.sink)(subject, predicate, Value::Node(id), graph)?;
                }
            }
            return Ok(());
        }
        if is_list_object(item) {
            self.list(item.get("@list").map_or(&[][..], Json::items), subject, predicate, graph)?;
        }
        let Some(value) = item.get("@value") else {
            return Ok(());
        };
        let mut datatype = item.get("@type").and_then(Json::as_str);
        if datatype.is_some_and(|d| d != "@json" && !is_absolute(d)) {
            return Ok(());
        }
        let language = match item.get("@language") {
            None => None,
            Some(Json::String(tag)) if language_well_formed(tag) => Some(tag.as_str()),
            Some(_) => return Ok(()),
        };
        let (xsd_boolean, xsd_double, xsd_integer) = (format!("{XSD}boolean"), format!("{XSD}double"), format!("{XSD}integer"));
        let (xsd_float, xsd_string, rdf_json, rdf_lang_string) =
            (format!("{XSD}float"), format!("{XSD}string"), format!("{RDF}JSON"), format!("{RDF}langString"));
        let mut lexical: Option<String> = None;
        if datatype == Some("@json") {
            let mut canonical = String::new();
            json::canonical(value, &mut canonical);
            lexical = Some(canonical);
            datatype = Some(&rdf_json);
        } else if let Json::Bool(b) = value {
            lexical = Some(if *b { "true" } else { "false" }.to_owned());
            datatype = datatype.or(Some(&xsd_boolean));
        } else if let Json::Number(number) = value {
            // A fraction, a datatype that asks for it, or 10^21 and more: a double. Anything else an integer.
            let fraction = !number.is_integral() && number.f64() % 1.0 != 0.0;
            if fraction || datatype == Some(&xsd_double) || datatype == Some(&xsd_float) || number.at_least_1e21() {
                lexical = Some(number.xsd_double());
                datatype = datatype.or(Some(&xsd_double));
            } else {
                lexical = Some(number.integer_text());
                datatype = datatype.or(Some(&xsd_integer));
            }
        } else if datatype.is_none() {
            datatype = Some(if item.has("@language") { &rdf_lang_string } else { &xsd_string });
        }
        let lexical = match (&lexical, value) {
            (Some(lexical), _) => lexical.as_str(),
            (None, Json::String(s)) => s.as_str(),
            (None, _) => return Ok(()),
        };
        // A base direction is not stated: the reference does not ask for one of the two ways JSON-LD has of saying it.
        match language {
            Some(language) => (self.sink)(subject, predicate, Value::Language(lexical, language), graph),
            None => (self.sink)(subject, predicate, Value::Typed(lexical, datatype.expect("a datatype by now")), graph),
        }
    }

    /// States a list: a blank node for each item, named before the first is stated.
    fn list(&mut self, items: &[Json], subject: &str, predicate: &str, graph: Option<&str>) -> Result<()> {
        let (first, rest, nil) = (format!("{RDF}first"), format!("{RDF}rest"), format!("{RDF}nil"));
        if items.is_empty() {
            return (self.sink)(subject, predicate, Value::Node(&nil), graph);
        }
        let cells: Vec<String> = items.iter().map(|_| self.map.fresh()).collect();
        (self.sink)(subject, predicate, Value::Node(&cells[0]), graph)?;
        for (i, item) in items.iter().enumerate() {
            self.object(item, &cells[i], &first, graph)?;
            (self.sink)(&cells[i], &rest, Value::Node(cells.get(i + 1).unwrap_or(&nil)), graph)?;
        }
        Ok(())
    }
}

/// The quads of `expanded`, an expanded JSON-LD document, each handed to
/// `sink` - subject, predicate, object, graph name - in the order Titanium
/// states them.
pub fn to_rdf(expanded: &Json, sink: impl FnMut(&str, &str, Value, Option<&str>) -> Result<()>) -> Result<()> {
    let mut map = NodeMap::of(expanded)?;
    // The map is read while lists take new blank nodes from it: its content is taken out first.
    let graphs = std::mem::take(&mut map.graphs);
    let mut emitter = Emitter { map: &mut map, sink };
    fn sorted<'a>(names: impl Iterator<Item = &'a String>) -> Vec<&'a String> {
        let mut names: Vec<&String> = names.collect();
        names.sort_by(|a, b| utf16::cmp(a, b));
        names
    }
    let rdf_type = format!("{RDF}type");
    for graph_name in sorted(graphs.keys()) {
        let graph = match graph_name.as_str() {
            "@default" => None,
            name if blank_well_formed(name) || is_absolute(name) => Some(name),
            _ => continue,
        };
        let subjects = &graphs[graph_name];
        for subject in sorted(subjects.keys()) {
            if !blank_well_formed(subject) && !is_absolute(subject) {
                continue;
            }
            let node = &subjects[subject];
            for property in sorted(node.keys()) {
                if property == "@type" {
                    for class in node[property].items().iter().filter_map(Json::as_str) {
                        if blank_well_formed(class) || is_absolute(class) {
                            (emitter.sink)(subject, &rdf_type, Value::Node(class), graph)?;
                        }
                    }
                } else if !is_keyword(property) && is_absolute(property) {
                    // A blank node is no absolute IRI: a property that is one states nothing.
                    for item in node[property].items() {
                        emitter.object(item, subject, property, graph)?;
                    }
                }
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn quads(expanded: &str) -> Vec<String> {
        let mut out = Vec::new();
        to_rdf(&json::parse(expanded).unwrap(), |s, p, o, g| {
            let object = match o {
                Value::Node(n) => n.to_owned(),
                Value::Typed(l, d) => format!("{l:?}^^{d}"),
                Value::Language(l, t) => format!("{l:?}@{t}"),
            };
            out.push(
                format!("{s} {p} {object}{}", g.map(|g| format!(" {g}")).unwrap_or_default()).replace(RDF, "rdf:").replace(XSD, "xsd:"),
            );
            Ok(())
        })
        .unwrap();
        out
    }

    #[test]
    fn a_value_equal_to_one_before_is_left_out_however_many_there_are() {
        // Past the values searched one by one: the same value object again, its members in
        // another order, and 1.0 and 1.00 (not equal, as `BigDecimal.equals` has them).
        let mut values: Vec<String> = (0..40).map(|i| format!(r#"{{"@value": "v{}"}}"#, i % 35)).collect();
        values.push(r#"{"@value": "x", "@language": "en"}"#.into());
        values.push(r#"{"@language": "en", "@value": "x"}"#.into());
        values.extend([r#"{"@value": 1.0}"#, r#"{"@value": 1.00}"#, r#"{"@value": 1.0}"#].map(String::from));
        let got = quads(&format!(r#"[{{"@id": "http://ex/s", "http://ex/p": [{}]}}]"#, values.join(", ")));
        let mut want: Vec<String> = (0..35).map(|i| format!(r#"http://ex/s http://ex/p "v{i}"^^xsd:string"#)).collect();
        want.push(r#"http://ex/s http://ex/p "x"@en"#.into());
        // Titanium writes both as the integer 1.
        want.extend([r#"http://ex/s http://ex/p "1"^^xsd:integer"#, r#"http://ex/s http://ex/p "1"^^xsd:integer"#].map(String::from));
        assert_eq!(got, want);
    }

    #[test]
    fn nodes_values_lists_and_graphs() {
        assert_eq!(
            quads(
                r#"[{"@id": "http://ex/s", "@type": ["http://ex/T", "_:t"],
                     "http://ex/p": [{"@value": "a"}, {"@value": "a"}, {"@value": "b", "@language": "en"}, {"@value": 1}, {"@value": 1.5}, {"@value": true},
                                     {"@value": 1e2}, {"@value": {"z": 1, "a": [1.0]}, "@type": "@json"}, {"@value": "x", "@type": "http://ex/dt"}],
                     "http://ex/a": [{"@id": "_:x"}, {"http://ex/q": [{"@list": [{"@value": 1}, {"@list": []}, {"@id": "http://ex/i"}]}]}],
                     "http://ex/b a d": [{"@value": "dropped"}],
                     "_:blank": [{"@value": "dropped"}],
                     "@reverse": {"http://ex/r": [{"@id": "http://ex/o"}]}},
                    {"@id": "http://ex/g", "@graph": [{"@id": "_:x", "http://ex/p": [{"@value": "in g"}]}]}]"#
            ),
            [
                // Blank nodes in the order of the walk: the type _:t; then, property by property in the order of their
                // names, the property _:blank itself, _:x, the nameless node; the cells of lists after all of them.
                "_:b3 http://ex/q _:b4",
                "_:b4 rdf:first \"1\"^^xsd:integer",
                "_:b4 rdf:rest _:b5",
                "_:b5 rdf:first rdf:nil",
                "_:b5 rdf:rest _:b6",
                "_:b6 rdf:first http://ex/i",
                "_:b6 rdf:rest rdf:nil",
                "http://ex/o http://ex/r http://ex/s",
                "http://ex/s rdf:type http://ex/T",
                "http://ex/s rdf:type _:b0",
                "http://ex/s http://ex/a _:b2",
                "http://ex/s http://ex/a _:b3",
                "http://ex/s http://ex/p \"a\"^^xsd:string",
                "http://ex/s http://ex/p \"b\"@en",
                "http://ex/s http://ex/p \"1\"^^xsd:integer",
                "http://ex/s http://ex/p \"1.5E0\"^^xsd:double",
                "http://ex/s http://ex/p \"true\"^^xsd:boolean",
                "http://ex/s http://ex/p \"100\"^^xsd:integer",
                "http://ex/s http://ex/p \"{\\\"a\\\":[1],\\\"z\\\":1}\"^^rdf:JSON",
                "http://ex/s http://ex/p \"x\"^^http://ex/dt",
                "_:b2 http://ex/p \"in g\"^^xsd:string http://ex/g",
            ]
        );
    }

    #[test]
    fn what_titanium_takes_for_well_formed() {
        for good in ["_:b0", "_:a.b", "_:_", "_:1", "_:a-", "_:b!"] {
            assert!(blank_well_formed(good), "{good}");
        }
        for bad in ["_:", "_:.", "_:a.", "_:-a", "b0", "_:a b"] {
            assert!(!blank_well_formed(bad), "{bad}");
        }
        for good in
            ["en", "en-US", "zh-Hant-TW", "de-1996", "en-a-bb", "x-private", "en-x-a", " en ", "abcdefgh", "en-abc-def-ghi", "en-123"]
        {
            assert!(language_well_formed(good), "{good}");
        }
        for bad in
            ["", "1en", "en-", "e", "en--us", "en_US", "abcdefghi", "en-a", "x", "en-x", "en-abc-def-ghi-jkl", "en-US-GB", "sgn-be-fr"]
        {
            assert!(!language_well_formed(bad), "{bad}");
        }
    }
}
