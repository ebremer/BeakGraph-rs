//! The active context of JSON-LD: what terms mean where.
//!
//! Titanium's `ActiveContextBuilder`, `TermDefinitionBuilder` and
//! `UriExpansion`, statement for statement. They follow the context
//! processing, term definition and IRI expansion algorithms of JSON-LD 1.1,
//! and where they leave them this leaves them too - a term that another
//! term's expansion defines on the way is defined without the context's
//! `@protected`; a loaded context has no URL of its own to resolve further
//! references against - since what a document means to the reference is what
//! Titanium makes of it.

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;

use super::json::{Json, Object};
use super::nodemap::is_keyword;
use super::uri::{self, JavaUri, is_absolute, is_blank, is_uri, keyword_form};
use crate::{Error, Result};

/// An error of the JSON-LD algorithms, by the name its specification gives it.
pub fn error(code: &str) -> Error {
    Error::invalid(format!("JSON-LD: {code}"))
}

/// What loads the documents a context refers to.
pub trait Loader {
    /// The JSON of the document at `uri`.
    fn load(&self, uri: &JavaUri) -> Result<Json>;
}

/// What one run of the processor shares.
pub struct Runtime<'a> {
    /// Loads contexts.
    pub loader: &'a dyn Loader,
    /// Contexts loaded while a scoped context was validated, by URL.
    pub context_cache: RefCell<HashMap<String, Json>>,
}

/// A base direction; `Null` is "none", said in so many words.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Dir {
    /// `ltr`
    Ltr,
    /// `rtl`
    Rtl,
    /// `null`
    Null,
}

/// What a term stands for.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct TermDefinition {
    /// The IRI, blank node identifier or keyword.
    pub uri: Option<String>,
    /// Whether the term may be the prefix of a compact IRI.
    pub prefix: bool,
    /// Whether the term may not be redefined.
    pub protected: bool,
    /// Whether it is a reverse property.
    pub reverse: bool,
    /// The URL the term's context came from.
    pub base_url: Option<JavaUri>,
    /// The term's own context.
    pub local_context: Option<Json>,
    /// `@container`, as a set.
    pub container: Vec<String>,
    /// `@index`
    pub index: Option<String>,
    /// `@nest`
    pub nest: Option<String>,
    /// `@type`
    pub type_mapping: Option<String>,
    /// `@direction`
    pub direction: Option<Dir>,
    /// `@language`: a string, or `null`.
    pub language: Option<Json>,
}

impl TermDefinition {
    /// Whether the container mapping has `keyword`.
    pub fn has_container(&self, keyword: &str) -> bool {
        self.container.iter().any(|c| c == keyword)
    }

    fn add_container(&mut self, keyword: &str) {
        if !self.has_container(keyword) {
            self.container.push(keyword.to_owned());
        }
    }

    /// Whether the two differ in anything but `@protected`.
    fn differs_from(&self, other: &TermDefinition) -> bool {
        let same_container = self.container.len() == other.container.len() && self.container.iter().all(|c| other.has_container(c));
        !(self.uri == other.uri
            && self.prefix == other.prefix
            && self.reverse == other.reverse
            && self.base_url == other.base_url
            && same_container
            && self.direction == other.direction
            && self.index == other.index
            && self.nest == other.nest
            && self.type_mapping == other.type_mapping
            && self.language == other.language
            && self.local_context == other.local_context)
    }
}

/// The active context.
#[derive(Clone, Debug, Default)]
pub struct ActiveContext {
    /// The term definitions.
    pub terms: HashMap<String, Rc<TermDefinition>>,
    /// The base IRI: what relative IRIs of the document are resolved against.
    pub base_uri: Option<JavaUri>,
    /// The URL of the document: what relative context references are resolved against.
    pub base_url: Option<JavaUri>,
    /// The context to go back to when a non-propagated one ends.
    pub previous: Option<Rc<ActiveContext>>,
    /// `@vocab`
    pub vocab: Option<String>,
    /// `@language`
    pub language: Option<String>,
    /// `@direction`
    pub direction: Option<Dir>,
}

impl ActiveContext {
    /// An empty context of a document.
    pub fn new(base_uri: Option<JavaUri>, base_url: Option<JavaUri>) -> Self {
        ActiveContext { base_uri, base_url, ..Default::default() }
    }

    /// The definition of `term`.
    pub fn term(&self, term: &str) -> Option<&Rc<TermDefinition>> {
        self.terms.get(term)
    }
}

/// How a local context is to be processed.
#[derive(Clone, Debug)]
pub struct Processing {
    /// Context URLs loaded on the way here.
    pub remote_contexts: Vec<String>,
    /// Whether protected terms may be redefined.
    pub override_protected: bool,
    /// Whether the context holds beyond the node object it is in.
    pub propagate: bool,
    /// False while a scoped context is only being validated.
    pub validate_scoped: bool,
}

impl Default for Processing {
    fn default() -> Self {
        Processing { remote_contexts: Vec::new(), override_protected: false, propagate: true, validate_scoped: true }
    }
}

/// The most context documents one context may load, one in another.
const MAX_REMOTE_CONTEXTS: usize = 256;

/// The context processing algorithm: `active` with `local` applied.
pub fn process(
    rt: &Runtime,
    active: &ActiveContext,
    local: &Json,
    base_url: Option<&JavaUri>,
    mut how: Processing,
) -> Result<ActiveContext> {
    let mut result = active.clone();
    let mut propagate = how.propagate;
    if let Some(value) = local.get("@propagate") {
        match value {
            Json::Bool(b) => propagate = *b,
            _ => return Err(error("invalid @propagate value")),
        }
    }
    if !propagate && result.previous.is_none() {
        result.previous = Some(Rc::new(active.clone()));
    }
    for item in local.items() {
        let definition = match item {
            Json::Null => {
                if !how.override_protected && result.terms.values().any(|t| t.protected) {
                    return Err(error("invalid context nullification"));
                }
                let previous = if propagate { None } else { result.previous.clone() };
                result = ActiveContext::new(active.base_url.clone(), active.base_url.clone());
                result.previous = previous;
                continue;
            }
            Json::String(reference) => {
                fetch(rt, &mut result, reference, base_url, &mut how)?;
                continue;
            }
            Json::Object(definition) => definition,
            _ => return Err(error("invalid local context")),
        };
        let mut definition = std::borrow::Cow::Borrowed(definition);
        if let Some(version) = definition.get("@version") {
            let one_one = match version {
                Json::String(s) => s == "1.1",
                // The number as Java writes the decimal: 1.1, not 1.10.
                Json::Number(_) => Some(version) == super::json::parse("1.1").ok().as_ref(),
                _ => false,
            };
            if !one_one {
                return Err(error("invalid @version value"));
            }
        }
        if let Some(import) = definition.get("@import") {
            let Json::String(import) = import else {
                return Err(error("invalid @import value"));
            };
            let import_uri = uri::resolve_as_uri(base_url, import).map_err(|why| error(&why))?;
            let imported = import_uri.as_ref().ok_or_else(|| error("invalid @import value")).and_then(|u| rt.loader.load(u));
            let imported = imported.map_err(|e| error(&format!("invalid @import value: {e}")))?;
            let Some(Json::Object(imported_context)) = imported.get("@context") else {
                return Err(error("invalid remote context"));
            };
            if imported_context.contains_key("@import") {
                return Err(error("invalid context entry"));
            }
            // The imported entries first, in their places; this context's over them, and after them.
            let mut merged = imported_context.clone();
            for (key, value) in definition.iter() {
                merged.insert(key.clone(), value.clone());
            }
            definition = std::borrow::Cow::Owned(merged);
        }
        let definition: &Object = &definition;
        if let Some(value) = definition.get("@base") {
            match value {
                Json::Null => result.base_uri = None,
                Json::String(base) => {
                    let base_uri = if is_blank(base) { None } else { uri::create(base) };
                    match base_uri {
                        Some(base_uri) if base_uri.is_absolute() => result.base_uri = Some(base_uri),
                        Some(base_uri) => match &result.base_uri {
                            Some(current) => result.base_uri = Some(uri::resolve_uri(current, &base_uri).map_err(|why| error(&why))?),
                            None => return Err(error("invalid base IRI: a relative @base, and nothing to resolve it against")),
                        },
                        None if !is_blank(base) => return Err(error("invalid base IRI")),
                        None => {}
                    }
                }
                _ => return Err(error("invalid base IRI")),
            }
        }
        if let Some(value) = definition.get("@vocab") {
            match value {
                Json::Null => result.vocab = None,
                Json::String(vocab) if is_blank(vocab) || vocab.starts_with("_:") || is_uri(vocab) => {
                    let mapping = expand_iri(&result, vocab, true, true);
                    if vocab.starts_with("_:") || mapping.as_deref().is_some_and(is_uri) {
                        result.vocab = mapping;
                    } else {
                        return Err(error("invalid vocab mapping"));
                    }
                }
                _ => return Err(error("invalid vocab mapping")),
            }
        }
        if let Some(value) = definition.get("@language") {
            match value {
                Json::Null => result.language = None,
                Json::String(language) => result.language = Some(language.clone()),
                _ => return Err(error("invalid default language")),
            }
        }
        if let Some(value) = definition.get("@direction") {
            result.direction = Some(match value {
                Json::Null => Dir::Null,
                Json::String(d) if d.eq_ignore_ascii_case("ltr") => Dir::Ltr,
                Json::String(d) if d.eq_ignore_ascii_case("rtl") => Dir::Rtl,
                _ => return Err(error("invalid base direction")),
            });
        }
        if definition.get("@propagate").is_some_and(|p| !matches!(p, Json::Bool(_))) {
            return Err(error("invalid @propagate value"));
        }
        let mut defined = HashMap::new();
        let terms = Terms {
            base_url: base_url.cloned(),
            protected: definition.get("@protected") == Some(&Json::Bool(true)),
            override_protected: how.override_protected,
            remote_contexts: how.remote_contexts.clone(),
        };
        for key in definition.keys() {
            if !matches!(
                key.as_str(),
                "@base" | "@direction" | "@import" | "@language" | "@propagate" | "@protected" | "@version" | "@vocab"
            ) {
                create_term(rt, &mut result, definition, &mut defined, key, &terms)?;
            }
        }
    }
    Ok(result)
}

/// Loads the context document `reference` names and applies its context to `result`.
fn fetch(rt: &Runtime, result: &mut ActiveContext, reference: &str, base_url: Option<&JavaUri>, how: &mut Processing) -> Result<()> {
    let mut context_uri =
        JavaUri::parse(reference).ok_or_else(|| error(&format!("loading remote context failed: [{reference}] is not a URI")))?;
    if let Some(base_url) = base_url {
        context_uri = uri::resolve_uri(base_url, &context_uri).map_err(|why| error(&why))?;
    }
    if !context_uri.is_absolute() {
        return Err(error(&format!("loading remote context failed: the context URI [{}] is not absolute", context_uri.as_str())));
    }
    let key = context_uri.as_str().to_owned();
    if !how.validate_scoped && how.remote_contexts.contains(&key) {
        return Ok(());
    }
    if how.remote_contexts.len() > MAX_REMOTE_CONTEXTS {
        return Err(error("context overflow: too many contexts, one loading another"));
    }
    how.remote_contexts.push(key.clone());
    let nested = Processing { remote_contexts: how.remote_contexts.clone(), validate_scoped: how.validate_scoped, ..Processing::default() };
    if !how.validate_scoped {
        let cached = rt.context_cache.borrow().get(&key).cloned();
        if let Some(cached) = cached {
            *result = process(rt, result, &cached, Some(&context_uri), nested)?;
            return Ok(());
        }
    }
    let document = rt.loader.load(&context_uri).map_err(|e| error(&format!("loading remote context failed: {e}")))?;
    let Some(object) = document.as_object() else {
        return Err(error("invalid remote context: the context document is not an object"));
    };
    let Some(mut imported) = object.get("@context").cloned() else {
        return Err(error("invalid remote context: the context document has no @context"));
    };
    if let Json::Object(context) = &mut imported {
        context.shift_remove("@base");
    }
    // The document came from a file, not from a URL: its context has nothing to resolve against.
    *result = process(rt, result, &imported, None, nested).map_err(|e| error(&format!("loading remote context failed: {e}")))?;
    if !how.validate_scoped {
        rt.context_cache.borrow_mut().insert(key, imported);
    }
    Ok(())
}

/// What the terms of one context definition are created with.
#[derive(Clone, Debug, Default)]
struct Terms {
    base_url: Option<JavaUri>,
    protected: bool,
    override_protected: bool,
    remote_contexts: Vec<String>,
}

/// Where the first `:` after the first character is.
pub fn colon_after_first(s: &str) -> Option<usize> {
    s.char_indices().skip(1).find(|&(_, c)| c == ':').map(|(i, _)| i)
}

/// A compact IRI's prefix and suffix, when `value` has the shape of one.
fn compact_iri(value: &str) -> Option<(&str, &str)> {
    let split = colon_after_first(value)?;
    let (prefix, suffix) = (&value[..split], &value[split + 1..]);
    let first = prefix.chars().next()?;
    (!suffix.starts_with('/') && (prefix == "_" || (first.is_alphabetic() && (first as u32) < 0x10000))).then_some((prefix, suffix))
}

/// Whether `container`, a string or an array, has `keyword`.
pub fn json_contains(keyword: &str, container: &Json) -> bool {
    match container {
        Json::String(s) => s == keyword,
        Json::Array(items) => items.iter().any(|i| i.as_str() == Some(keyword)),
        Json::Object(o) => o.contains_key(keyword),
        _ => false,
    }
}

fn valid_container(container: &Json) -> bool {
    let container = match container {
        Json::Array(items) if items.len() == 1 => &items[0],
        other => other,
    };
    match container {
        Json::String(s) => matches!(s.as_str(), "@graph" | "@id" | "@index" | "@language" | "@list" | "@set" | "@type"),
        Json::Array(items) => {
            let has = |keyword: &str| json_contains(keyword, container);
            if items.len() > 3 {
                false
            } else if has("@graph") && (has("@id") || has("@index")) {
                items.len() == 2 || has("@set")
            } else {
                items.len() == 2 && has("@set") && (has("@graph") || has("@id") || has("@index") || has("@language") || has("@type"))
            }
        }
        _ => false,
    }
}

/// The create term definition algorithm.
fn create_term(
    rt: &Runtime,
    ctx: &mut ActiveContext,
    local: &Object,
    defined: &mut HashMap<String, bool>,
    term: &str,
    with: &Terms,
) -> Result<()> {
    if is_blank(term) {
        return Err(error("invalid term definition"));
    }
    match defined.get(term) {
        Some(true) => return Ok(()),
        Some(false) => return Err(error("cyclic IRI mapping")),
        None => {}
    }
    defined.insert(term.to_owned(), false);
    let value = local.get(term);
    if term == "@type" {
        let allowed = match value {
            Some(Json::Object(map)) => match (map.len(), map.get("@container"), map.contains_key("@protected")) {
                (1, Some(container), _) => container.as_str() == Some("@set"),
                (2, Some(container), true) => json_contains("@set", container),
                (1, None, true) => true,
                _ => false,
            },
            _ => false,
        };
        if !allowed {
            return Err(error("keyword redefinition"));
        }
    } else if is_keyword(term) {
        return Err(error(&format!("keyword redefinition: {term}")));
    } else if keyword_form(term) {
        return Ok(());
    }
    let previous = ctx.terms.remove(term);
    let empty = Object::new();
    let (object, simple, id): (&Object, bool, Option<&Json>) = match value {
        None | Some(Json::Null) => (&empty, false, Some(&Json::Null)),
        Some(Json::String(_)) => (&empty, true, value),
        Some(Json::Object(object)) => (object, false, object.get("@id")),
        Some(_) => return Err(error("invalid term definition")),
    };
    let mut definition = TermDefinition { protected: with.protected, ..Default::default() };
    if let Some(protected) = object.get("@protected") {
        match protected {
            Json::Bool(b) => definition.protected = *b,
            _ => return Err(error("invalid @protected value")),
        }
    }
    // A term that this one's definition needs is defined as Titanium defines it there: with nothing of this context's.
    let plain = Terms::default();
    if let Some(type_mapping) = object.get("@type") {
        let Json::String(type_mapping) = type_mapping else {
            return Err(error("invalid type mapping"));
        };
        let Some(expanded) = expand_iri_defining(rt, ctx, local, defined, type_mapping, &plain)? else {
            return Err(error("invalid type mapping"));
        };
        if !matches!(expanded.as_str(), "@id" | "@json" | "@none" | "@vocab") && !is_absolute(&expanded) {
            return Err(error("invalid type mapping"));
        }
        definition.type_mapping = Some(expanded);
    }
    if let Some(reverse) = object.get("@reverse") {
        if object.contains_key("@id") || object.contains_key("@nest") {
            return Err(error("invalid reverse property"));
        }
        let Json::String(reverse) = reverse else {
            return Err(error("invalid IRI mapping"));
        };
        if keyword_form(reverse) {
            return Ok(());
        }
        definition.uri = expand_iri_defining(rt, ctx, local, defined, reverse, &plain)?;
        if !definition.uri.as_deref().is_some_and(is_uri) {
            return Err(error("invalid IRI mapping"));
        }
        match object.get("@container") {
            None | Some(Json::Null) => {}
            Some(Json::String(container)) if container == "@set" || container == "@index" => definition.add_container(container),
            Some(_) => return Err(error("invalid reverse property")),
        }
        definition.reverse = true;
        // Titanium sets the term here, and goes on to the rest of the definition with it set.
        ctx.terms.insert(term.to_owned(), Rc::new(definition.clone()));
        defined.insert(term.to_owned(), true);
    } else if id.is_some_and(|id| id.as_str() != Some(term)) {
        let id = id.expect("tested");
        if !id.is_null() {
            let Json::String(id) = id else {
                return Err(error("invalid IRI mapping"));
            };
            if !is_keyword(id) && keyword_form(id) {
                return Ok(());
            }
            definition.uri = expand_iri_defining(rt, ctx, local, defined, id, &plain)?;
            let Some(mapping) = definition.uri.clone() else {
                return Err(error("invalid IRI mapping"));
            };
            if mapping == "@context" {
                return Err(error("invalid keyword alias"));
            }
            if !is_keyword(&mapping) && !is_uri(&mapping) && !mapping.starts_with("_:") {
                return Err(error("invalid IRI mapping"));
            }
            let but_last = |s: &str| s.char_indices().next_back().map_or(0, |(i, _)| i);
            if colon_after_first(&term[..but_last(term)]).is_some() || term.contains('/') {
                defined.insert(term.to_owned(), true);
                let expanded = expand_iri_defining(rt, ctx, local, defined, term, &plain)?;
                if expanded.as_deref() != Some(mapping.as_str()) {
                    return Err(error("invalid IRI mapping"));
                }
            }
            if !definition.prefix {
                definition.prefix = !term.contains(':')
                    && !term.contains('/')
                    && simple
                    && ((uri::ends_with_gen_delim(&mapping) && is_uri(&mapping[..but_last(&mapping)])) || mapping.starts_with("_:"));
            }
        }
    } else if colon_after_first(term).is_some() {
        let compact = compact_iri(term).filter(|(prefix, _)| *prefix != "_");
        if let Some((prefix, _)) = compact {
            if local.contains_key(prefix) {
                create_term(rt, ctx, local, defined, prefix, &plain)?;
            }
        }
        match compact.and_then(|(prefix, suffix)| ctx.terms.get(prefix).map(|p| (p, suffix))) {
            Some((prefix, suffix)) => definition.uri = prefix.uri.as_ref().map(|u| format!("{u}{suffix}")),
            None if is_uri(term) || term.starts_with("_:") => definition.uri = Some(term.to_owned()),
            None => {}
        }
    } else if term.contains('/') {
        definition.uri = expand_iri_defining(rt, ctx, local, defined, term, &plain)?;
        if !definition.uri.as_deref().is_some_and(is_uri) {
            return Err(error("invalid IRI mapping"));
        }
    } else if term == "@type" {
        definition.uri = Some("@type".to_owned());
    } else {
        match &ctx.vocab {
            Some(vocab) => definition.uri = Some(format!("{vocab}{term}")),
            None => return Err(error("invalid IRI mapping")),
        }
    }
    if let Some(container) = object.get("@container") {
        if !valid_container(container) {
            return Err(error("invalid container mapping"));
        }
        for keyword in container.items().iter().filter_map(Json::as_str) {
            definition.add_container(keyword);
        }
        if definition.has_container("@type") {
            match definition.type_mapping.as_deref() {
                None => definition.type_mapping = Some("@id".to_owned()),
                Some("@id" | "@vocab") => {}
                Some(_) => return Err(error("invalid type mapping")),
            }
        }
    }
    if let Some(index) = object.get("@index") {
        let Some(index) = index.as_str().filter(|_| definition.has_container("@index")) else {
            return Err(error("invalid term definition"));
        };
        let expanded = expand_iri_defining(rt, ctx, local, defined, index, &plain)?;
        if !expanded.as_deref().is_some_and(is_uri) {
            return Err(error("invalid term definition"));
        }
        definition.index = Some(index.to_owned());
    }
    if let Some(context) = object.get("@context") {
        // Only to see that it can be processed: the term keeps the context as it is written.
        let how =
            Processing { remote_contexts: with.remote_contexts.clone(), override_protected: true, propagate: true, validate_scoped: false };
        process(rt, ctx, context, with.base_url.as_ref(), how).map_err(|e| error(&format!("invalid scoped context: {e}")))?;
        definition.local_context = Some(context.clone());
        definition.base_url = with.base_url.clone();
    }
    if !object.contains_key("@type") {
        match object.get("@language") {
            None => {}
            Some(language @ (Json::Null | Json::String(_))) => definition.language = Some(language.clone()),
            Some(_) => return Err(error("invalid language mapping")),
        }
        match object.get("@direction") {
            None => {}
            Some(Json::Null) => definition.direction = Some(Dir::Null),
            Some(Json::String(d)) if d == "ltr" => definition.direction = Some(Dir::Ltr),
            Some(Json::String(d)) if d == "rtl" => definition.direction = Some(Dir::Rtl),
            Some(_) => return Err(error("invalid base direction")),
        }
    }
    if let Some(nest) = object.get("@nest") {
        match nest.as_str() {
            Some(nest) if !is_keyword(nest) || nest == "@nest" => definition.nest = Some(nest.to_owned()),
            _ => return Err(error("invalid @nest value")),
        }
    }
    if let Some(prefix) = object.get("@prefix") {
        if term.contains(':') || term.contains('/') {
            return Err(error("invalid term definition"));
        }
        match prefix {
            Json::Bool(b) => definition.prefix = *b,
            _ => return Err(error("invalid @prefix value")),
        }
        if definition.prefix && definition.uri.as_deref().is_some_and(is_keyword) {
            return Err(error("invalid term definition"));
        }
    }
    const ENTRIES: [&str; 11] =
        ["@id", "@reverse", "@container", "@context", "@direction", "@index", "@language", "@nest", "@prefix", "@protected", "@type"];
    if !object.keys().all(|k| ENTRIES.contains(&k.as_str())) {
        return Err(error("invalid term definition"));
    }
    match previous {
        Some(previous) if !with.override_protected && previous.protected => {
            if definition.differs_from(&previous) {
                return Err(error("protected term redefinition"));
            }
            ctx.terms.insert(term.to_owned(), previous);
        }
        _ => {
            ctx.terms.insert(term.to_owned(), Rc::new(definition));
        }
    }
    defined.insert(term.to_owned(), true);
    Ok(())
}

/// Something with a colon after its first character that is no compact IRI
/// to Titanium: a blank node identifier, or `//` after the colon.
fn as_it_is(value: &str, split: usize) -> bool {
    (split == 1 && value.starts_with('_')) || value[split + 1..].starts_with("//")
}

/// What an IRI, a compact IRI, a term or a keyword stands for in `ctx`
/// (the IRI expansion algorithm, as Titanium has it). `None` for a string
/// that looks like a keyword and is none.
pub fn expand_iri(ctx: &ActiveContext, value: &str, vocab: bool, document_relative: bool) -> Option<String> {
    if is_keyword(value) {
        return Some(value.to_owned());
    }
    if keyword_form(value) {
        return None;
    }
    if let Some(definition) = ctx.terms.get(value).filter(|d| vocab || d.uri.as_deref().is_some_and(is_keyword)) {
        return definition.uri.clone();
    }
    expand_tail(ctx, value, vocab, document_relative)
}

/// [`expand_iri`] for a context that is being built, relative to the
/// vocabulary: a term of the context that the value needs is defined first.
fn expand_iri_defining(
    rt: &Runtime,
    ctx: &mut ActiveContext,
    local: &Object,
    defined: &mut HashMap<String, bool>,
    value: &str,
    with: &Terms,
) -> Result<Option<String>> {
    if is_keyword(value) {
        return Ok(Some(value.to_owned()));
    }
    if keyword_form(value) {
        return Ok(None);
    }
    // Titanium asks whether the *value* of the entry is defined, and then defines the entry.
    if let Some(Json::String(entry)) = local.get(value) {
        if defined.get(entry.as_str()) != Some(&true) {
            create_term(rt, ctx, local, defined, value, with)?;
        }
    }
    if let Some(definition) = ctx.terms.get(value) {
        return Ok(definition.uri.clone());
    }
    if let Some(split) = colon_after_first(value) {
        let prefix = &value[..split];
        if !as_it_is(value, split) && local.contains_key(prefix) && defined.get(prefix) != Some(&true) {
            create_term(rt, ctx, local, defined, prefix, with)?;
        }
    }
    Ok(expand_tail(ctx, value, true, false))
}

/// IRI expansion from where the value is known not to be a term.
fn expand_tail(ctx: &ActiveContext, value: &str, vocab: bool, document_relative: bool) -> Option<String> {
    let mut result = value.to_owned();
    if let Some(split) = colon_after_first(value) {
        if as_it_is(value, split) {
            return Some(result);
        }
        let (prefix, suffix) = (&value[..split], &value[split + 1..]);
        if let Some(mapping) = ctx.terms.get(prefix).filter(|d| d.prefix).and_then(|d| d.uri.as_ref()) {
            result = format!("{mapping}{suffix}");
        }
        if result.starts_with("_:") || is_absolute(&result) {
            return Some(result);
        }
    }
    match &ctx.vocab {
        Some(mapping) if vocab => Some(format!("{mapping}{result}")),
        _ if document_relative => Some(uri::resolve(ctx.base_uri.as_ref(), &result)),
        _ => Some(result),
    }
}
