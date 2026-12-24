//! JSON-LD framing, as the reference's endpoint frames an answer in the
//! `user-profile` profile.
//!
//! A `CONSTRUCT` or `DESCRIBE` asked for with `Accept: application/ld+json;
//! profile=user-profile` is answered by the reference as ordinary JSON-LD,
//! which its `JenaShaper` then frames with one constant frame, a
//! `geo:FeatureCollection` with `dct:title` and `dct:publisher` terms
//! ([`USER_PROFILE_FRAME`]), by Titanium 1.7.0's `JsonLd.frame`, and writes
//! pretty-printed by Parsson. This is that, step for step - `FramingProcessor`,
//! `Framing`, `FrameMatcher`, `Frame`, `ValuePatternMatcher`, and for the
//! result `Compaction`, `UriCompaction`, `ValueCompaction` and the inverse
//! context - with Titanium's options at their defaults: JSON-LD 1.1, `@embed
//! @once`, nothing explicit or required, arrays compacted, nothing ordered,
//! `@graph` omitted where 1.1 omits it. Where those classes are not the
//! specification's algorithms this is not either: `@once` holds within each
//! node matched at the top, not the whole document; a list's node reference
//! frames to an array inside the list.
//!
//! It goes as far as that frame needs. The frame is expanded as a document,
//! which frame expansion differs from only for what that frame does not hold
//! (wildcards `{}`, `@default`, the framing keywords), and a frame with
//! `@reverse` is refused; so is a context whose terms have scoped contexts,
//! `@nest`, `@reverse` or map containers (`@language`, `@index`, `@id`,
//! `@type`, `@graph`), whose compaction this does not carry out.

use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use std::sync::OnceLock;

use indexmap::IndexMap;

use super::context::{self, ActiveContext, Dir, Loader, Processing, Runtime, TermDefinition};
use super::expand::expand_document;
use super::json::{self, Json, Object};
use super::nodemap::{NodeMap, blank_well_formed, is_graph_object, is_keyword, is_keyword_form, is_list_object, is_value_object};
use super::uri::{self, JavaUri};
use crate::{Error, Result};

/// The reference's `user-profile` frame (`JenaShaper.DEFAULT_FRAME`), as written.
pub const USER_PROFILE_FRAME: &str = r#"{
  "@context": {
    "geo": "http://www.opengis.net/ont/geosparql#",
    "dct": "http://purl.org/dc/terms/",
    "title": "dct:title",
    "publisher": {
      "@id": "dct:publisher",
      "@type": "@id"
    }
  },
  "@type": "geo:FeatureCollection"
}
"#;

/// `document`, JSON-LD, framed with [`USER_PROFILE_FRAME`] and written as the
/// reference's endpoint writes it: pretty-printed, no line break at the end.
/// A node is framed within the node that names it, so a chain of them nests:
/// past 5,000 levels (`DEEPEST`) that is an error.
pub fn frame_user_profile(document: &[u8]) -> Result<Vec<u8>> {
    super::on_a_stack(|| {
        let input = json::parse(&json::decode(document))?;
        let frame = json::parse(USER_PROFILE_FRAME)?;
        Ok(json::pretty(&frame_document(&input, &frame)?)?.into_bytes())
    })
}

/// No context is ever loaded while framing: the reference's loader refuses every reference.
struct NoLoading;

impl Loader for NoLoading {
    fn load(&self, uri: &JavaUri) -> Result<Json> {
        Err(context::error(&format!("loading remote context failed: remote contexts are disabled: {}", uri.as_str())))
    }
}

fn invalid_frame(what: &str) -> Error {
    context::error(&format!("invalid frame: {what}"))
}

/// `input` framed with `frame`: Titanium's `FramingProcessor.frame`.
fn frame_document(input: &Json, frame: &Json) -> Result<Json> {
    let Some(frame_object) = frame.as_object() else {
        return Err(invalid_frame("not a JSON object"));
    };
    let rt = Runtime { loader: &NoLoading, context_cache: Default::default() };
    // 4. - 7.
    let expanded_input = expand_document(&rt, input, None)?;
    let expanded_frame = expand_document(&rt, frame, None)?;
    let context = frame_object.get("@context").cloned().unwrap_or_else(|| Json::Object(Object::new()));
    // 9. - 11.
    let active = context::process(&rt, &ActiveContext::new(None, None), &context, None, Processing::default())?;
    let compactor = Compactor::new(&active)?;
    let graph_key = compactor.iri("@graph", None, true, false)?;
    // 13.
    let frame_default = frame_object.keys().any(|k| *k == graph_key);
    // 14.
    let mut map = NodeMap::of(&expanded_input)?;
    let graph = if frame_default {
        "@default"
    } else {
        map.merge();
        "@merged"
    };
    let mut shared = Shared { map: &map, done: HashMap::new(), parents: Vec::new() };
    let flags =
        Flags { graph: graph.to_owned(), embedded: false, embed: Embed::Once, explicit: false, require_all: false, omit_default: false };
    // 15. - 16.
    let mut result = MapBuilder::default();
    let subjects: Vec<String> = map.graphs().get(graph).map(|g| g.keys().cloned().collect()).unwrap_or_default();
    framing(&mut shared, &flags, &subjects, &Frame::of(&expanded_frame)?, &mut result, None)?;
    let mut values = result.values_to_array();
    // 17. Blank node identifiers used once are removed (JSON-LD 1.1).
    let remove = blank_nodes_used_once(&values);
    if !remove.is_empty() {
        values = values.into_iter().map(|v| remove_blank_id(v, &remove)).collect();
    }
    // 18.
    let filtered: Vec<Json> = values.into_iter().map(remove_preserve).collect();
    // 19.
    let mut compacted = compactor.compact(None, &Json::Array(filtered))?;
    match compacted {
        Json::Array(ref a) if a.is_empty() => compacted = Json::Object(Object::new()),
        Json::Array(_) => {
            let mut o = Object::new();
            o.insert(graph_key.clone(), compacted);
            compacted = Json::Object(o);
        }
        _ => {}
    }
    // 20. `omitGraph` is JSON-LD 1.1's: true.
    compacted = replace_null(compacted);
    let Json::Object(mut document) = compacted else {
        return Err(context::error("a framed document is not an object"));
    };
    // 19.3.
    let empty = match &context {
        Json::Array(a) => a.is_empty(),
        Json::Object(o) => o.is_empty(),
        _ => false,
    };
    if !empty {
        document.shift_remove("@context");
        document.insert("@context".to_owned(), context);
    }
    Ok(Json::Object(document))
}

/// `@null` written where a default value was null, made null again; an array of one null, empty.
fn replace_null(value: Json) -> Json {
    match value {
        Json::String(s) if s == "@null" => Json::Null,
        Json::Array(items) => {
            let result: Vec<Json> = items.into_iter().map(replace_null).collect();
            if result.len() == 1 && result[0].is_null() { Json::Array(Vec::new()) } else { Json::Array(result) }
        }
        Json::Object(o) => Json::Object(o.into_iter().map(|(k, v)| (k, replace_null(v))).collect()),
        other => other,
    }
}

/// A default value's object stands for its value.
fn remove_preserve(value: Json) -> Json {
    match value {
        Json::Array(items) => Json::Array(items.into_iter().map(remove_preserve).collect()),
        Json::Object(o) => {
            let mut result = Object::new();
            for (key, v) in o {
                if key == "@preserve" {
                    return v.items().first().cloned().unwrap_or(Json::Null);
                }
                result.insert(key, remove_preserve(v));
            }
            Json::Object(result)
        }
        other => other,
    }
}

/// The blank node identifiers that occur once in the framed values, as any string.
fn blank_nodes_used_once(values: &[Json]) -> HashSet<String> {
    fn count(value: &Json, counts: &mut HashMap<String, usize>) {
        match value {
            Json::String(s) if blank_well_formed(s) => *counts.entry(s.clone()).or_default() += 1,
            Json::Array(items) => items.iter().for_each(|i| count(i, counts)),
            Json::Object(o) => o.values().for_each(|v| count(v, counts)),
            _ => {}
        }
    }
    let mut counts = HashMap::new();
    values.iter().for_each(|v| count(v, &mut counts));
    counts.into_iter().filter(|(_, n)| *n == 1).map(|(s, _)| s).collect()
}

fn remove_blank_id(value: Json, remove: &HashSet<String>) -> Json {
    match value {
        Json::Array(items) => Json::Array(items.into_iter().map(|i| remove_blank_id(i, remove)).collect()),
        Json::Object(o) => Json::Object(
            o.into_iter()
                .filter(|(k, v)| !(k == "@id" && v.as_str().is_some_and(|s| remove.contains(s))))
                .map(|(k, v)| (k, remove_blank_id(v, remove)))
                .collect(),
        ),
        other => other,
    }
}

// ---------------------------------------------------------------------------
// JsonMapBuilder

/// What a key of a [`MapBuilder`] holds. (Titanium's may hold a nested
/// builder too, for `@reverse`, `@nest` and map containers, none of which is
/// framed or compacted here.)
enum Entry {
    Value(Json),
    Array(Vec<Json>),
}

/// Titanium's `JsonMapBuilder`: entries in the order they were first put,
/// values that become arrays as more are added.
#[derive(Default)]
struct MapBuilder {
    map: IndexMap<String, Entry>,
}

impl Entry {
    fn build(self) -> Json {
        match self {
            Entry::Value(v) => v,
            Entry::Array(a) => Json::Array(a),
        }
    }

    /// What it holds as the items of an array, taken from it.
    fn items(&mut self) -> Vec<Json> {
        match std::mem::replace(self, Entry::Array(Vec::new())) {
            Entry::Array(a) | Entry::Value(Json::Array(a)) => a,
            Entry::Value(v) => vec![v],
        }
    }
}

/// What is built is moved, never copied: a value may hold all that is framed
/// within it, and is put in what it is framed within in turn.
impl MapBuilder {
    fn build(self) -> Json {
        Json::Object(self.map.into_iter().map(|(k, e)| (k, e.build())).collect())
    }

    fn put(&mut self, key: &str, value: Json) {
        self.map.insert(key.to_owned(), Entry::Value(value));
    }

    fn contains_key(&self, key: &str) -> bool {
        self.map.contains_key(key)
    }

    fn take(&mut self, key: &str) -> Option<Json> {
        self.map.shift_remove(key).map(Entry::build)
    }

    fn values_to_array(self) -> Vec<Json> {
        self.map.into_values().map(Entry::build).collect()
    }

    /// Adds `value` to `key`: as an array when `as_array`, each item of an array value in turn.
    fn add(&mut self, key: &str, value: Json, as_array: bool) {
        if as_array {
            self.make_array(key);
        }
        if let Json::Array(items) = value {
            for v in items {
                self.add(key, v, as_array);
            }
            return;
        }
        let Some(entry) = self.map.get_mut(key) else {
            self.map.insert(key.to_owned(), Entry::Value(value));
            return;
        };
        let mut items = entry.items();
        items.push(value);
        *entry = Entry::Array(items);
    }

    fn make_array(&mut self, key: &str) {
        let items = self.map.get_mut(key).map(Entry::items).unwrap_or_default();
        self.map.insert(key.to_owned(), Entry::Array(items));
    }
}

// ---------------------------------------------------------------------------
// Framing

/// The object embed flag.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Embed {
    Always,
    Once,
    Never,
}

impl Embed {
    fn keyword(self) -> &'static str {
        match self {
            Embed::Always => "@always",
            Embed::Once => "@once",
            Embed::Never => "@never",
        }
    }
}

/// What every level of the framing shares (Titanium's `FramingState`'s maps).
struct Shared<'m> {
    map: &'m NodeMap,
    /// By graph, the subjects framed already.
    done: HashMap<String, HashSet<String>>,
    /// The nodes being framed, outermost first: `graph@@@subject`.
    parents: Vec<String>,
}

/// What each level has of its own (the rest of `FramingState`).
#[derive(Clone)]
struct Flags {
    graph: String,
    embedded: bool,
    embed: Embed,
    explicit: bool,
    require_all: bool,
    omit_default: bool,
}

impl Shared<'_> {
    fn node(&self, graph: &str, subject: &str) -> Option<&Object> {
        self.map.node(graph, subject)
    }

    fn is_done(&self, graph: &str, subject: &str) -> bool {
        self.done.get(graph).is_some_and(|d| d.contains(subject))
    }

    fn is_parent(&self, graph: &str, subject: &str) -> bool {
        let key = format!("{graph}@@@{subject}");
        self.parents.contains(&key)
    }
}

/// A frame: Titanium's `Frame`.
struct Frame(Object);

impl Frame {
    fn empty() -> Frame {
        Frame(Object::new())
    }

    fn of(structure: &Json) -> Result<Frame> {
        let object = match structure {
            Json::Array(items) => match items.as_slice() {
                [Json::Object(o)] => o.clone(),
                _ => return Err(invalid_frame("not a JSON object nor an array holding one")),
            },
            Json::Object(o) => o.clone(),
            _ => return Err(invalid_frame("not a JSON object")),
        };
        if object.contains_key("@id") && !valid_id(&object["@id"]) {
            return Err(invalid_frame("an @id that is not valid"));
        }
        if object.contains_key("@type") && !valid_type(&object["@type"]) {
            return Err(invalid_frame("a @type that is not valid"));
        }
        if object.contains_key("@reverse") {
            return Err(Error::unsupported("JSON-LD framing: a frame with @reverse"));
        }
        Ok(Frame(object))
    }

    fn get(&self, key: &str) -> Option<&Json> {
        self.0.get(key)
    }

    fn contains(&self, key: &str) -> bool {
        self.0.contains_key(key)
    }

    fn embed(&self, default: Embed) -> Result<Embed> {
        let Some(mut embed) = self.get("@embed") else { return Ok(default) };
        if embed.is_null() {
            return Ok(default);
        }
        if is_value_object(embed) {
            embed = embed.get("@value").ok_or_else(|| context::error("invalid @embed value"))?;
        }
        match embed {
            Json::String(s) => match s.as_str() {
                "@always" => Ok(Embed::Always),
                "@once" => Ok(Embed::Once),
                "@never" => Ok(Embed::Never),
                _ => Err(context::error(&format!("invalid @embed value: {s}"))),
            },
            Json::Bool(false) => Ok(Embed::Never),
            Json::Bool(true) => Ok(Embed::Once),
            _ => Err(context::error("invalid @embed value")),
        }
    }

    fn boolean(object: &Object, key: &str, default: bool) -> Result<bool> {
        let Some(mut value) = object.get(key) else { return Ok(default) };
        if value.is_null() {
            return Ok(default);
        }
        if is_value_object(value) {
            value = value.get("@value").ok_or_else(|| invalid_frame(key))?;
        }
        if let Json::String(s) = value {
            if s.eq_ignore_ascii_case("true") {
                return Ok(true);
            }
            if s.eq_ignore_ascii_case("false") {
                return Ok(false);
            }
        }
        match value {
            Json::Bool(b) => Ok(*b),
            _ => Err(invalid_frame(key)),
        }
    }

    fn is_wildcard(&self) -> bool {
        is_wildcard_object(&self.0, None)
    }

    fn is_wildcard_at(&self, property: &str) -> bool {
        self.get(property).is_some_and(is_wildcard)
    }

    fn contains_only(&self, property: &str) -> bool {
        self.contains(property) && is_wildcard_object(&self.0, Some(property))
    }

    fn is_none_at(&self, property: &str) -> bool {
        self.get(property).is_some_and(is_none)
    }

    fn collection(&self, property: &str) -> Vec<Json> {
        self.get(property).map(|v| v.items().to_vec()).unwrap_or_default()
    }

    fn is_value_pattern(&self) -> bool {
        self.0.contains_key("@value")
    }

    fn is_node_reference(&self) -> bool {
        self.0.len() == 1 && self.0.contains_key("@id")
    }

    fn is_list_object(&self) -> bool {
        is_list_object(&Json::Object(self.0.clone()))
    }

    fn is_default_object(&self, property: &str) -> bool {
        match self.get(property) {
            Some(v) if v.has("@default") => true,
            Some(Json::Array(a)) => a.len() == 1 && a[0].has("@default"),
            _ => false,
        }
    }

    fn match_value(&self, value: &Json) -> bool {
        value.as_object().is_some_and(|v| match_value_pattern(&self.0, v))
    }

    fn match_node(&self, shared: &Shared, flags: &Flags, value: &Json, require_all: bool) -> Result<bool> {
        let Some(id) = value.get("@id").filter(|_| value.as_object().is_some()) else { return Ok(false) };
        let Some(id) = id.as_str() else { return Ok(false) };
        match shared.node(&flags.graph, id) {
            Some(node) => match_frame(shared, flags, self, node, require_all),
            None => Ok(false),
        }
    }
}

fn valid_id(id: &Json) -> bool {
    match id {
        Json::Array(a) if !a.is_empty() => {
            (a.len() == 1 && a[0].as_object().is_some_and(|o| o.is_empty())) || a.iter().all(|i| i.as_str().is_some_and(uri::is_absolute))
        }
        Json::String(s) => uri::is_absolute(s),
        _ => false,
    }
}

fn valid_type(t: &Json) -> bool {
    match t {
        Json::Array(a) if !a.is_empty() => {
            (a.len() == 1 && (a[0].as_object().is_some_and(|o| o.is_empty()) || a[0].has("@default")))
                || a.iter().all(|i| i.as_str().is_some_and(uri::is_absolute))
        }
        Json::Array(_) => true,
        Json::Object(o) => o.is_empty(),
        Json::String(s) => uri::is_absolute(s),
        _ => false,
    }
}

const FRAMING_KEYWORDS: [&str; 5] = ["@default", "@omitDefault", "@embed", "@explicit", "@requireAll"];

/// `ValuePatternMatcher.isWildcard`: an empty object, or an array of one, or
/// an object of framing keywords only.
fn is_wildcard(value: &Json) -> bool {
    match value {
        Json::Object(o) => is_wildcard_object(o, None),
        Json::Array(a) if a.len() == 1 => a[0].as_object().is_some_and(|o| is_wildcard_object(o, None)),
        _ => false,
    }
}

fn is_wildcard_object(frame: &Object, except: Option<&str>) -> bool {
    frame.keys().all(|k| FRAMING_KEYWORDS.contains(&k.as_str()) || Some(k.as_str()) == except)
}

fn is_none(value: &Json) -> bool {
    value.is_null() || matches!(value, Json::Array(a) if a.is_empty())
}

/// `ValuePatternMatcher.match`.
fn match_value_pattern(pattern: &Object, value: &Object) -> bool {
    let (value2, type2, lang2) = (pattern.get("@value"), pattern.get("@type"), pattern.get("@language"));
    if value2.is_none() && type2.is_none() && lang2.is_none() {
        return true;
    }
    let present = |v: Option<&Json>| v.is_some_and(|v| !v.is_null());
    let value1 = value.get("@value");
    let matches_value = (present(value1) && value2.is_some_and(is_wildcard))
        || (present(value2) && value2.is_some_and(|v2| v2.items().iter().any(|x| Some(x) == value1)));
    let type1 = value.get("@type");
    let matches_type = (present(type1) && type2.is_some_and(is_wildcard))
        || (!present(type1) && type2.is_none_or(is_none))
        || (present(type2) && type2.is_some_and(|t2| t2.items().iter().any(|x| Some(x) == type1)));
    let lang1 = value.get("@language").and_then(Json::as_str).map(str::to_lowercase);
    let matches_lang = (lang1.is_some() && lang2.is_some_and(is_wildcard))
        || (lang1.is_none() && lang2.is_none_or(is_none))
        || (lang1.is_some()
            && present(lang2)
            && lang2.is_some_and(|l2| l2.items().iter().any(|x| x.as_str().is_some_and(|x| Some(x.to_lowercase()) == lang1))));
    matches_value && matches_type && matches_lang
}

/// `FrameMatcher.match` of `subjects`: those the frame matches.
fn match_subjects(shared: &Shared, flags: &Flags, frame: &Frame, require_all: bool, subjects: &[String]) -> Result<Vec<String>> {
    if frame.is_wildcard() {
        return Ok(subjects.to_vec());
    }
    let mut result = Vec::new();
    for subject in subjects {
        let empty = Object::new();
        let node = shared.node(&flags.graph, subject).unwrap_or(&empty);
        if match_frame(shared, flags, frame, node, require_all)? {
            result.push(subject.clone());
        }
    }
    Ok(result)
}

/// `FrameMatcher.match` of one node.
fn match_frame(shared: &Shared, flags: &Flags, frame: &Frame, node: &Object, require_all: bool) -> Result<bool> {
    let mut count = 0;
    let mut non_keyword = false;
    // A match: counted when every property must match, else the answer.
    macro_rules! matched {
        () => {
            if require_all {
                count += 1;
                continue;
            }
            return Ok(true);
        };
    }
    for property in frame.0.keys() {
        let node_value = node.get(property);
        if property == "@id" {
            let ids: Vec<Json> = node_value.map(|v| v.items().to_vec()).unwrap_or_default();
            let frame_ids = frame.get(property).map(|v| v.items().to_vec()).unwrap_or_default();
            if frame_ids.iter().any(|f| ids.contains(f)) || frame.is_wildcard_at("@id") || frame.is_none_at("@id") {
                matched!();
            }
            return Ok(false);
        } else if property == "@type" {
            let types: &[Json] = node_value.map(Json::items).unwrap_or(&[]);
            let present = node_value.is_some_and(|v| !v.is_null());
            if (present && !types.is_empty() && frame.is_wildcard_at(property))
                || ((!present || types.is_empty()) && frame.is_none_at(property))
                || frame.is_default_object(property)
                || (present && frame.collection(property).iter().any(|t| types.contains(t)))
            {
                matched!();
            }
            return Ok(false);
        } else if is_keyword_form(property) {
            continue;
        }
        non_keyword = true;
        let property_value = frame.get(property);
        let property_frame = match property_value {
            Some(v @ Json::Array(a)) if !a.is_empty() => Some(Frame::of(v)?),
            _ => None,
        };
        let node_values: Vec<Json> = node_value.map(|v| v.items().to_vec()).unwrap_or_default();
        if node_values.is_empty() && property_frame.as_ref().is_some_and(|f| f.contains_only("@default")) {
            continue;
        }
        if node_values.is_empty() && frame.is_none_at(property) {
            matched!();
        } else if !node_values.is_empty() && frame.is_none_at(property) {
            return Ok(false);
        }
        if !node_values.is_empty() && property_frame.as_ref().is_some_and(Frame::is_wildcard) {
            matched!();
        }
        match &property_frame {
            None => {
                if node_values.is_empty() {
                    matched!();
                }
            }
            Some(pf) if pf.is_list_object() => {
                let list_value = pf.get("@list").cloned().unwrap_or(Json::Null);
                if let Some(first) = node_values.first().filter(|v| is_list_object(v)) {
                    let node_list = first.get("@list").cloned().unwrap_or(Json::Null);
                    let first_pattern = list_value.items().first().cloned().unwrap_or(Json::Null);
                    if is_value_object(&first_pattern) {
                        let lf = Frame::of(&list_value)?;
                        if node_list.items().iter().any(|v| lf.match_value(v)) {
                            matched!();
                        }
                    } else if super::nodemap::is_node_object(&first_pattern) || is_node_reference(&first_pattern) {
                        let lf = Frame::of(&list_value)?;
                        let mut any = false;
                        for v in node_list.items() {
                            if lf.match_node(shared, flags, v, require_all)? {
                                any = true;
                                break;
                            }
                        }
                        if any {
                            matched!();
                        }
                    }
                }
            }
            Some(pf) if pf.is_value_pattern() => {
                if node_values.iter().any(|v| pf.match_value(v)) {
                    matched!();
                }
            }
            Some(pf) if pf.is_node_reference() => {
                let mut any = false;
                for v in &node_values {
                    if pf.match_node(shared, flags, v, require_all)? {
                        any = true;
                        break;
                    }
                }
                if any {
                    matched!();
                }
            }
            Some(_) => {
                if !node_values.is_empty() {
                    matched!();
                }
            }
        }
        if require_all {
            return Ok(false);
        }
    }
    Ok(!non_keyword || count > 0)
}

fn is_node_reference(value: &Json) -> bool {
    value.as_object().is_some_and(|o| o.len() == 1 && o.contains_key("@id"))
}

/// The frame a property's value is framed with when the frame names none.
fn default_subframe(embed: Embed, explicit: bool, require_all: bool) -> Json {
    let mut o = Object::new();
    o.insert("@embed".to_owned(), Json::string(embed.keyword()));
    o.insert("@explicit".to_owned(), Json::Bool(explicit));
    o.insert("@requireAll".to_owned(), Json::Bool(require_all));
    Json::Object(o)
}

/// Adds a framed node to `parent`: under the next number at the top, else to `property`.
fn add_to_result(parent: &mut MapBuilder, property: Option<&str>, value: Json) {
    match property {
        None => {
            let key = format!("{:x}", parent.map.len());
            parent.put(&key, value);
        }
        Some(p) => parent.add(p, value, true),
    }
}

/// Titanium's `Framing.frame`.
fn framing(
    shared: &mut Shared,
    flags: &Flags,
    subjects: &[String],
    frame: &Frame,
    parent: &mut MapBuilder,
    active_property: Option<&str>,
) -> Result<()> {
    // 2.
    let embed = frame.embed(flags.embed)?;
    let explicit = Frame::boolean(&frame.0, "@explicit", flags.explicit)?;
    let require_all = Frame::boolean(&frame.0, "@requireAll", flags.require_all)?;
    // 3.
    let matched = match_subjects(shared, flags, frame, require_all, subjects)?;
    // 4.
    for id in &matched {
        let Some(node) = shared.node(&flags.graph, id).cloned() else { continue };
        let node_id = node.get("@id").and_then(Json::as_str).unwrap_or("").to_owned();
        // 4.1.
        let mut output = MapBuilder::default();
        output.put("@id", Json::string(id.as_str()));
        if active_property.is_none() {
            shared.done.clear();
        }
        // 4.2.
        if !flags.embedded && shared.is_done(&flags.graph, id) {
            continue;
        }
        // 4.3.
        if flags.embedded && (embed == Embed::Never || shared.is_parent(&flags.graph, &node_id)) {
            add_to_result(parent, active_property, output.build());
            continue;
        }
        // 4.4.
        if flags.embedded && embed == Embed::Once && shared.is_done(&flags.graph, id) {
            add_to_result(parent, active_property, output.build());
            continue;
        }
        crate::par::step();
        if shared.parents.len() >= super::DEEPEST {
            return Err(super::too_deep());
        }
        shared.done.entry(flags.graph.clone()).or_default().insert(id.clone());
        shared.parents.push(format!("{}@@@{node_id}", flags.graph));
        // 4.5.
        if shared.map.graphs().contains_key(id) {
            let (recurse, subframe) = if !frame.contains("@graph") {
                (flags.graph != "@merged", Frame::empty())
            } else {
                let sub = match frame.get("@graph") {
                    Some(g @ (Json::Object(_) | Json::Array(_))) => Frame::of(g)?,
                    _ => Frame::empty(),
                };
                (id != "@merged" && id != "@default", sub)
            };
            if recurse {
                let graph_flags = Flags { graph: id.clone(), embedded: false, ..flags.clone() };
                let graph_subjects: Vec<String> = shared.map.graphs().get(id).map(|g| g.keys().cloned().collect()).unwrap_or_default();
                framing(shared, &graph_flags, &graph_subjects, &subframe, &mut output, Some("@graph"))?;
            }
        }
        // 4.6.
        if let Some(included) = frame.get("@included") {
            let included_flags = Flags { embedded: false, ..flags.clone() };
            framing(shared, &included_flags, subjects, &Frame::of(included)?, &mut output, Some("@included"))?;
        }
        // 4.7.
        for (property, objects) in &node {
            // 4.7.1.
            if is_keyword(property) {
                output.put(property, objects.clone());
                continue;
            }
            // 4.7.2.
            if explicit && !frame.contains(property) {
                continue;
            }
            // 4.7.3.
            for item in objects.items() {
                let subframe = frame.get(property).cloned().unwrap_or_else(|| default_subframe(embed, explicit, require_all));
                if is_list_object(item) {
                    let list_frame_value = match frame.get(property) {
                        Some(Json::Array(a)) if a.first().is_some_and(|f| f.as_object().is_some()) => a[0].get("@list").cloned(),
                        _ => None,
                    };
                    let list_frame = Frame::of(&list_frame_value.unwrap_or_else(|| default_subframe(embed, explicit, require_all)))?;
                    let mut list = Vec::new();
                    for list_item in item.get("@list").map(Json::items).unwrap_or(&[]) {
                        if is_node_reference(list_item) {
                            let list_flags = Flags { embedded: true, ..flags.clone() };
                            let mut list_result = MapBuilder::default();
                            let subject = list_item.get("@id").and_then(Json::as_str).unwrap_or("").to_owned();
                            framing(shared, &list_flags, &[subject], &list_frame, &mut list_result, Some("@list"))?;
                            // As Titanium does: the framed node's array, one item of the list.
                            list.extend(list_result.take("@list"));
                        } else {
                            list.push(list_item.clone());
                        }
                    }
                    let mut o = Object::new();
                    o.insert("@list".to_owned(), Json::Array(list));
                    output.add(property, Json::Object(o), true);
                } else if is_node_reference(item) {
                    let cloned = Flags { embedded: true, ..flags.clone() };
                    let subject = item.get("@id").and_then(Json::as_str).unwrap_or("").to_owned();
                    framing(shared, &cloned, &[subject], &Frame::of(&subframe)?, &mut output, Some(property))?;
                } else if is_value_object(item) {
                    if Frame::of(&subframe)?.match_value(item) {
                        output.add(property, item.clone(), true);
                    }
                } else {
                    output.add(property, item.clone(), true);
                }
            }
        }
        // 4.7.4. Default values.
        for property in frame.0.keys() {
            if output.contains_key(property)
                || (property != "@type" && is_keyword_form(property))
                || (property == "@type" && !frame.is_default_object(property))
            {
                continue;
            }
            let property_frame = match frame.get(property) {
                Some(Json::Array(a)) if !a.is_empty() => a[0].as_object().cloned().unwrap_or_default(),
                _ => Object::new(),
            };
            if Frame::boolean(&property_frame, "@omitDefault", flags.omit_default)? {
                continue;
            }
            let default = match property_frame.get("@default") {
                None | Some(Json::Null) => Json::string("@null"),
                Some(v) => v.clone(),
            };
            let mut preserve = Object::new();
            preserve.insert("@preserve".to_owned(), Json::Array(vec![default]));
            output.add(property, Json::Object(preserve), true);
        }
        shared.parents.pop();
        // 4.8.
        add_to_result(parent, active_property, output.build());
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Compaction

/// Titanium's inverse context: IRI, container, `@type` or `@language`, value: term.
type Inverse = IndexMap<String, IndexMap<String, IndexMap<String, IndexMap<String, String>>>>;

/// Compaction against one active context: `Compaction`, `UriCompaction`,
/// `ValueCompaction`, with arrays compacted and nothing ordered.
struct Compactor<'c> {
    ctx: &'c ActiveContext,
    inverse: OnceLock<Inverse>,
}

/// Java's `String.compareTo`: by UTF-16 code units.
fn java_cmp(a: &str, b: &str) -> std::cmp::Ordering {
    a.encode_utf16().cmp(b.encode_utf16())
}

/// Titanium's `JsonUtils.toJsonValue`: a string that is not blank, else null.
fn to_json_value(s: String) -> Json {
    if uri::is_blank(&s) { Json::Null } else { Json::String(s) }
}

/// Titanium's `JsonUtils.contains(text, value)`.
fn json_contains(text: &str, value: &Json) -> bool {
    match value {
        Json::String(s) => s == text,
        Json::Array(a) => a.iter().any(|v| v.as_str() == Some(text)),
        Json::Object(o) => o.contains_key(text),
        _ => false,
    }
}

fn dir_name(d: Dir) -> &'static str {
    match d {
        Dir::Ltr => "ltr",
        Dir::Rtl => "rtl",
        Dir::Null => "null",
    }
}

impl<'c> Compactor<'c> {
    /// A compactor for `ctx`; one whose context holds what this does not compact is refused.
    fn new(ctx: &'c ActiveContext) -> Result<Self> {
        let unsupported = |what: &str| Err(Error::unsupported(format!("JSON-LD framing: a context with {what}")));
        if ctx.previous.is_some() {
            return unsupported("@propagate");
        }
        for (term, def) in &ctx.terms {
            if def.local_context.is_some() {
                return unsupported(&format!("a scoped context ({term})"));
            }
            if def.nest.is_some() {
                return unsupported(&format!("@nest ({term})"));
            }
            if def.reverse {
                return unsupported(&format!("a reverse property ({term})"));
            }
            if def.container.iter().any(|c| matches!(c.as_str(), "@language" | "@index" | "@id" | "@type" | "@graph")) {
                return unsupported(&format!("a map container ({term})"));
            }
        }
        Ok(Compactor { ctx, inverse: OnceLock::new() })
    }

    fn term(&self, term: Option<&str>) -> Option<&Rc<TermDefinition>> {
        self.ctx.term(term?)
    }

    fn inverse(&self) -> &Inverse {
        self.inverse.get_or_init(|| {
            let mut result = Inverse::new();
            let default_language = self.ctx.language.as_deref().map_or_else(|| "@none".to_owned(), str::to_lowercase);
            let mut terms: Vec<&String> = self.ctx.terms.iter().filter(|(_, d)| d.uri.is_some()).map(|(t, _)| t).collect();
            terms.sort_by(|a, b| java_cmp(a, b));
            for term in terms {
                let def = &self.ctx.terms[term];
                let variable = def.uri.clone().expect("filtered");
                let mut containers = def.container.clone();
                let container = if containers.is_empty() {
                    "@none".to_owned()
                } else {
                    containers.sort_by(|a, b| java_cmp(a, b));
                    containers.concat()
                };
                let mut set = |kind: &str, key: &str| {
                    result
                        .entry(variable.clone())
                        .or_default()
                        .entry(container.clone())
                        .or_default()
                        .entry(kind.to_owned())
                        .or_default()
                        .entry(key.to_owned())
                        .or_insert_with(|| term.clone());
                };
                set("@any", "@none");
                if def.reverse {
                    set("@type", "@reverse");
                    continue;
                }
                match def.type_mapping.as_deref() {
                    Some("@none") => {
                        set("@language", "@any");
                        set("@type", "@any");
                        continue;
                    }
                    Some(t) => {
                        set("@type", t);
                        continue;
                    }
                    None => {}
                }
                if let Some(language) = &def.language {
                    let lang_dir = match (language, def.direction) {
                        (Json::String(l), Some(d)) if d != Dir::Null => format!("{l}_{}", dir_name(d)).to_lowercase(),
                        (Json::String(l), _) => l.to_lowercase(),
                        (_, Some(d)) if d != Dir::Null => format!("_{}", dir_name(d)),
                        _ => "@null".to_owned(),
                    };
                    set("@language", &lang_dir);
                } else if let Some(d) = def.direction {
                    let direction = if d == Dir::Null { "@none".to_owned() } else { format!("_{}", dir_name(d)) };
                    set("@language", &direction);
                } else {
                    let lang_dir = match self.ctx.direction {
                        Some(d) => format!("{}_{}", self.ctx.language.as_deref().unwrap_or(""), dir_name(d)).to_lowercase(),
                        None => default_language.clone(),
                    };
                    set("@language", &lang_dir);
                    set("@language", "@none");
                    set("@type", "@none");
                }
            }
            result
        })
    }

    /// `TermSelector.match`.
    fn select(&self, variable: &str, containers: &[String], type_language: &str, preferred: &[String]) -> Option<String> {
        let entry = self.inverse().get(variable)?;
        for container in containers {
            let Some(by_kind) = entry.get(container).and_then(|c| c.get(type_language)) else { continue };
            for item in preferred {
                if let Some(term) = by_kind.get(item) {
                    return Some(term.clone());
                }
            }
        }
        None
    }

    /// `UriCompaction.compact`: `variable` compacted, for `value` when given.
    fn iri(&self, variable: &str, value: Option<&Json>, vocab: bool, reverse: bool) -> Result<String> {
        let ctx = self.ctx;
        // 4.
        if vocab && self.inverse().contains_key(variable) {
            let mut default_language = "@none".to_owned();
            if let Some(l) = &ctx.language {
                default_language = l.to_lowercase();
                if let Some(d) = ctx.direction {
                    default_language.push('_');
                    default_language.push_str(dir_name(d));
                }
            } else if let Some(d) = ctx.direction {
                default_language = format!("_{}", dir_name(d));
            }
            let mut value = value;
            let preserved;
            if let Some(p) = value.and_then(|v| v.get("@preserve")).filter(|_| value.is_some_and(|v| v.as_object().is_some()))
                && !p.is_null()
            {
                preserved = p.items().first().cloned();
                value = preserved.as_ref();
            }
            let has = |key: &str| value.is_some_and(|v| v.as_object().is_some_and(|o| o.contains_key(key)));
            let mut containers: Vec<String> = Vec::new();
            let push = |c: &mut Vec<String>, s: &str| c.push(s.to_owned());
            let mut type_language = "@language".to_owned();
            let mut type_language_value: Option<String> = Some("@null".to_owned());
            let is_graph = value.is_some_and(is_graph_object);
            if has("@index") && !is_graph {
                push(&mut containers, "@index");
                push(&mut containers, "@index@set");
            }
            if reverse {
                type_language = "@type".to_owned();
                type_language_value = Some("@reverse".to_owned());
                push(&mut containers, "@set");
            } else if let Some(list) = value.filter(|v| is_list_object(v)) {
                if !list.has("@index") {
                    push(&mut containers, "@list");
                }
                let items = list.get("@list").map(Json::items).unwrap_or(&[]);
                let mut common_type: Option<String> = None;
                let mut common_language: Option<String> = if items.is_empty() { Some(default_language.clone()) } else { None };
                for item in items {
                    let mut item_language = "@none".to_owned();
                    let mut item_type = "@none".to_owned();
                    if item.has("@value") {
                        if let Some(d) = item.get("@direction") {
                            item_language = item.get("@language").and_then(Json::as_str).map(str::to_lowercase).unwrap_or_default();
                            item_language.push('_');
                            item_language.push_str(&d.as_str().unwrap_or("").to_lowercase());
                        } else if let Some(l) = item.get("@language") {
                            item_language = l.as_str().unwrap_or("").to_lowercase();
                        } else if let Some(t) = item.get("@type") {
                            item_type = t.as_str().unwrap_or("").to_owned();
                        } else {
                            item_language = "@null".to_owned();
                        }
                    } else {
                        item_type = "@id".to_owned();
                    }
                    match &common_language {
                        None => common_language = Some(item_language.clone()),
                        Some(c) if *c != item_language && item.has("@value") => common_language = Some("@none".to_owned()),
                        _ => {}
                    }
                    match &common_type {
                        None => common_type = Some(item_type.clone()),
                        Some(c) if *c != item_type => common_type = Some("@none".to_owned()),
                        _ => {}
                    }
                    if common_language.as_deref() == Some("@none") && common_type.as_deref() == Some("@none") {
                        break;
                    }
                }
                let common_language = common_language.unwrap_or_else(|| "@none".to_owned());
                let common_type = common_type.unwrap_or_else(|| "@none".to_owned());
                if common_type != "@none" {
                    type_language = "@type".to_owned();
                    type_language_value = Some(common_type);
                } else {
                    type_language_value = Some(common_language);
                }
            } else if is_graph {
                let v = value.expect("a graph object");
                if v.has("@index") {
                    push(&mut containers, "@graph@index");
                    push(&mut containers, "@graph@index@set");
                }
                if v.has("@id") {
                    push(&mut containers, "@graph@id");
                    push(&mut containers, "@graph@id@set");
                }
                push(&mut containers, "@graph");
                push(&mut containers, "@graph@set");
                push(&mut containers, "@set");
                if !v.has("@index") {
                    push(&mut containers, "@graph@index");
                    push(&mut containers, "@graph@index@set");
                }
                if !v.has("@id") {
                    push(&mut containers, "@graph@id");
                    push(&mut containers, "@graph@id@set");
                }
                push(&mut containers, "@index");
                push(&mut containers, "@index@set");
                type_language = "@type".to_owned();
                type_language_value = Some("@id".to_owned());
            } else {
                if let Some(v) = value.filter(|v| is_value_object(v)) {
                    if v.has("@direction") && !v.has("@index") {
                        let mut tlv = String::new();
                        if let Some(Json::String(l)) = v.get("@language") {
                            tlv = l.to_lowercase();
                        }
                        if let Some(Json::String(d)) = v.get("@direction") {
                            tlv.push('_');
                            tlv.push_str(&d.to_lowercase());
                        }
                        type_language_value = Some(tlv);
                        push(&mut containers, "@language");
                        push(&mut containers, "@language@set");
                    } else if v.has("@language") && !v.has("@index") {
                        if let Some(Json::String(l)) = v.get("@language") {
                            type_language_value = Some(l.to_lowercase());
                        }
                        push(&mut containers, "@language");
                        push(&mut containers, "@language@set");
                    } else if let Some(t) = v.get("@type") {
                        type_language = "@type".to_owned();
                        type_language_value = t.as_str().map(str::to_owned);
                    }
                } else {
                    type_language = "@type".to_owned();
                    type_language_value = Some("@id".to_owned());
                    push(&mut containers, "@id");
                    push(&mut containers, "@id@set");
                    push(&mut containers, "@type");
                    push(&mut containers, "@set@type");
                }
                push(&mut containers, "@set");
            }
            push(&mut containers, "@none");
            if value.is_none_or(|v| v.as_object().is_none()) || !has("@index") {
                push(&mut containers, "@index");
                push(&mut containers, "@index@set");
            }
            if has("@value") && value.and_then(Json::as_object).is_some_and(|o| o.len() == 1) {
                push(&mut containers, "@language");
                push(&mut containers, "@language@set");
            }
            let type_language_value = type_language_value.unwrap_or_else(|| "@null".to_owned());
            let mut preferred: Vec<String> = Vec::new();
            if type_language_value == "@reverse" {
                preferred.push("@reverse".to_owned());
            }
            if (type_language_value == "@reverse" || type_language_value == "@id") && has("@id") {
                let id = value.and_then(|v| v.get("@id")).expect("has @id");
                let Json::String(id) = id else {
                    return Err(context::error("invalid @id value: an @id that is not a string"));
                };
                let compacted = self.iri(id, None, true, false)?;
                if ctx.term(&compacted).is_some_and(|d| d.uri.as_deref() == Some(id.as_str())) {
                    preferred.push("@vocab".to_owned());
                    preferred.push("@id".to_owned());
                } else {
                    preferred.push("@id".to_owned());
                    preferred.push("@vocab".to_owned());
                }
                preferred.push("@none".to_owned());
            } else {
                preferred.push(type_language_value);
                preferred.push("@none".to_owned());
                if value
                    .filter(|v| is_list_object(v))
                    .is_some_and(|v| v.get("@list").is_some_and(|l| matches!(l, Json::Array(a) if a.is_empty())))
                {
                    type_language = "@any".to_owned();
                }
            }
            preferred.push("@any".to_owned());
            for p in preferred.clone() {
                if let Some(at) = p.find('_') {
                    preferred.push(p[at..].to_owned());
                }
            }
            if let Some(term) = self.select(variable, &containers, &type_language, &preferred) {
                return Ok(term);
            }
        }
        // 5.
        if let Some(v) = ctx.vocab.as_deref().filter(|_| vocab)
            && variable.starts_with(v)
            && variable.len() > v.len()
        {
            let suffix = &variable[v.len()..];
            if !ctx.terms.contains_key(suffix) {
                return Ok(suffix.to_owned());
            }
        }
        // 6. - 8.
        let value_is_null = value.is_none_or(Json::is_null);
        let mut compact_uri: Option<String> = None;
        let mut terms: Vec<(&String, &Rc<TermDefinition>)> = ctx.terms.iter().collect();
        terms.sort_by(|a, b| java_cmp(a.0, b.0));
        for (term, def) in terms {
            let Some(mapping) = def.uri.as_deref() else { continue };
            if variable == mapping || !variable.starts_with(mapping) || !def.prefix {
                continue;
            }
            let candidate = format!("{term}:{}", &variable[mapping.len()..]);
            let better = compact_uri.as_ref().is_none_or(|c| java_cmp(&candidate, c).is_lt()) && !ctx.terms.contains_key(&candidate);
            let exact = ctx.term(&candidate).is_some_and(|d| d.uri.as_deref() == Some(variable)) && value_is_null;
            if better || exact {
                compact_uri = Some(candidate);
            }
        }
        if let Some(c) = compact_uri {
            return Ok(c);
        }
        // 9.
        if let Some(u) = uri::create(variable)
            && u.is_absolute()
            && u.authority().is_none()
            && u.scheme().and_then(|s| ctx.term(s)).is_some_and(|d| d.prefix)
        {
            return Err(context::error("IRI confused with prefix"));
        }
        // 10. No base: nothing is made relative.
        Ok(variable.to_owned())
    }

    /// `ValueCompaction.compact`; `None` is Java's null.
    fn value(&self, value: &Object, active_property: Option<&str>) -> Result<Option<Json>> {
        let def = self.term(active_property);
        let mut language: Option<Json> = def.and_then(|d| d.language.clone());
        let mut direction: Option<Dir> = def.and_then(|d| d.direction);
        if language.is_none() {
            language = self.ctx.language.as_ref().map(|l| Json::string(l.as_str()));
        }
        if direction.is_none() {
            direction = self.ctx.direction;
        }
        let type_mapping = def.and_then(|d| d.type_mapping.as_deref());
        let index_container = def.is_some_and(|d| d.has_container("@index"));
        let mut result: Option<Json> = Some(Json::Object(value.clone()));
        if value.contains_key("@id") && (value.len() == 1 || (value.len() == 2 && value.contains_key("@index"))) {
            let id = value["@id"].as_str().unwrap_or("");
            if type_mapping == Some("@id") {
                result = Some(to_json_value(self.iri(id, None, false, false)?));
            } else if type_mapping == Some("@vocab") {
                result = Some(to_json_value(self.iri(id, None, true, false)?));
            }
        } else if value.contains_key("@type") && type_mapping.is_some_and(|d| json_contains(d, &value["@type"])) {
            result = value.get("@value").cloned();
        } else if type_mapping == Some("@none")
            || (value.contains_key("@type") && type_mapping.is_none_or(|d| !json_contains(d, &value["@type"])))
        {
            if let Some(types) = value.get("@type").filter(|t| !t.is_null()) {
                let compacted: Vec<Json> = types
                    .items()
                    .iter()
                    .map(|t| Ok(Json::String(self.iri(t.as_str().unwrap_or(""), None, true, false)?)))
                    .collect::<Result<_>>()?;
                let mut o = value.clone();
                o.insert("@type".to_owned(), Json::Array(compacted));
                result = Some(Json::Object(o));
            }
        } else if !matches!(value.get("@value"), Some(Json::String(_))) {
            if !value.contains_key("@index") || index_container {
                result = value.get("@value").cloned();
            }
        } else {
            let value_language = value.get("@language");
            let language_matches = (matches!(value_language, Some(Json::String(_)))
                && matches!(&language, Some(Json::String(l)) if l.eq_ignore_ascii_case(value_language.and_then(Json::as_str).unwrap_or(""))))
                || (language.as_ref().is_none_or(Json::is_null) && value_language.is_none_or(Json::is_null));
            let value_direction = value.get("@direction");
            let parse_dir = |d: &str| match d.to_uppercase().as_str() {
                "LTR" => Ok(Dir::Ltr),
                "RTL" => Ok(Dir::Rtl),
                "NULL" => Ok(Dir::Null),
                other => Err(context::error(&format!("invalid base direction {other}"))),
            };
            let direction_matches = match direction {
                Some(d) if d != Dir::Null => match value_direction {
                    Some(Json::String(v)) => parse_dir(v)? == d,
                    _ => false,
                },
                _ => match value_direction {
                    None => true,
                    Some(v) => parse_dir(v.as_str().unwrap_or(""))? == Dir::Null,
                },
            };
            if language_matches && direction_matches && (!value.contains_key("@index") || index_container) {
                result = value.get("@value").cloned();
            }
        }
        if let Some(Json::Object(o)) = &result {
            let mut compacted = Object::new();
            for (k, v) in o {
                compacted.insert(self.iri(k, None, true, false)?, v.clone());
            }
            result = Some(Json::Object(compacted));
        }
        Ok(result)
    }

    /// `Compaction.compact`.
    fn compact(&self, active_property: Option<&str>, element: &Json) -> Result<Json> {
        crate::par::step();
        // 2.
        if element.is_scalar() {
            return Ok(element.clone());
        }
        let def = self.term(active_property);
        // 3.
        let object = match element {
            Json::Array(items) => {
                let mut result = Vec::new();
                for item in items {
                    let c = self.compact(active_property, item)?;
                    if !c.is_null() {
                        result.push(c);
                    }
                }
                if result.len() != 1
                    || matches!(active_property, Some("@graph" | "@set"))
                    || def.is_some_and(|d| d.has_container("@list") || d.has_container("@set"))
                {
                    return Ok(Json::Array(result));
                }
                return Ok(result.pop().expect("one"));
            }
            Json::Object(o) => o,
            _ => unreachable!("not a scalar"),
        };
        // 7. A node that says more than its name is given back whole, and goes on below: what is within it is not to be
        // copied for each node it is within.
        let named = object.contains_key("@id")
            && (object.len() == 1
                || object.len() == 2 && object.contains_key("@index")
                || def.is_some_and(|d| d.type_mapping.as_deref() == Some("@json")));
        if object.contains_key("@value") || named {
            let result = self.value(object, active_property)?;
            if let Some(r) = &result
                && (r.is_scalar() || def.is_some_and(|d| d.type_mapping.as_deref() == Some("@json")))
            {
                return Ok(r.clone());
            }
        }
        // 8.
        if is_list_object(element) && def.is_some_and(|d| d.has_container("@list")) {
            return self.compact(active_property, &object["@list"]);
        }
        // 9. - 10.
        let inside_reverse = active_property == Some("@reverse");
        let mut result = MapBuilder::default();
        // 12.
        for (expanded_property, expanded_value) in object {
            match expanded_property.as_str() {
                "@id" => {
                    let compacted = match expanded_value {
                        Json::String(s) => to_json_value(self.iri(s, None, false, false)?),
                        _ => Json::Null,
                    };
                    let alias = self.iri("@id", None, true, false)?;
                    result.put(&alias, compacted);
                    continue;
                }
                "@type" => {
                    let compacted = match expanded_value {
                        Json::String(s) => to_json_value(self.iri(s, None, true, false)?),
                        Json::Array(types) => Json::Array(
                            types
                                .iter()
                                .map(|t| Ok(Json::String(self.iri(t.as_str().unwrap_or(""), None, true, false)?)))
                                .collect::<Result<_>>()?,
                        ),
                        _ => return Err(context::error("invalid type value")),
                    };
                    let alias = self.iri("@type", None, true, false)?;
                    let as_array = self.ctx.term(&alias).is_some_and(|d| d.has_container("@set"));
                    result.add(&alias, compacted, as_array);
                    continue;
                }
                "@reverse" => {
                    let compacted = self.compact(Some("@reverse"), expanded_value)?;
                    let mut remaining = Object::new();
                    for (k, v) in compacted.as_object().into_iter().flatten() {
                        // No term is a reverse property here (`Compactor::new`).
                        remaining.insert(k.clone(), v.clone());
                    }
                    if !remaining.is_empty() {
                        let alias = self.iri("@reverse", None, true, false)?;
                        result.put(&alias, Json::Object(remaining));
                    }
                    continue;
                }
                "@preserve" => {
                    let compacted = self.compact(active_property, expanded_value)?;
                    if !matches!(&compacted, Json::Array(a) if a.is_empty()) {
                        result.put("@preserve", compacted);
                    }
                    continue;
                }
                "@direction" | "@index" | "@language" | "@value" => {
                    let alias = self.iri(expanded_property, None, true, false)?;
                    result.put(&alias, expanded_value.clone());
                    continue;
                }
                _ => {}
            }
            // 12.7.
            if matches!(expanded_value, Json::Array(a) if a.is_empty()) {
                let item_property = self.iri(expanded_property, Some(expanded_value), true, inside_reverse)?;
                result.add(&item_property, Json::Array(Vec::new()), true);
            }
            // 12.8.
            for item in expanded_value.items() {
                let item_property = self.iri(expanded_property, Some(item), true, inside_reverse)?;
                let container: Vec<String> = self.ctx.term(&item_property).map(|d| d.container.clone()).unwrap_or_default();
                let has_container = |c: &str| container.iter().any(|x| x == c);
                let as_array = has_container("@set") || item_property == "@graph" || item_property == "@list";
                let inner = if is_list_object(item) {
                    item.get("@list").expect("a list object")
                } else if is_graph_object(item) {
                    item.get("@graph").expect("a graph object")
                } else {
                    item
                };
                let mut compacted = self.compact(Some(&item_property), inner)?;
                if is_list_object(item) {
                    compacted = Json::Array(compacted.into_array());
                    if !has_container("@list") {
                        let key = self.iri("@list", None, true, false)?;
                        let mut o = Object::new();
                        o.insert(key, compacted);
                        if let Some(index) = item.get("@index") {
                            o.insert(self.iri("@index", None, true, false)?, index.clone());
                        }
                        result.add(&item_property, Json::Object(o), as_array);
                    } else {
                        result.put(&item_property, compacted);
                    }
                } else if is_graph_object(item) {
                    // No term has a @graph container here: the graph object as it is.
                    let mut o = Object::new();
                    o.insert(self.iri("@graph", None, true, false)?, compacted);
                    if let Some(Json::String(id)) = item.get("@id") {
                        o.insert(self.iri("@id", None, true, false)?, Json::string(self.iri(id, None, false, false)?));
                    }
                    if let Some(index) = item.get("@index") {
                        o.insert(self.iri("@index", None, true, false)?, index.clone());
                    }
                    result.add(&item_property, Json::Object(o), as_array);
                } else {
                    result.add(&item_property, compacted, as_array);
                }
            }
        }
        Ok(result.build())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn framed(input: &str) -> String {
        String::from_utf8(frame_user_profile(input.as_bytes()).unwrap()).unwrap()
    }

    #[test]
    fn nothing_matched_is_the_context_alone() {
        let out = framed(r#"{"@id": "http://ex/s", "http://ex/p": "o"}"#);
        assert!(out.starts_with("{\n    \"@context\": {\n        \"geo\""), "{out}");
        assert!(!out.ends_with('\n'));
    }

    #[test]
    fn a_collection_and_its_terms() {
        let out = framed(
            r#"{"@graph": [{"@id": "http://ex/c", "@type": "http://www.opengis.net/ont/geosparql#FeatureCollection",
                "http://purl.org/dc/terms/title": "T", "http://purl.org/dc/terms/publisher": {"@id": "https://p/"}}]}"#,
        );
        assert!(out.contains("\"@type\": \"geo:FeatureCollection\""), "{out}");
        assert!(out.contains("\"publisher\": \"https://p/\""), "{out}");
        assert!(out.contains("\"title\": \"T\""), "{out}");
    }
}

#[cfg(test)]
mod scratch {
    #[test]
    fn note_order() {
        use super::*;
        let doc = json::parse(
            r#"{"@id": "http://ex/c", "http://ex/note": ["plain", {"@value": "direction", "@type": "https://www.w3.org/ns/i18n#ar_rtl"}]}"#,
        )
        .unwrap();
        let rt = Runtime { loader: &NoLoading, context_cache: Default::default() };
        let expanded = expand_document(&rt, &doc, None).unwrap();
        eprintln!("EXPANDED {}", json::pretty(&expanded).unwrap());
        let map = NodeMap::of(&expanded).unwrap();
        eprintln!("NODE {}", json::pretty(&Json::Object(map.node("@default", "http://ex/c").unwrap().clone())).unwrap());
    }
}
