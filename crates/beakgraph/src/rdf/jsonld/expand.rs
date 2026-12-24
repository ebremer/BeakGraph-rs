//! The expansion algorithm of JSON-LD 1.1, as Titanium runs it.
//!
//! `Expansion`, `ArrayExpansion`, `ScalarExpansion`, `ObjectExpansion`,
//! `ObjectExpansion1314` and `ValueExpansion`, statement for statement, in
//! the one mode the reference uses them in: JSON-LD 1.1, entries in the order
//! they are written, undefined terms dropped, no frame, no RDF-star. Where
//! they are not the specification's algorithm this is not either: `@graph`
//! is expanded in the context the types were read in; a second entry that
//! expands to `@type` is added as one value, an array in an array; the
//! context of an `@id` or `@type` map is the previous one only without
//! `@set`.

use std::rc::Rc;

use super::context::{ActiveContext, Dir, Processing, Runtime, error, expand_iri, json_contains, process};
use super::json::{Json, Object};
use super::nodemap::{is_graph_object, is_keyword, is_list_object, is_node_object, is_value_object};
use super::uri::{JavaUri, is_uri};
use crate::Result;
use crate::order::utf16;

/// What every step of one expansion has at hand.
pub struct Expander<'a> {
    /// The loader and the cache of contexts.
    pub rt: &'a Runtime<'a>,
    /// The URL of the document: what its context references are resolved against.
    pub base_url: Option<JavaUri>,
}

fn object(members: impl IntoIterator<Item = (&'static str, Json)>) -> Json {
    Json::Object(members.into_iter().map(|(k, v)| (k.to_owned(), v)).collect())
}

/// `value` as an array: itself, or an array of it alone.
fn array_of(value: Json) -> Json {
    match value {
        Json::Array(_) => value,
        other => Json::Array(vec![other]),
    }
}

/// `{"@graph": [...]}` around a value.
fn graph_object(value: Json) -> Json {
    object([("@graph", array_of(value))])
}

/// Adds to the array at `key`, which is made one if it is not: an array's
/// items one by one, arrays among them too.
fn add(result: &mut Object, key: &str, value: Json) {
    fn push(into: &mut Vec<Json>, value: Json) {
        match value {
            Json::Array(items) => items.into_iter().for_each(|item| push(into, item)),
            other => into.push(other),
        }
    }
    let entry = result.entry(key.to_owned()).or_insert_with(|| Json::Array(Vec::new()));
    if !matches!(entry, Json::Array(_)) {
        *entry = Json::Array(vec![std::mem::replace(entry, Json::Null)]);
    }
    if let Json::Array(into) = entry {
        push(into, value);
    }
}

/// Adds to the values of a reverse property, in the `@reverse` map of `result`.
fn add_reverse(result: &mut Object, property: &str, item: Json) {
    let entry = result.entry("@reverse".to_owned()).or_insert_with(|| Json::Object(Object::new()));
    if let Json::Object(reverse) = entry {
        add(reverse, property, item);
    }
}

fn sorted_keys(object: &Object) -> Vec<&String> {
    let mut keys: Vec<&String> = object.keys().collect();
    keys.sort_by(|a, b| utf16::cmp(a, b));
    keys
}

/// The string items of a value, or the value itself if it is a string, in the order of Java's strings.
fn sorted_strings(value: &Json) -> Vec<&str> {
    let mut strings: Vec<&str> = value.items().iter().filter_map(Json::as_str).collect();
    strings.sort_by(|a, b| utf16::cmp(a, b));
    strings
}

impl Expander<'_> {
    /// Applies a context a term carries (`@context` in its definition).
    fn scoped(&self, ctx: &ActiveContext, context: &Json, term: &str, how: Processing) -> Result<ActiveContext> {
        let base_url = ctx.term(term).and_then(|t| t.base_url.clone());
        process(self.rt, ctx, context, base_url.as_ref(), how)
    }

    /// The expansion algorithm: `element`, the value of `active_property` in `ctx`.
    pub fn expand(&self, ctx: &ActiveContext, element: &Json, active_property: Option<&str>, from_map: bool) -> Result<Json> {
        crate::par::step();
        match element {
            Json::Null => Ok(Json::Null),
            Json::Array(items) => {
                let list = active_property.and_then(|p| ctx.term(p)).is_some_and(|t| t.has_container("@list"));
                let mut result = Vec::new();
                for item in items {
                    let mut expanded = self.expand(ctx, item, active_property, from_map)?;
                    if list && matches!(expanded, Json::Array(_)) {
                        expanded = object([("@list", expanded)]);
                    }
                    match expanded {
                        Json::Array(items) => result.extend(items.into_iter().filter(|i| !i.is_null())),
                        Json::Null => {}
                        other => result.push(other),
                    }
                }
                Ok(Json::Array(result))
            }
            Json::Object(members) => {
                let property_context = active_property.and_then(|p| ctx.term(p)).and_then(|t| t.local_context.clone());
                self.expand_object(ctx, property_context.as_ref(), members, active_property, from_map)
            }
            scalar => {
                let Some(property) = active_property.filter(|p| *p != "@graph") else {
                    return Ok(Json::Null);
                };
                match ctx.term(property).and_then(|t| t.local_context.clone()) {
                    Some(context) => expand_value(&self.scoped(ctx, &context, property, Processing::default())?, scalar, Some(property)),
                    None => expand_value(ctx, scalar, Some(property)),
                }
            }
        }
    }

    fn expand_object(
        &self,
        ctx: &ActiveContext,
        property_context: Option<&Json>,
        element: &Object,
        active_property: Option<&str>,
        from_map: bool,
    ) -> Result<Json> {
        let mut ctx: std::borrow::Cow<ActiveContext> = std::borrow::Cow::Borrowed(ctx);
        // A context that was not to propagate ends here, unless this is a value or a reference to a node.
        if let (Some(previous), false) = (&ctx.previous, from_map) {
            let stays = sorted_keys(element).into_iter().any(|key| {
                let expanded = expand_iri(&ctx, key, true, false);
                expanded.as_deref() == Some("@value") || (expanded.as_deref() == Some("@id") && element.len() == 1)
            });
            if !stays {
                ctx = std::borrow::Cow::Owned(previous.as_ref().clone());
            }
        }
        if let (Some(context), Some(property)) = (property_context, active_property) {
            ctx = std::borrow::Cow::Owned(self.scoped(
                &ctx,
                context,
                property,
                Processing { override_protected: true, ..Processing::default() },
            )?);
        }
        if let Some(context) = element.get("@context") {
            ctx = std::borrow::Cow::Owned(process(self.rt, &ctx, context, self.base_url.as_ref(), Processing::default())?);
        }
        // The contexts of the types, each in the order of its name; terms are looked up in the context before them.
        let type_ctx: Rc<ActiveContext> = Rc::new(ctx.clone().into_owned());
        let mut type_key: Option<&String> = None;
        for key in sorted_keys(element) {
            if expand_iri(&ctx, key, true, false).as_deref() != Some("@type") {
                continue;
            }
            type_key.get_or_insert(key);
            for term in sorted_strings(&element[key]) {
                if let Some(context) = type_ctx.term(term).and_then(|t| t.local_context.clone()) {
                    ctx = std::borrow::Cow::Owned(self.scoped(
                        &ctx,
                        &context,
                        term,
                        Processing { propagate: false, ..Processing::default() },
                    )?);
                }
            }
        }
        let input_type = match type_key.map(|key| &element[key]) {
            Some(types @ Json::Array(_)) => sorted_strings(types).last().and_then(|last| expand_iri(&ctx, last, true, false)),
            Some(Json::String(one)) => expand_iri(&ctx, one, true, false),
            _ => None,
        };
        let mut result = Object::new();
        self.entries(&ctx, &type_ctx, element, active_property, input_type.as_deref(), &mut result)?;

        if result.contains_key("@value") {
            const VALUE_ENTRIES: [&str; 6] = ["@type", "@value", "@direction", "@language", "@index", "@annotation"];
            if !result.keys().all(|k| VALUE_ENTRIES.contains(&k.as_str())) {
                return Err(error("invalid value object"));
            }
            if (result.contains_key("@direction") || result.contains_key("@language")) && result.contains_key("@type") {
                return Err(error("invalid value object"));
            }
            let datatype = result.get("@type");
            if !datatype.is_some_and(|t| json_contains("@json", t)) {
                match &result["@value"] {
                    Json::Null => return Ok(Json::Null),
                    Json::Array(items) if items.is_empty() => return Ok(Json::Null),
                    Json::String(_) => {}
                    _ if result.contains_key("@language") => return Err(error("invalid language-tagged value")),
                    _ => {}
                }
                if datatype.is_some_and(|t| !t.as_str().is_some_and(is_uri)) {
                    return Err(error("invalid typed value"));
                }
            }
        } else if result.contains_key("@type") {
            if let Some(types) = result.get_mut("@type").filter(|t| !matches!(t, Json::Array(_) | Json::Null)) {
                *types = Json::Array(vec![std::mem::replace(types, Json::Null)]);
            }
        } else if result.contains_key("@list") || result.contains_key("@set") {
            if result.len() > 2 || (result.len() == 2 && !result.contains_key("@index")) {
                return Err(error("invalid set or list object"));
            }
            match result.get("@set") {
                Some(Json::Object(set)) => result = set.clone(),
                Some(set) => return Ok(set.clone()),
                None => {}
            }
        }
        // What is left of an object that says nothing.
        if result.len() == 1 && result.contains_key("@language") {
            return Ok(Json::Null);
        }
        if active_property.is_none_or(|p| p == "@graph") {
            if result.is_empty() || result.contains_key("@value") || result.contains_key("@list") {
                return Ok(Json::Null);
            }
            if result.len() == 1 && result.contains_key("@id") {
                return Ok(Json::Null);
            }
        }
        Ok(Json::Object(result))
    }

    /// Steps 13 and 14: the entries of `element` into `result`, and then those of its nests.
    fn entries(
        &self,
        ctx: &ActiveContext,
        type_ctx: &ActiveContext,
        element: &Object,
        active_property: Option<&str>,
        input_type: Option<&str>,
        result: &mut Object,
    ) -> Result<()> {
        let mut nests: Vec<&String> = Vec::new();
        for (key, value) in element {
            if key == "@context" {
                continue;
            }
            let Some(property) = expand_iri(ctx, key, true, false).filter(|p| p.contains(':') || is_keyword(p)) else {
                // Not a term, not an IRI: the entry is dropped.
                continue;
            };
            if is_keyword(&property) {
                if active_property == Some("@reverse") {
                    return Err(error("invalid reverse property map"));
                }
                if result.contains_key(&property) && property != "@included" && property != "@type" {
                    return Err(error(&format!("colliding keywords: '{key}' is a second {property}")));
                }
                let mut expanded: Option<Json>;
                match property.as_str() {
                    "@id" => {
                        let Json::String(id) = value else {
                            return Err(error("invalid @id value: not a string"));
                        };
                        expanded = Some(expand_iri(ctx, id, false, true).map_or(Json::Null, Json::String));
                    }
                    "@type" => {
                        let all_strings = match value {
                            Json::String(_) => true,
                            Json::Array(items) => items.iter().all(|i| matches!(i, Json::String(_))),
                            _ => false,
                        };
                        if !all_strings {
                            return Err(error("invalid type value"));
                        }
                        expanded = match value {
                            Json::String(one) => expand_iri(type_ctx, one, true, true).map(Json::String),
                            _ => Some(Json::Array(
                                value
                                    .items()
                                    .iter()
                                    .filter_map(Json::as_str)
                                    .filter_map(|t| expand_iri(type_ctx, t, true, true))
                                    .map(Json::String)
                                    .collect(),
                            )),
                        };
                        // A second entry that is @type: its value after the first's, as one value.
                        if let Some(existing) = result.get("@type") {
                            let Some(second) = expanded else {
                                return Err(error("invalid type value: a second @type that is no IRI"));
                            };
                            let mut types = existing.clone().into_array();
                            types.push(second);
                            expanded = Some(Json::Array(types));
                        }
                    }
                    "@graph" => expanded = Some(array_of(self.expand(type_ctx, value, Some("@graph"), false)?)),
                    "@included" => {
                        let included = match self.expand(ctx, value, None, false)? {
                            Json::Null => return Err(error("invalid @included value")),
                            other => other.into_array(),
                        };
                        if !included.iter().all(is_node_object) {
                            return Err(error("invalid @included value"));
                        }
                        let mut all = result.get("@included").map(|i| i.clone().into_array()).unwrap_or_default();
                        all.extend(included);
                        expanded = Some(Json::Array(all));
                    }
                    "@value" => {
                        if input_type != Some("@json") && !value.is_scalar() {
                            return Err(error("invalid value object value"));
                        }
                        if value.is_null() {
                            result.insert("@value".to_owned(), Json::Null);
                            continue;
                        }
                        expanded = Some(value.clone());
                    }
                    "@language" => match value {
                        Json::String(language) => expanded = Some(Json::String(language.to_lowercase())),
                        _ => return Err(error("invalid language-tagged string")),
                    },
                    "@direction" => match value.as_str() {
                        Some("ltr" | "rtl") => expanded = Some(value.clone()),
                        _ => return Err(error("invalid base direction")),
                    },
                    "@index" => match value {
                        Json::String(_) => expanded = Some(value.clone()),
                        _ => return Err(error("invalid @index value")),
                    },
                    "@list" => {
                        let Some(active) = active_property.filter(|p| *p != "@graph") else {
                            continue;
                        };
                        expanded = Some(array_of(self.expand(ctx, value, Some(active), false)?));
                    }
                    "@set" => expanded = Some(self.expand(ctx, value, active_property, false)?),
                    "@reverse" => {
                        if !matches!(value, Json::Object(_)) {
                            return Err(error("invalid @reverse value"));
                        }
                        if let Json::Object(reversed) = self.expand(ctx, value, Some("@reverse"), false)? {
                            // What is reverse in a reverse is forward again.
                            if let Some(Json::Object(forward)) = reversed.get("@reverse") {
                                for (property, values) in forward {
                                    add(result, property, values.clone());
                                }
                            }
                            for (property, values) in reversed.iter().filter(|(k, _)| *k != "@reverse") {
                                for item in values.as_array().into_iter().flatten() {
                                    if is_list_object(item) || is_value_object(item) {
                                        return Err(error("invalid reverse property value"));
                                    }
                                    add_reverse(result, property, item.clone());
                                }
                            }
                        }
                        continue;
                    }
                    "@nest" => {
                        if !nests.contains(&key) {
                            nests.push(key);
                        }
                        continue;
                    }
                    // @annotation is RDF-star's, which is off; the other keywords say nothing in a node.
                    _ => continue,
                }
                if let Some(expanded) = expanded {
                    result.insert(property, expanded);
                }
                continue;
            }

            let term = ctx.term(key);
            let has = |keyword: &str| term.is_some_and(|t| t.has_container(keyword));
            let mut expanded = if term.is_some_and(|t| t.type_mapping.as_deref() == Some("@json")) {
                object([("@value", value.clone()), ("@type", Json::string("@json"))])
            } else if let (true, Json::Object(by_language)) = (has("@language"), value) {
                let direction = term.and_then(|t| t.direction).or(ctx.direction);
                let mut values = Vec::new();
                for (language, texts) in by_language {
                    for text in texts.items() {
                        let text = match text {
                            Json::Null => continue,
                            Json::String(_) => text.clone(),
                            _ => return Err(error("invalid language map value")),
                        };
                        let mut tagged = Object::new();
                        tagged.insert("@value".to_owned(), text);
                        if language != "@none" && expand_iri(ctx, language, true, false).as_deref() != Some("@none") {
                            tagged.insert("@language".to_owned(), Json::String(language.to_lowercase()));
                        }
                        match direction {
                            Some(Dir::Ltr) => drop(tagged.insert("@direction".to_owned(), Json::string("ltr"))),
                            Some(Dir::Rtl) => drop(tagged.insert("@direction".to_owned(), Json::string("rtl"))),
                            Some(Dir::Null) | None => {}
                        }
                        values.push(Json::Object(tagged));
                    }
                }
                Json::Array(values)
            } else if let (true, Json::Object(by_index)) = (has("@index") || has("@type") || has("@id"), value) {
                let index_key = term.and_then(|t| t.index.as_deref()).unwrap_or("@index");
                let mut values = Vec::new();
                for (index, index_value) in by_index {
                    let mut map_ctx: std::borrow::Cow<ActiveContext> = std::borrow::Cow::Borrowed(ctx);
                    if let (Some(previous), true) = (&ctx.previous, (has("@id") && !has("@set")) || has("@type")) {
                        map_ctx = std::borrow::Cow::Borrowed(previous);
                    }
                    if has("@type")
                        && let Some(context) = map_ctx.term(index).and_then(|t| t.local_context.clone())
                    {
                        map_ctx = std::borrow::Cow::Owned(self.scoped(&map_ctx, &context, index, Processing::default())?);
                    }
                    let mut expanded_index = expand_iri(ctx, index, true, false);
                    let items = self.expand(&map_ctx, &array_of(index_value.clone()), Some(key), true)?;
                    for mut item in items.into_array() {
                        if has("@graph") && !is_graph_object(&item) {
                            item = graph_object(item);
                        }
                        let none = expanded_index.as_deref() == Some("@none");
                        let Json::Object(members) = &mut item else {
                            return Err(error("a value of an index map is not an object"));
                        };
                        if has("@index") && index_key != "@index" && !none {
                            // The index is the value of a property of the item.
                            let Some(index_property) = expand_iri(ctx, index_key, true, false) else {
                                return Err(error("the property an index map is indexed by is no IRI"));
                            };
                            let mut index_values = vec![expand_value(ctx, &Json::string(index.as_str()), Some(index_key))?];
                            match members.get(&index_property) {
                                None | Some(Json::Null) => {}
                                Some(existing) => index_values.extend(existing.items().iter().cloned()),
                            }
                            members.insert(index_property, Json::Array(index_values));
                            if members.contains_key("@value") && members.len() > 1 {
                                return Err(error("invalid value object"));
                            }
                        } else if has("@index") && !members.contains_key("@index") && !none {
                            members.insert("@index".to_owned(), Json::string(index.as_str()));
                        } else if has("@id") && !members.contains_key("@id") && !none {
                            expanded_index = expand_iri(ctx, index, false, true);
                            let Some(id) = &expanded_index else {
                                return Err(error("the key of an id map is no IRI"));
                            };
                            members.insert("@id".to_owned(), Json::string(id.as_str()));
                        } else if has("@type") && !none {
                            let Some(class) = &expanded_index else {
                                return Err(error("the key of a type map is no IRI"));
                            };
                            let mut types = vec![Json::string(class.as_str())];
                            match members.get("@type") {
                                None | Some(Json::Null) => {}
                                Some(existing) => types.extend(existing.items().iter().cloned()),
                            }
                            members.insert("@type".to_owned(), Json::Array(types));
                        }
                        values.push(item);
                    }
                }
                Json::Array(values)
            } else {
                self.expand(ctx, value, Some(key), false)?
            };
            if expanded.is_null() {
                continue;
            }
            if has("@list") && !is_list_object(&expanded) {
                expanded = object([("@list", array_of(expanded))]);
            }
            if has("@graph") && !has("@id") && !has("@index") {
                expanded = Json::Array(expanded.into_array().into_iter().map(graph_object).collect());
            }
            if term.is_some_and(|t| t.reverse) {
                for item in expanded.into_array() {
                    if is_list_object(&item) || is_value_object(&item) {
                        return Err(error("invalid reverse property value"));
                    }
                    add_reverse(result, &property, item);
                }
            } else {
                add(result, &property, expanded);
            }
        }
        // The entries of what is nested, as entries of this node.
        for nest in nests {
            for nested in element[nest].items() {
                let Json::Object(nested) = nested else {
                    return Err(error("invalid @nest value"));
                };
                if nested.keys().any(|k| expand_iri(type_ctx, k, true, false).as_deref() == Some("@value")) {
                    return Err(error("invalid @nest value"));
                }
                match ctx.term(nest).and_then(|t| t.local_context.clone()) {
                    Some(context) => {
                        let scoped = self.scoped(ctx, &context, nest, Processing { override_protected: true, ..Processing::default() })?;
                        self.entries(&scoped, type_ctx, nested, Some(nest), input_type, result)?;
                    }
                    None => self.entries(ctx, type_ctx, nested, Some(nest), input_type, result)?,
                }
            }
        }
        Ok(())
    }
}

/// The value expansion algorithm: a scalar as the value of `active_property`.
pub fn expand_value(ctx: &ActiveContext, value: &Json, active_property: Option<&str>) -> Result<Json> {
    let term = active_property.and_then(|p| ctx.term(p));
    let type_mapping = term.and_then(|t| t.type_mapping.as_deref());
    if let (Some(mapping @ ("@id" | "@vocab")), Json::String(id)) = (type_mapping, value) {
        return match expand_iri(ctx, id, mapping == "@vocab", true) {
            Some(expanded) => Ok(object([("@id", Json::String(expanded))])),
            None => Err(error("a value that is to be an IRI looks like a keyword, and is none")),
        };
    }
    let mut result = Object::new();
    result.insert("@value".to_owned(), value.clone());
    match type_mapping {
        Some(mapping) if !matches!(mapping, "@id" | "@vocab" | "@none") => {
            result.insert("@type".to_owned(), Json::string(mapping));
        }
        _ if matches!(value, Json::String(_)) => {
            // The term's language, even if it is `null`; the context's only when the term has none.
            let language = match term.and_then(|t| t.language.clone()) {
                Some(language) => Some(language),
                None => ctx.language.clone().map(Json::String),
            };
            if let Some(language @ Json::String(_)) = language {
                result.insert("@language".to_owned(), language);
            }
            match term.and_then(|t| t.direction).or(ctx.direction) {
                Some(Dir::Ltr) => drop(result.insert("@direction".to_owned(), Json::string("ltr"))),
                Some(Dir::Rtl) => drop(result.insert("@direction".to_owned(), Json::string("rtl"))),
                Some(Dir::Null) | None => {}
            }
        }
        _ => {}
    }
    Ok(Json::Object(result))
}

/// A document expanded: Titanium's `ExpansionProcessor.expand`, for a document
/// that was read from a file. `base` is the IRI the reference is told the
/// document is at.
pub fn expand_document(rt: &Runtime, document: &Json, base: Option<JavaUri>) -> Result<Json> {
    let ctx = ActiveContext::new(base.clone(), base.clone());
    let expander = Expander { rt, base_url: base };
    let expanded = match expander.expand(&ctx, document, None, false)? {
        // A document that is only a graph is its content.
        Json::Object(mut members) if members.len() == 1 && members.contains_key("@graph") => {
            members.shift_remove("@graph").expect("tested")
        }
        other => other,
    };
    Ok(match expanded {
        Json::Null => Json::Array(Vec::new()),
        other => array_of(other),
    })
}
