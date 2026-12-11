//! JSON-LD 1.1, read as the reference reads it.
//!
//! The reference hands a JSON-LD document to Titanium 1.7.0 through Jena, and
//! what a document means to it is what that processor does - which is the
//! JSON-LD 1.1 algorithms in most things, `java.net.URI`'s idea of an IRI in
//! all of them, and an order of its own for the quads: blank nodes are named
//! `_:b0`, `_:b1`, ... as its walk over the expanded document meets them, and
//! graphs, subjects and properties are stated in the order of those names.
//! The reference numbers the blank nodes of a store in the order the quads
//! arrive. So a store is the reference's only if this is Titanium, step for
//! step; the modules here are its classes:
//!
//! * [`json`]: JSON, with numbers kept as the decimals they were written as;
//! * [`uri`]: `java.net.URI`, and Titanium's resolver on it;
//! * [`context`]: context processing, term definitions, IRI expansion;
//! * [`expand`]: the expansion algorithm;
//! * [`nodemap`]: node map generation, and the quads stated from the map.
//!
//! A `@context` that is a reference is loaded from the tree of sources only,
//! as the reference loads it without `-jsonLdRemote`: relative to the
//! document, by a `file:` URL inside the tree, never over the network.

pub mod context;
pub mod expand;
pub mod json;
pub mod nodemap;
pub mod uri;

use std::cell::RefCell;
use std::collections::HashMap;
use std::path::{Component, Path, PathBuf};

use self::context::{Loader, Runtime};
use self::json::Json;
use self::uri::JavaUri;
use super::ntriples::Statement;
use crate::iri::{SENTINEL_DEPTH, SENTINEL_PREFIX, resolve_lenient, sentinel_dir};
use crate::term::{Literal, Term};
use crate::{Error, Result};

/// A path without its `.` and `..`, by its text alone.
fn normalized(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for component in std::path::absolute(path).unwrap_or_else(|_| path.to_owned()).components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            other => out.push(other),
        }
    }
    out
}

/// Loads contexts from the tree of sources, and from nowhere else.
struct SourceTree {
    /// The directory the sentinel directory stands for: the document's own, or the root of a merge.
    root: PathBuf,
}

impl SourceTree {
    /// The tree a document at `source`, parsed against `base`, lives in.
    fn of(source: &Path, base: &str) -> Self {
        let directory = normalized(source).parent().map(Path::to_owned).unwrap_or_default();
        let root = match base.strip_prefix(sentinel_dir().as_str()) {
            // In a merge the base says how far below the root the document is.
            Some(below) => {
                let mut root = directory;
                for _ in 0..below.matches('/').count() {
                    if !root.pop() {
                        break;
                    }
                }
                root
            }
            None => directory,
        };
        SourceTree { root }
    }

    /// A reference that was resolved against the sentinel base, as a path of the tree.
    fn sentinel_path(&self, uri: &JavaUri) -> Result<PathBuf> {
        if uri.as_str().contains(['?', '#']) {
            return Err(Error::invalid(format!(
                "the JSON-LD context reference {} must name a file in the source tree (no query or fragment)",
                uri.as_str()
            )));
        }
        let path = uri.path().unwrap_or_default();
        let segments: Vec<&str> = path.split('/').collect();
        let mut i = 1;
        let mut levels = 0;
        while i + 1 < segments.len() && levels < SENTINEL_DEPTH && segments[i] == "d" {
            i += 1;
            levels += 1;
        }
        // Fewer levels than the sentinel has: the reference climbed out of the tree.
        let mut target = self.root.clone();
        for _ in levels..SENTINEL_DEPTH {
            target.push("..");
        }
        for segment in segments[i.min(segments.len())..].iter().filter(|s| !s.is_empty()) {
            target.push(segment);
        }
        Ok(target)
    }
}

impl Loader for SourceTree {
    fn load(&self, uri: &JavaUri) -> Result<Json> {
        let reference = uri.as_str();
        let path = if reference.starts_with(SENTINEL_PREFIX) {
            self.sentinel_path(uri)?
        } else {
            match uri.scheme().map(str::to_ascii_lowercase).as_deref() {
                Some("file") => {
                    let path = uri.path().unwrap_or_default();
                    // "/C:/dir/file" is "C:\dir\file".
                    let drive = path.as_bytes().get(2) == Some(&b':') && path.starts_with('/');
                    PathBuf::from(if drive && cfg!(windows) { &path[1..] } else { &path })
                }
                Some("http" | "https") => {
                    return Err(Error::unsupported(format!(
                        "the remote JSON-LD context {reference} is not fetched: place a copy of the context next to the document and reference it relatively"
                    )));
                }
                scheme => {
                    return Err(Error::invalid(format!(
                        "unsupported JSON-LD context reference {reference} (scheme {})",
                        scheme.unwrap_or("none")
                    )));
                }
            }
        };
        let resolved = normalized(&path);
        if !resolved.starts_with(&self.root) {
            return Err(Error::invalid(format!(
                "the JSON-LD context {reference} is outside the source tree {} ({})",
                self.root.display(),
                resolved.display()
            )));
        }
        if !resolved.is_file() {
            return Err(Error::invalid(format!("the JSON-LD context {reference} is not found in the source tree: {}", resolved.display())));
        }
        let bytes = std::fs::read(&resolved)
            .map_err(|e| Error::invalid(format!("cannot read the JSON-LD context {reference} ({}): {e}", resolved.display())))?;
        document(&bytes)
    }
}

/// A JSON document: an array or an object.
fn document(bytes: &[u8]) -> Result<Json> {
    match json::parse(&json::decode(bytes))? {
        value @ (Json::Array(_) | Json::Object(_)) => Ok(value),
        _ => Err(Error::invalid("JSON: the top level element of a document must be an array or an object")),
    }
}

/// The stack the processor runs on. Its algorithms go down one call, and
/// more, for each level of the document; JSON nests as deep as it is written.
const STACK: usize = 1 << 30;

/// Parses a JSON-LD document - its bytes - that is at `source` and whose IRIs
/// are resolved against `base`, and hands each statement to `sink` in the
/// order the reference's processor states them.
pub fn parse(bytes: &[u8], base: &str, source: &Path, mut sink: impl FnMut(Statement) -> Result<()>) -> Result<()> {
    // On a thread of its own, for its stack: a document is in memory whole in any case, and so are its statements.
    let statements = std::thread::scope(|scope| {
        let processor =
            std::thread::Builder::new().name("json-ld".into()).stack_size(STACK).spawn_scoped(scope, || statements(bytes, base, source));
        match processor.map(|p| p.join()) {
            Ok(Ok(statements)) => statements,
            Ok(Err(_)) => Err(Error::invalid("JSON-LD: the processor failed")),
            Err(e) => Err(Error::Io(e)),
        }
    })?;
    statements.into_iter().try_for_each(&mut sink)
}

fn statements(bytes: &[u8], base: &str, source: &Path) -> Result<Vec<Statement>> {
    let document = document(bytes)?;
    let loader = SourceTree::of(source, base);
    let rt = Runtime { loader: &loader, context_cache: RefCell::new(HashMap::new()) };
    let base_uri = JavaUri::parse(base).ok_or_else(|| Error::invalid(format!("JSON-LD: the base <{base}> is not a URI")))?;
    let expanded = expand::expand_document(&rt, &document, Some(base_uri))?;
    // As Jena takes Titanium's quads: a blank node by its label; an IRI resolved, and left alone if it is none.
    let node = |name: &str| match name.strip_prefix("_:") {
        Some(label) => Term::Blank(label.into()),
        None => Term::Iri(resolve_lenient(base, &resolve_lenient(base, name)).into()),
    };
    let mut statements = Vec::new();
    nodemap::to_rdf(&expanded, |subject, predicate, object, graph| {
        let object = match object {
            nodemap::Value::Node(name) => node(name),
            nodemap::Value::Typed(lexical, datatype) => Term::Literal(Literal::typed(lexical, datatype)),
            nodemap::Value::Language(lexical, language) => {
                super::rdfxml::language_literal(lexical, language, None).map_err(Error::invalid)?
            }
        };
        statements.push(Statement { subject: node(subject), predicate: node(predicate), object, graph: graph.map(&node) });
        Ok(())
    })?;
    Ok(statements)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The quads of a document, as N-Quads lines.
    fn quads(document: &str) -> Result<Vec<String>> {
        quads_at(document, "http://base/dir/doc.jsonld")
    }

    fn quads_at(document: &str, base: &str) -> Result<Vec<String>> {
        let mut out = Vec::new();
        parse(document.as_bytes(), base, Path::new("doc.jsonld"), |st| {
            out.push(match st.graph {
                Some(graph) => format!("{} {} {} {graph} .", st.subject, st.predicate, st.object),
                None => format!("{} {} {} .", st.subject, st.predicate, st.object),
            });
            Ok(())
        })?;
        Ok(out)
    }

    const X: &str = "http://www.w3.org/2001/XMLSchema#";
    const R: &str = "http://www.w3.org/1999/02/22-rdf-syntax-ns#";

    #[test]
    fn terms_types_values_and_lists() {
        assert_eq!(
            quads(
                r#"{
                  "@context": {
                    "ex": "http://ex/", "name": "ex:name", "knows": {"@id": "ex:knows", "@type": "@id"},
                    "age": {"@id": "ex:age", "@type": "http://www.w3.org/2001/XMLSchema#int"},
                    "tags": {"@id": "ex:tags", "@container": "@list"}, "label": {"@id": "ex:label", "@container": "@language"},
                    "Person": "ex:Person"
                  },
                  "@id": "me", "@type": "Person", "name": "Ann", "age": 7, "knows": ["other", {"name": {"@value": "Bob", "@language": "EN"}}],
                  "tags": ["a", 1, 2.5, true], "label": {"en": "one", "de": ["eins", "Eins"]}, "undefined": "dropped",
                  "ex:json": {"@type": "@json", "@value": {"b": 1.0, "a": null}}
                }"#
            )
            .unwrap(),
            [
                "_:Bb0 <http://ex/name> \"Bob\"@en .".to_owned(),
                format!("<http://base/dir/me> <{R}type> <http://ex/Person> ."),
                format!("<http://base/dir/me> <http://ex/age> \"7\"^^<{X}int> ."),
                format!("<http://base/dir/me> <http://ex/json> \"{{\\\"a\\\":null,\\\"b\\\":1}}\"^^<{R}JSON> ."),
                "<http://base/dir/me> <http://ex/knows> <http://base/dir/other> .".to_owned(),
                "<http://base/dir/me> <http://ex/knows> _:Bb0 .".to_owned(),
                "<http://base/dir/me> <http://ex/label> \"one\"@en .".to_owned(),
                "<http://base/dir/me> <http://ex/label> \"eins\"@de .".to_owned(),
                "<http://base/dir/me> <http://ex/label> \"Eins\"@de .".to_owned(),
                "<http://base/dir/me> <http://ex/name> \"Ann\" .".to_owned(),
                // A list is stated where its property is: its cells are no nodes of the map.
                "<http://base/dir/me> <http://ex/tags> _:Bb1 .".to_owned(),
                format!("_:Bb1 <{R}first> \"a\" ."),
                format!("_:Bb1 <{R}rest> _:Bb2 ."),
                format!("_:Bb2 <{R}first> \"1\"^^<{X}integer> ."),
                format!("_:Bb2 <{R}rest> _:Bb3 ."),
                format!("_:Bb3 <{R}first> \"2.5E0\"^^<{X}double> ."),
                format!("_:Bb3 <{R}rest> _:Bb4 ."),
                format!("_:Bb4 <{R}first> \"true\"^^<{X}boolean> ."),
                format!("_:Bb4 <{R}rest> <{R}nil> ."),
            ]
        );
    }

    #[test]
    fn graphs_reverse_and_what_java_makes_of_iris() {
        assert_eq!(
            quads(
                r#"{
                  "@context": {"@vocab": "http://ex/", "child": {"@reverse": "parent"}},
                  "@id": "http://ex/g",
                  "@graph": [
                    {"@id": "http://ex/a", "child": {"@id": "http://ex/b"}, "p": {"@id": "a%20b"}, "q": {"@id": "caf%C3%A9"}, "r": {"@id": "x y"}}
                  ]
                }"#
            )
            .unwrap(),
            [
                // The reverse property; then: an escape resolved away is a space, and no IRI, and no triple;
                // one that spells a letter is the letter; a reference that is no URI is the base.
                "<http://ex/a> <http://ex/q> <http://base/dir/caf\u{e9}> <http://ex/g> .",
                "<http://ex/a> <http://ex/r> <http://base/dir/doc.jsonld> <http://ex/g> .",
                "<http://ex/b> <http://ex/parent> <http://ex/a> <http://ex/g> .",
            ]
        );
    }

    #[test]
    fn as_deep_as_it_is_written() {
        // The reference's processor runs out of stack somewhere between 1,100 and 5,000 levels; this one has a bound, and room up to it.
        let deep = format!("{}{}{}", "[".repeat(19_000), r#"{"@id":"http://ex/s","http://ex/p":1}"#, "]".repeat(19_000));
        assert_eq!(quads(&deep).unwrap(), [format!("<http://ex/s> <http://ex/p> \"1\"^^<{X}integer> .")]);
        let deeper = format!("{}1{}", "[".repeat(20_001), "]".repeat(20_001));
        assert!(quads(&deeper).expect_err("too deep").to_string().contains("nested deeper"));
    }

    #[test]
    fn what_is_refused() {
        for (document, why) in [
            ("\"scalar\"", "top level element"),
            ("", "nothing to read"),
            (r#"{"@context": "http://example.org/remote.jsonld", "a": 1}"#, "is not fetched"),
            (r#"{"@context": "elsewhere.jsonld", "a": 1}"#, "is not fetched"),
            (r#"{"@context": {"@vocab": "http://ex/"}, "@id": 5}"#, "invalid @id value"),
            (r#"{"@context": {"@version": 1.0}}"#, "invalid @version value"),
            (r#"{"@context": {"a": "b c"}}"#, "invalid IRI mapping"),
            (r#"{"@context": {"@type": "http://ex/t"}}"#, "keyword redefinition"),
            (r#"{"http://ex/p": {"@value": {"a": 1}}}"#, "invalid value object value"),
            (r#"{"http://ex/p": {"@list": [1], "http://ex/q": 2}}"#, "invalid set or list object"),
        ] {
            let message = quads(document).expect_err(document).to_string();
            assert!(message.contains(why), "{document}: {message}");
        }
        // Against the sentinel base a relative context is a file next to the document - or above it, and refused.
        let sentinel = crate::iri::sentinel_base();
        for (document, why) in [
            (r#"{"@context": "missing.jsonld", "a": 1}"#, "is not found in the source tree"),
            (r#"{"@context": "../above.jsonld", "a": 1}"#, "is outside the source tree"),
            (r#"{"@context": "ctx.jsonld?v=1", "a": 1}"#, "no query or fragment"),
        ] {
            let message = quads_at(document, &sentinel).expect_err(document).to_string();
            assert!(message.contains(why), "{document}: {message}");
        }
    }
}
