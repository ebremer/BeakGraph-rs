//! RDF/XML (RDF 1.2), read as the reference reads it.
//!
//! The reference parses RDF/XML with Jena's "RRX" SAX parser, and this is
//! that parser's state machine, function by function, on the events of
//! [`super::xml`]. Following it rather than the specification's grammar is
//! what makes a store built here the reference's: the triples of a document
//! leave in the same order - which is the order blank nodes are numbered in -
//! and where that parser differs from the specification, so does this:
//!
//! * a property attribute written after `rdf:type` on the same element is
//!   dropped (the loop over them returns at `rdf:type`);
//! * `its:dir`, once met, holds for the rest of the document: it is not
//!   scoped to its element;
//! * an `rdf:parseType` it does not know is an error, not a literal;
//!   `Plain` is known, and means no parse type;
//! * `rdf:parseType="Resource"` counts its `rdf:li` on with the enclosing
//!   node's;
//! * white space in an element that must be empty is an error;
//! * the attributes `about`, `ID`, `resource`, `parseType` and `type`
//!   without a prefix are property attributes, whose property is the bare
//!   name, a relative IRI;
//! * an `rdf:datatype` is taken as it is written, not resolved against the base;
//! * IRIs made of a namespace and a name, and `rdf:annotation`'s, are resolved
//!   against the document's base, not the `xml:base` in scope, and leniently:
//!   one that is not an IRI is kept as written. `rdf:about`, `rdf:resource`,
//!   `rdf:ID` and `xml:base` are resolved in scope, and one that is not an IRI -
//!   a space is enough - gives the document up.
//!
//! What Jena only warns of is passed over in silence.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;

use super::format_language_tag;
use super::ntriples::Statement;
use super::xml::{self, Attribute, Event, Reader, XML_NS};
use crate::iri::{resolve_checked, resolve_lenient};
use crate::order::utf16;
use crate::term::{Direction, Literal, RDF, Term};
use crate::{Error, Result};

/// The Internationalization Tag Set: `its:dir` gives literals a base direction.
const ITS_NS: &str = "http://www.w3.org/2005/11/its";

/// rdf:RDF | rdf:ID | rdf:about | rdf:parseType | rdf:resource | rdf:nodeID | rdf:datatype
/// | rdf:version | rdf:annotation | rdf:annotationNodeID
const CORE_SYNTAX_TERMS: [&str; 10] =
    ["RDF", "ID", "about", "parseType", "resource", "nodeID", "datatype", "version", "annotation", "annotationNodeID"];
/// rdf:aboutEach | rdf:aboutEachPrefix | rdf:bagID
const OLD_TERMS: [&str; 3] = ["aboutEach", "aboutEachPrefix", "bagID"];
/// The names an attribute without a prefix may have where a property attribute is expected.
const UNQUALIFIED: [&str; 5] = ["about", "ID", "resource", "parseType", "type"];
/// What Jena's test for "an attribute of the syntax" names; it asks for them
/// in the XML namespace, where none of them is.
const SYNTAX_ATTRIBUTES: [&str; 9] =
    ["RDF", "about", "nodeID", "ID", "parseType", "datatype", "resource", "annotation", "annotationNodeID"];

/// Java's `Character.isWhitespace`, which is what Jena asks of text between elements.
fn java_whitespace(c: char) -> bool {
    matches!(c,
        '\u{9}'..='\u{D}' | '\u{1C}'..='\u{20}' | '\u{1680}' | '\u{2000}'..='\u{2006}' | '\u{2008}'..='\u{200A}'
        | '\u{2028}' | '\u{2029}' | '\u{205F}' | '\u{3000}')
}

fn blank_string(s: &str) -> bool {
    s.chars().all(java_whitespace)
}

/// A language tag as Jena's `LangTagX.formatLanguageTag` gives it: an error
/// when it is nothing but white space - `xml:lang` may hold anything.
fn jena_language(tag: &str) -> std::result::Result<String, String> {
    if !tag.is_empty() && blank_string(tag) {
        return Err("Language tag string is all white space".into());
    }
    Ok(format_language_tag(tag))
}

/// A language-tagged literal as Jena's `NodeFactory` makes one of a tag that
/// may be anything: `xml:lang` is not held to a grammar. `--` in the tag
/// starts a base direction there too.
pub(super) fn language_literal(lexical: &str, tag: &str, direction: Option<Direction>) -> std::result::Result<Term, String> {
    if direction.is_none() {
        if let Some((language, written)) = tag.split_once("--") {
            let direction = match written {
                "" => return Err("Empty base direction after '--'".into()),
                "ltr" => Direction::Ltr,
                "rtl" => Direction::Rtl,
                "LTR" | "RTL" => return Err(format!("Base direction must be lowercase: got: {written}")),
                _ => return Err("Base direction must be 'ltr' or 'rtl'".into()),
            };
            if language.is_empty() {
                return Err("The language must be given for a language direction literal".into());
            }
            return Ok(Term::Literal(Literal::lang(lexical, jena_language(language)?, Some(direction))));
        }
    }
    Ok(Term::Literal(Literal::lang(lexical, jena_language(tag)?, direction)))
}

fn attribute<'x>(attributes: &'x [Attribute], uri: &str, local: &str) -> Option<&'x str> {
    attributes.iter().find(|a| a.uri == uri && a.local == local).map(|a| a.value.as_str())
}

/// What the parser expects next, and how an end tag is to be taken.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Mode {
    /// The document element: `rdf:RDF`, or one node element.
    Top,
    /// A node element.
    NodeElement,
    /// A property element, or the end of the node element.
    PropertyElement,
    /// Nothing: the property element said all it has to say in its attributes.
    EmptyElement,
    /// The text of a literal - or, if a start tag comes first, a node element after all.
    ObjectLex,
    /// The node `rdf:parseType="Resource"` implies.
    ObjectParseTypeResource,
    /// The one triple of `rdf:parseType="Triple"`.
    ObjectParseTypeTriple,
    /// The XML of `rdf:parseType="Literal"`.
    ObjectParseTypeLiteral,
    /// The items of `rdf:parseType="Collection"`.
    ObjectParseTypeCollection,
    /// The one node element inside a property element has been read.
    ObjectNode,
}

/// The `rdf:parseType` of a property element.
enum ParseType {
    Literal,
    Collection,
    Resource,
    Triple,
    Plain,
}

/// What an element's end gives back.
struct Frame {
    base: Rc<str>,
    language: Rc<str>,
    subject: Option<Term>,
    property: Option<Term>,
    counter: Option<Rc<Cell<u64>>>,
    collection: Option<Rc<RefCell<Option<Term>>>>,
    mode: Mode,
}

struct Parser<'a, F> {
    reader: Reader<'a>,
    /// The base the document was opened with: what a lenient IRI is resolved against.
    document_base: String,
    /// The base in scope.
    base: Rc<str>,
    /// `xml:lang` in scope; empty for none.
    language: Rc<str>,
    /// The last `its:dir` met.
    direction: Option<Direction>,
    subject: Option<Term>,
    property: Option<Term>,
    /// The next `rdf:li` of the node element in scope.
    counter: Option<Rc<Cell<u64>>>,
    /// The last cell of the collection in scope.
    collection: Option<Rc<RefCell<Option<Term>>>>,
    mode: Mode,
    frames: Vec<Frame>,
    has_rdf: bool,
    /// `rdf:datatype` of the property element whose text is being gathered.
    datatype: Option<String>,
    /// The text of a literal, or the XML of one.
    text: String,
    element_depth: usize,
    triple_term_depth: usize,
    triple_term: Option<(Term, Term, Term)>,
    /// The depth of the property element whose XML literal is being gathered.
    literal_start: Option<usize>,
    /// `rdf:ID` on a property element: the next triple is reified, the old way.
    reification: Option<Term>,
    /// `rdf:annotation` or `rdf:annotationNodeID`: the next triple gets this reifier.
    annotation: Option<Term>,
    /// Namespace declarations written so far in the XML literal being gathered, by attribute name.
    namespaces: HashMap<String, String>,
    namespace_stack: Vec<HashMap<String, String>>,
    blanks: u64,
    sink: F,
}

impl<F: FnMut(Statement) -> Result<()>> Parser<'_, F> {
    fn error(&self, what: impl std::fmt::Display) -> Error {
        Error::invalid(format!("line {}: {what}", self.reader.line()))
    }

    // --- terms ---------------------------------------------------------------

    /// A blank node the document does not name.
    fn fresh(&mut self) -> Term {
        self.blanks += 1;
        // U+0000 is in no XML document, so in no label one writes.
        Term::Blank(format!("\u{0}{}", self.blanks).into())
    }

    /// An IRI where Jena is lenient: `<_:label>` is a blank node; anything
    /// else is resolved against the document's base if it is an IRI at all.
    fn iri(&self, iri: &str) -> Term {
        match iri.strip_prefix("_:") {
            Some(label) => Term::Blank(label.into()),
            None => Term::Iri(resolve_lenient(&self.document_base, iri).into()),
        }
    }

    /// An IRI where Jena is not: resolved against the base in scope, and an error if it is no IRI.
    fn resolved(&self, iri: &str) -> Result<Term> {
        if iri.starts_with("_:") {
            return Ok(self.iri(iri));
        }
        resolve_checked(&self.base, iri).map(|iri| Term::Iri(iri.into())).map_err(|why| self.error(why))
    }

    fn rdf(name: &str) -> Term {
        Term::Iri(format!("{RDF}{name}").into())
    }

    /// The IRI of an element's name.
    fn name_iri(&self, uri: &str, local: &str, what: &str) -> Result<Term> {
        if blank_string(uri) {
            return Err(self.error(format!("Unqualified {what} not allowed: <{local}>")));
        }
        Ok(self.iri(&format!("{uri}{local}")))
    }

    /// A literal in the language, and with the direction, in scope.
    fn literal(&self, lexical: &str) -> Result<Term> {
        if self.language.is_empty() {
            return Ok(Term::Literal(Literal::simple(lexical)));
        }
        language_literal(lexical, &self.language, self.direction).map_err(|why| self.error(why))
    }

    // --- output --------------------------------------------------------------

    fn output(&mut self, subject: Term, predicate: Term, object: Term) -> Result<()> {
        if self.triple_term_depth > 0 {
            if self.triple_term.is_some() {
                return Err(self.error("Only one triple allowed in parseType=\"Triple\""));
            }
            self.triple_term = Some((subject, predicate, object));
            return Ok(());
        }
        (self.sink)(Statement { subject, predicate, object, graph: None })
    }

    /// States a triple, and what an `rdf:annotation` or an `rdf:ID` waiting for it says of it.
    fn emit(&mut self, subject: &Term, predicate: &Term, object: Term) -> Result<()> {
        self.output(subject.clone(), predicate.clone(), object.clone())?;
        if let Some(reifier) = self.annotation.take() {
            if self.triple_term_depth > 0 {
                return Err(self.error("Annotation inside parseType=\"Triple\" generates multiple triples"));
            }
            self.output(reifier, Self::rdf("reifies"), Term::triple(subject.clone(), predicate.clone(), object.clone()))?;
        }
        if let Some(statement) = self.reification.take() {
            if self.triple_term_depth > 0 {
                return Err(self.error("Reification with rdf:ID inside parseType=\"Triple\" generates multiple triples"));
            }
            self.output(statement.clone(), Self::rdf("type"), Self::rdf("Statement"))?;
            self.output(statement.clone(), Self::rdf("subject"), subject.clone())?;
            self.output(statement.clone(), Self::rdf("predicate"), predicate.clone())?;
            self.output(statement, Self::rdf("object"), object)?;
        }
        Ok(())
    }

    /// States a triple of the subject and the property in scope.
    fn emit_here(&mut self, object: Term) -> Result<()> {
        match (self.subject.clone(), self.property.clone()) {
            (Some(subject), Some(property)) => self.emit(&subject, &property, object),
            _ => Err(self.error("a triple without a subject or without a property")),
        }
    }

    // --- frames --------------------------------------------------------------

    fn push_frame(&mut self, mode: Mode) {
        self.frames.push(Frame {
            base: self.base.clone(),
            language: self.language.clone(),
            subject: self.subject.clone(),
            property: self.property.clone(),
            counter: self.counter.clone(),
            collection: self.collection.clone(),
            mode,
        });
    }

    fn pop_frame(&mut self) -> Result<()> {
        let Some(frame) = self.frames.pop() else {
            return Err(self.error("an end tag without a start tag"));
        };
        self.base = frame.base;
        self.language = frame.language;
        self.subject = frame.subject;
        self.property = frame.property;
        self.counter = frame.counter;
        self.collection = frame.collection;
        self.mode = frame.mode;
        // The frame of the node `rdf:parseType="Resource"` implies has no end tag of its own.
        if self.mode == Mode::ObjectParseTypeResource {
            self.pop_frame()?;
        }
        Ok(())
    }

    // --- elements ------------------------------------------------------------

    fn start_element(&mut self, uri: &str, local: &str, qname: &str, attributes: &[Attribute]) -> Result<()> {
        if self.literal_start.is_some() {
            self.literal_start_element(uri, qname, attributes);
            return Ok(());
        }
        match self.mode {
            Mode::ObjectLex => {
                // A start tag where text was gathered: the object is a node element after all.
                if !blank_string(&self.text) {
                    return Err(self.error("XML content before nested element"));
                }
                self.text.clear();
                self.push_frame(Mode::ObjectNode);
                self.element_attributes(attributes)?;
            }
            Mode::ObjectNode => {
                return Err(self.error(format!("Start tag after inner node element (only one node element permitted): got {qname}")));
            }
            Mode::EmptyElement => return Err(self.error(format!("Start tag when not expecting XML content: got {qname}"))),
            mode => {
                self.push_frame(mode);
                self.element_attributes(attributes)?;
            }
        }
        match self.mode {
            Mode::Top => {
                if self.has_rdf {
                    return Err(self.error("Nested rdf:RDF"));
                }
                if self.element_depth != 0 {
                    return Err(self.error("rdf:RDF not at top level"));
                }
                self.has_rdf = true;
                self.mode = Mode::NodeElement;
                if uri == RDF && local == "RDF" {
                    self.root_attributes(qname, attributes)?;
                } else {
                    // The document element can be the one node element of the document.
                    self.start_node_element(uri, local, qname, attributes)?;
                }
            }
            Mode::NodeElement | Mode::ObjectNode => self.start_node_element(uri, local, qname, attributes)?,
            Mode::PropertyElement => self.start_property_element(uri, local, qname, attributes)?,
            Mode::ObjectLex => {
                let inner = self.subject_of(attributes)?;
                self.emit_here(inner.clone())?;
                self.start_node_element_with_subject(inner, uri, local, qname, attributes)?;
            }
            Mode::ObjectParseTypeLiteral => return Err(self.error("Unexpected parserMode ObjectParseTypeLiteral")),
            Mode::ObjectParseTypeCollection => self.start_collection_item(uri, local, qname, attributes)?,
            Mode::ObjectParseTypeTriple | Mode::ObjectParseTypeResource | Mode::EmptyElement => {}
        }
        self.element_depth += 1;
        Ok(())
    }

    fn end_element(&mut self, uri: &str, local: &str, qname: &str) -> Result<()> {
        if uri == RDF && local == "RDF" && self.literal_start.is_none() {
            self.mode = Mode::Top;
            return Ok(());
        }
        if let Some(start) = self.literal_start {
            if self.element_depth - 1 > start {
                self.literal_end_element(qname);
                return Ok(());
            }
            self.literal_start = None;
        }
        match self.mode {
            Mode::NodeElement | Mode::ObjectNode | Mode::PropertyElement | Mode::EmptyElement => {}
            Mode::ObjectLex => {
                let object = match &self.datatype {
                    Some(datatype) => Term::Literal(Literal::typed(self.text.as_str(), datatype.as_str())),
                    None => self.literal(&self.text)?,
                };
                self.emit_here(object)?;
                self.text.clear();
            }
            Mode::ObjectParseTypeLiteral => {
                let object = Term::Literal(Literal::typed(self.text.as_str(), format!("{RDF}XMLLiteral")));
                self.emit_here(object)?;
                self.namespaces.clear();
                self.namespace_stack.clear();
                self.text.clear();
            }
            Mode::ObjectParseTypeCollection => {
                let last = self.collection.as_ref().and_then(|cell| cell.borrow().clone());
                match last {
                    Some(last) => self.emit(&last, &Self::rdf("rest"), Self::rdf("nil"))?,
                    None => self.emit_here(Self::rdf("nil"))?,
                }
            }
            mode => return Err(self.error(format!("Inconsistent parserMode:{mode:?}"))),
        }
        self.pop_frame()?;
        if self.mode == Mode::ObjectParseTypeTriple {
            self.end_triple_term()?;
        }
        self.element_depth = self.element_depth.saturating_sub(1);
        Ok(())
    }

    /// `xml:base`, `xml:lang` and `its:dir` of an element.
    fn element_attributes(&mut self, attributes: &[Attribute]) -> Result<()> {
        let base = match attribute(attributes, XML_NS, "base") {
            Some(base) => Some(resolve_checked(&self.base, base).map_err(|why| self.error(why))?),
            None => None,
        };
        let direction = match attribute(attributes, ITS_NS, "dir") {
            None | Some("") => None,
            Some("ltr") => Some(Direction::Ltr),
            Some("rtl") => Some(Direction::Rtl),
            Some(other) => return Err(self.error(format!("bad value for its:dir: '{other}'"))),
        };
        if let Some(base) = base {
            self.base = base.into();
        }
        if let Some(language) = attribute(attributes, XML_NS, "lang") {
            self.language = language.into();
        }
        if direction.is_some() {
            self.direction = direction;
        }
        Ok(())
    }

    /// The attributes `rdf:RDF` may have.
    fn root_attributes(&self, qname: &str, attributes: &[Attribute]) -> Result<()> {
        for a in attributes {
            if self.recognized(a) {
                continue;
            }
            if a.uri != RDF {
                return Err(self.error(format!("Illegal attribute on {qname}: '{}'", a.qname)));
            }
            if a.local != "version" {
                return Err(self.error(format!("Illegal RDF attribute on {qname}: '{}'", a.qname)));
            }
        }
        Ok(())
    }

    /// `xml:base`, `xml:lang`, `xml:space`, `its:dir`, `its:version`.
    fn recognized(&self, a: &Attribute) -> bool {
        (a.uri == ITS_NS && matches!(a.local.as_str(), "dir" | "version"))
            || (a.uri == XML_NS && matches!(a.local.as_str(), "base" | "lang" | "space"))
    }

    fn start_node_element(&mut self, uri: &str, local: &str, qname: &str, attributes: &[Attribute]) -> Result<()> {
        if attribute(attributes, RDF, "resource").is_some() {
            return Err(self.error(format!("rdf:resource not allowed as attribute here: {qname}")));
        }
        let subject = self.subject_of(attributes)?;
        self.start_node_element_with_subject(subject, uri, local, qname, attributes)
    }

    fn start_node_element_with_subject(
        &mut self,
        subject: Term,
        uri: &str,
        local: &str,
        qname: &str,
        attributes: &[Attribute],
    ) -> Result<()> {
        self.subject = Some(subject.clone());
        self.counter = Some(Rc::new(Cell::new(1)));
        // nodeElementURIs: anyURI - ( coreSyntaxTerms | rdf:li | oldTerms )
        if uri == RDF && (CORE_SYNTAX_TERMS.contains(&local) || local == "li" || OLD_TERMS.contains(&local)) {
            return Err(self.error(format!("Not allowed as a node element tag: '{qname}'")));
        }
        if !(uri == RDF && local == "Description") {
            let class = self.name_iri(uri, local, "typed node element")?;
            self.emit(&subject, &Self::rdf("type"), class)?;
        }
        let properties = self.property_attributes(attributes)?;
        self.output_property_attributes(&subject, &properties, attributes)?;
        self.mode = Mode::PropertyElement;
        Ok(())
    }

    /// The subject of a node element: `rdf:about`, `rdf:ID`, `rdf:nodeID`, or a blank node of its own.
    fn subject_of(&mut self, attributes: &[Attribute]) -> Result<Term> {
        let about = attribute(attributes, RDF, "about");
        let id = attribute(attributes, RDF, "ID");
        let node_id = attribute(attributes, RDF, "nodeID");
        match (about, id, node_id) {
            (Some(_), Some(_), Some(_)) => Err(self.error("All of rdf:about, rdf:nodeID and rdf:ID found. Must be only one.")),
            (Some(_), Some(_), None) => Err(self.error("Both rdf:about and rdf:ID found. Must be only one.")),
            (Some(_), None, Some(_)) => Err(self.error("Both rdf:about and rdf:NodeID found. Must be only one.")),
            (None, Some(_), Some(_)) => Err(self.error("Both rdf:NodeID rdf:ID found. Must be only one.")),
            (Some(about), None, None) => self.resolved(about),
            (None, Some(id), None) => self.resolved(&format!("#{id}")),
            (None, None, Some(label)) => Ok(Term::Blank(label.into())),
            (None, None, None) => Ok(self.fresh()),
        }
    }

    fn start_property_element(&mut self, uri: &str, local: &str, qname: &str, attributes: &[Attribute]) -> Result<()> {
        // propertyElementURIs: anyURI - ( coreSyntaxTerms | rdf:Description | oldTerms )
        if uri == RDF && (CORE_SYNTAX_TERMS.contains(&local) || local == "Description" || OLD_TERMS.contains(&local)) {
            return Err(self.error(format!("QName not allowed for property: {qname}")));
        }
        self.property = Some(if uri == RDF && local == "li" {
            let Some(counter) = self.counter.clone() else {
                return Err(self.error("rdf:li outside a node element"));
            };
            let n = counter.get();
            counter.set(n + 1);
            self.iri(&format!("{RDF}_{n}"))
        } else {
            self.name_iri(uri, local, "property element")?
        });
        let datatype = attribute(attributes, RDF, "datatype");
        self.datatype = datatype.map(str::to_owned);
        let resource = attribute(attributes, RDF, "resource");
        let node_id = attribute(attributes, RDF, "nodeID");
        let parse_type = attribute(attributes, RDF, "parseType");

        // rdf:annotation, rdf:annotationNodeID: the reifier of the triple this element states.
        match (attribute(attributes, RDF, "annotation"), attribute(attributes, RDF, "annotationNodeID")) {
            (Some(_), Some(_)) => return Err(self.error("One one of rdf:annotation and rdf;annotationNodeID allowed.")),
            (Some(reifier), None) => self.annotation = Some(self.iri(reifier)),
            (None, Some(label)) => self.annotation = Some(Term::Blank(label.into())),
            (None, None) => {}
        }
        // rdf:ID: the triple is reified.
        if let Some(id) = attribute(attributes, RDF, "ID") {
            self.reification = Some(self.resolved(&format!("#{id}"))?);
        }

        if datatype.is_some() {
            if parse_type.is_some() {
                return Err(self.error("rdf:datatype can not be used with rdf:parseType."));
            }
            if resource.is_some() {
                return Err(self.error("rdf:datatype can not be used with rdf:resource."));
            }
            if node_id.is_some() {
                return Err(self.error("rdf:datatype can not be used with rdf:nodeId."));
            }
        }
        if resource.is_some() && node_id.is_some() {
            return Err(self.error("Both rdf:resource and rdf:nodeId on a property element. Only one allowed"));
        }
        if resource.is_some() && parse_type.is_some() {
            return Err(self.error("Both rdf:resource and rdf:ParseType on a property element. Only one allowed"));
        }
        if node_id.is_some() && parse_type.is_some() {
            return Err(self.error("Both rdf:nodeId and rdf:ParseType on a property element. Only one allowed"));
        }
        let object = match (resource, node_id) {
            (Some(resource), _) => Some(self.resolved(resource)?),
            (None, Some(label)) => Some(Term::Blank(label.into())),
            (None, None) => None,
        };

        // Property attributes: the object is a node, and they are its properties.
        let properties = self.property_attributes(attributes)?;
        if !properties.is_empty() {
            if parse_type.is_some() {
                return Err(self.error(format!(
                    "The attribute rdf:parseType is not permitted with property attributes on a property element: {qname}"
                )));
            }
            let object = match object {
                Some(object) => object,
                None => self.fresh(),
            };
            // The triple first: it is the one an rdf:ID or an rdf:annotation is about.
            self.emit_here(object.clone())?;
            self.output_property_attributes(&object, &properties, attributes)?;
            self.mode = Mode::EmptyElement;
            return Ok(());
        }
        if let Some(object) = object {
            self.emit_here(object)?;
            self.mode = Mode::EmptyElement;
            return Ok(());
        }

        match self.parse_type(parse_type)? {
            ParseType::Plain => {
                self.mode = Mode::ObjectLex;
                self.text.clear();
            }
            ParseType::Resource => {
                let node = self.fresh();
                self.emit_here(node.clone())?;
                self.property = None;
                self.subject = Some(node);
                // No element starts or ends this node: its frame is pushed here, and popped with the property element's.
                self.push_frame(Mode::ObjectParseTypeResource);
                self.mode = Mode::PropertyElement;
            }
            ParseType::Triple => {
                // The frame keeps the subject and the property the triple term is the object of.
                self.push_frame(Mode::ObjectParseTypeTriple);
                self.subject = None;
                self.property = None;
                self.mode = Mode::NodeElement;
                self.triple_term_depth += 1;
            }
            ParseType::Literal => {
                self.mode = Mode::ObjectParseTypeLiteral;
                self.literal_start = Some(self.element_depth);
                self.text.clear();
            }
            ParseType::Collection => {
                self.mode = Mode::ObjectParseTypeCollection;
                self.collection = Some(Rc::new(RefCell::new(None)));
            }
        }
        Ok(())
    }

    fn parse_type(&self, written: Option<&str>) -> Result<ParseType> {
        Ok(match written {
            None | Some("Plain") => ParseType::Plain,
            // "literal" and "triple" are met in the wild; "Statements" is CIM's.
            Some("Literal" | "literal" | "Statements") => ParseType::Literal,
            Some("Collection") => ParseType::Collection,
            Some("Resource") => ParseType::Resource,
            Some("Triple" | "triple") => ParseType::Triple,
            Some(other) => return Err(self.error(format!("Not a legal value for rdf:parseType: '{other}'"))),
        })
    }

    fn end_triple_term(&mut self) -> Result<()> {
        if self.triple_term_depth == 0 {
            return Err(self.error("Inconsistent parserMode:ObjectParseTypeTriple"));
        }
        let Some((subject, predicate, object)) = self.triple_term.take() else {
            return Err(self.error("No triple for parse type \"Triple\""));
        };
        self.triple_term_depth -= 1;
        self.emit_here(Term::triple(subject, predicate, object))?;
        // The frame of the property element itself.
        self.pop_frame()
    }

    fn start_collection_item(&mut self, uri: &str, local: &str, qname: &str, attributes: &[Attribute]) -> Result<()> {
        let Some(cell) = self.collection.clone() else {
            return Err(self.error("a collection item outside a collection"));
        };
        let previous = cell.borrow().clone();
        let this = self.fresh();
        match previous {
            // The first cell is what the property points at; a later one, what the one before it does.
            None => self.emit_here(this.clone())?,
            Some(previous) => self.emit(&previous, &Self::rdf("rest"), this.clone())?,
        }
        *cell.borrow_mut() = Some(this.clone());
        let item = self.subject_of(attributes)?;
        self.emit(&this, &Self::rdf("first"), item.clone())?;
        self.start_node_element_with_subject(item, uri, local, qname, attributes)
    }

    // --- property attributes -------------------------------------------------

    /// The attributes that are property attributes, by their place in `attributes`.
    fn property_attributes(&self, attributes: &[Attribute]) -> Result<Vec<usize>> {
        let mut properties = Vec::new();
        for (i, a) in attributes.iter().enumerate() {
            if self.property_attribute(a)? {
                properties.push(i);
            }
        }
        Ok(properties)
    }

    fn property_attribute(&self, a: &Attribute) -> Result<bool> {
        let local = a.local.as_str();
        if a.uri == XML_NS && SYNTAX_ATTRIBUTES.contains(&local) {
            return Ok(false);
        }
        if a.uri == RDF && CORE_SYNTAX_TERMS.contains(&local) {
            return Ok(false);
        }
        // propertyAttributeURIs: anyURI - ( coreSyntaxTerms | rdf:Description | rdf:li | oldTerms )
        if a.uri == RDF && (local == "Description" || local == "li" || OLD_TERMS.contains(&local)) {
            return Err(self.error(format!("Not allowed as a property attribute '{}'", a.qname)));
        }
        if self.recognized(a) {
            return Ok(false);
        }
        // Any other attribute of the XML namespace is passed over.
        if a.uri == XML_NS {
            return Ok(false);
        }
        if blank_string(&a.uri) {
            if UNQUALIFIED.contains(&local) {
                return Ok(true);
            }
            // "xml", in any case, at the start of a name without a prefix: reserved, and passed over.
            if local.len() >= 3 && local.is_char_boundary(3) && local[..3].eq_ignore_ascii_case("xml") {
                return Ok(false);
            }
            return Err(self.error(format!("Non-namespaced attribute not allowed as a property attribute: '{local}'")));
        }
        Ok(true)
    }

    fn output_property_attributes(&mut self, subject: &Term, properties: &[usize], attributes: &[Attribute]) -> Result<()> {
        for &i in properties {
            let a = &attributes[i];
            if a.uri == RDF && a.local == "type" {
                let class = self.resolved(&a.value)?;
                self.emit(subject, &Self::rdf("type"), class)?;
                // Jena returns here: the property attributes written after rdf:type are not stated.
                return Ok(());
            }
            let property = self.iri(&format!("{}{}", a.uri, a.local));
            let object = self.literal(&a.value)?;
            self.emit(subject, &property, object)?;
        }
        Ok(())
    }

    // --- text ----------------------------------------------------------------

    fn characters(&mut self, text: &str) -> Result<()> {
        if self.literal_start.is_some() {
            for c in text.chars() {
                match c {
                    '&' => self.text.push_str("&amp;"),
                    '<' => self.text.push_str("&lt;"),
                    '>' => self.text.push_str("&gt;"),
                    c => self.text.push(c),
                }
            }
            return Ok(());
        }
        let shown = |text: &str| {
            let from = text.trim_start_matches(java_whitespace);
            let mut shown: String = from.chars().take(10).collect();
            if from.chars().count() > 10 {
                shown.push_str("...");
            }
            shown.escape_default().to_string()
        };
        match self.mode {
            Mode::ObjectLex => self.text.push_str(text),
            Mode::ObjectParseTypeLiteral => {}
            Mode::EmptyElement => {
                if blank_string(text) {
                    return Err(self.error("Expected empty element after"));
                }
                return Err(self.error(format!("Expected empty element. Got:'{}'", shown(text))));
            }
            Mode::Top => {
                if !blank_string(text) {
                    return Err(self.error(format!("Non-whitespace text content outside element tags: '{}'", shown(text))));
                }
            }
            _ => {
                if !blank_string(text) {
                    return Err(self.error(format!("Non-whitespace text content between element tags: '{}'", shown(text))));
                }
            }
        }
        Ok(())
    }

    // --- rdf:parseType="Literal" ---------------------------------------------

    /// Notes the namespace of a name of the XML literal, to be declared on
    /// this element unless an element around it declared the same.
    fn literal_namespace(&mut self, declared: &mut Vec<(String, String)>, uri: &str, qname: &str) {
        let name = match qname.find(':') {
            Some(colon) if colon >= 1 => format!("xmlns:{}", &qname[..colon]),
            _ => "xmlns".to_owned(),
        };
        if self.namespaces.get(&name).map(String::as_str) != Some(uri) {
            self.namespaces.insert(name.clone(), uri.to_owned());
            declared.retain(|(existing, _)| *existing != name);
            declared.push((name, uri.to_owned()));
        }
    }

    fn literal_start_element(&mut self, uri: &str, qname: &str, attributes: &[Attribute]) {
        self.element_depth += 1;
        self.namespace_stack.push(self.namespaces.clone());
        let mut declared = Vec::new();
        self.text.push('<');
        self.text.push_str(qname);
        self.literal_namespace(&mut declared, uri, qname);
        for a in attributes.iter().filter(|a| !a.uri.is_empty()) {
            self.literal_namespace(&mut declared, &a.uri, &a.qname);
        }
        // Declarations, then attributes, each in the order of their names - Java's, of UTF-16 code units.
        declared.sort_by(|a, b| utf16::cmp(&a.0, &b.0));
        for (name, uri) in &declared {
            // The default namespace taken away again is not written.
            if !uri.is_empty() {
                self.text.push_str(&format!(" {name}=\"{uri}\""));
            }
        }
        let mut sorted: Vec<&Attribute> = attributes.iter().collect();
        sorted.sort_by(|a, b| utf16::cmp(&a.qname, &b.qname));
        for a in sorted {
            self.text.push(' ');
            self.text.push_str(&a.qname);
            self.text.push_str("=\"");
            for c in a.value.chars() {
                match c {
                    '&' => self.text.push_str("&amp;"),
                    '<' => self.text.push_str("&lt;"),
                    '"' => self.text.push_str("&quot;"),
                    c => self.text.push(c),
                }
            }
            self.text.push('"');
        }
        self.text.push('>');
    }

    fn literal_end_element(&mut self, qname: &str) {
        self.text.push_str("</");
        self.text.push_str(qname);
        self.text.push('>');
        self.namespaces = self.namespace_stack.pop().unwrap_or_default();
        self.element_depth = self.element_depth.saturating_sub(1);
    }
}

/// Parses an RDF/XML document - its bytes, in the encoding it declares -
/// whose IRIs are resolved against `base`, and hands each triple to `sink` in
/// the order the reference's parser states them.
pub fn parse(bytes: &[u8], base: &str, sink: impl FnMut(Statement) -> Result<()>) -> Result<()> {
    let text = xml::decode(bytes)?;
    parse_with(Reader::new(&text)?, base, sink)
}

/// [`parse`] over the bytes `reader` gives, read as the parser goes: the
/// document is never held whole.
pub fn parse_reader(reader: impl std::io::Read, base: &str, sink: impl FnMut(Statement) -> Result<()>) -> Result<()> {
    parse_with(Reader::from_reader(reader)?, base, sink)
}

fn parse_with(reader: Reader<'_>, base: &str, sink: impl FnMut(Statement) -> Result<()>) -> Result<()> {
    let mut parser = Parser {
        reader,
        document_base: base.to_owned(),
        base: base.into(),
        language: "".into(),
        direction: None,
        subject: None,
        property: None,
        counter: None,
        collection: None,
        mode: Mode::Top,
        frames: Vec::new(),
        has_rdf: false,
        datatype: None,
        text: String::new(),
        element_depth: 0,
        triple_term_depth: 0,
        triple_term: None,
        literal_start: None,
        reification: None,
        annotation: None,
        namespaces: HashMap::new(),
        namespace_stack: Vec::new(),
        blanks: 0,
        sink,
    };
    loop {
        match parser.reader.next()? {
            Event::Start { uri, local, qname, attributes } => parser.start_element(&uri, &local, &qname, &attributes)?,
            Event::End { uri, local, qname } => parser.end_element(&uri, &local, &qname)?,
            Event::Text(text) => parser.characters(&text)?,
            Event::Comment(comment) => {
                if parser.literal_start.is_some() {
                    parser.text.push_str(&format!("<!--{comment}-->"));
                }
            }
            Event::Pi { target, data } => {
                if parser.literal_start.is_some() {
                    parser.text.push_str(&format!("<?{target} {data}?>"));
                }
            }
            Event::Eof => return Ok(()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const HEAD: &str =
        r#"<rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#" xmlns:ex="http://ex/" xml:base="http://base/dir/doc">"#;

    /// The triples of the document `body` inside `rdf:RDF`, as N-Triples lines; blank nodes by number.
    fn lines(body: &str) -> Result<Vec<String>> {
        document(&format!("{HEAD}{body}</rdf:RDF>"))
    }

    fn document(text: &str) -> Result<Vec<String>> {
        let mut out = Vec::new();
        parse(text.as_bytes(), "http://base/dir/doc", |st| {
            out.push(format!("{} {} {} .", st.subject, st.predicate, st.object).replace("_:BX0", "_:b").replace("_:B", "_:"));
            Ok(())
        })?;
        Ok(out)
    }

    const R: &str = "http://www.w3.org/1999/02/22-rdf-syntax-ns#";

    #[test]
    fn nodes_properties_and_literals() {
        assert_eq!(
            lines(
                r#"<rdf:Description rdf:about="s" ex:a="1" xml:lang="en-gb">
                     <ex:p>text</ex:p>
                     <ex:q xml:lang="">plain</ex:q>
                     <ex:r rdf:datatype="http://www.w3.org/2001/XMLSchema#integer">7</ex:r>
                     <ex:s rdf:resource="../o"/>
                     <ex:t rdf:nodeID="n"/>
                     <ex:u/>
                   </rdf:Description>
                   <ex:Thing rdf:ID="me"><ex:v><ex:Other/></ex:v></ex:Thing>"#
            )
            .unwrap(),
            [
                "<http://base/dir/s> <http://ex/a> \"1\"@en-GB .".to_owned(),
                "<http://base/dir/s> <http://ex/p> \"text\"@en-GB .".into(),
                "<http://base/dir/s> <http://ex/q> \"plain\" .".into(),
                "<http://base/dir/s> <http://ex/r> \"7\"^^<http://www.w3.org/2001/XMLSchema#integer> .".into(),
                "<http://base/dir/s> <http://ex/s> <http://base/o> .".into(),
                "<http://base/dir/s> <http://ex/t> _:n .".into(),
                "<http://base/dir/s> <http://ex/u> \"\"@en-GB .".into(),
                format!("<http://base/dir/doc#me> <{R}type> <http://ex/Thing> ."),
                "<http://base/dir/doc#me> <http://ex/v> _:b1 .".into(),
                format!("_:b1 <{R}type> <http://ex/Other> ."),
            ]
        );
    }

    #[test]
    fn parse_types() {
        assert_eq!(
            lines(
                r#"<rdf:Description rdf:about="http://ex/s">
                     <ex:res rdf:parseType="Resource"><ex:a>1</ex:a><rdf:li>x</rdf:li></ex:res>
                     <ex:col rdf:parseType="Collection"><rdf:Description rdf:about="http://ex/i1"/><ex:T/></ex:col>
                     <ex:none rdf:parseType="Collection"/>
                     <ex:xml rdf:parseType="Literal">a &lt; <ex:b z="1" xml:lang="en" a="&quot;">c<d xmlns="http://d/"/></ex:b><!--k--><?pi?></ex:xml>
                     <rdf:li>second</rdf:li>
                   </rdf:Description>"#
            )
            .unwrap(),
            [
                "<http://ex/s> <http://ex/res> _:b1 .".to_owned(),
                "_:b1 <http://ex/a> \"1\" .".into(),
                format!("_:b1 <{R}_1> \"x\" ."),
                "<http://ex/s> <http://ex/col> _:b2 .".into(),
                format!("_:b2 <{R}first> <http://ex/i1> ."),
                format!("_:b2 <{R}rest> _:b3 ."),
                format!("_:b3 <{R}first> _:b4 ."),
                format!("_:b4 <{R}type> <http://ex/T> ."),
                format!("_:b3 <{R}rest> <{R}nil> ."),
                format!("<http://ex/s> <http://ex/none> <{R}nil> ."),
                format!(
                    "<http://ex/s> <http://ex/xml> \"a &lt; <ex:b xmlns:ex=\\\"http://ex/\\\" xmlns:xml=\\\"http://www.w3.org/XML/1998/namespace\\\" a=\\\"&quot;\\\" xml:lang=\\\"en\\\" z=\\\"1\\\">c<d xmlns=\\\"http://d/\\\"></d></ex:b><!--k--><?pi ?>\"^^<{R}XMLLiteral> ."
                ),
                // rdf:parseType="Resource" counted its rdf:li on the enclosing node's counter.
                format!("<http://ex/s> <{R}_2> \"second\" ."),
            ]
        );
    }

    #[test]
    fn reification_annotation_and_triple_terms() {
        assert_eq!(
            lines(
                r#"<rdf:Description rdf:about="http://ex/s">
                     <ex:p rdf:ID="st">o</ex:p>
                     <ex:q rdf:annotation="http://ex/r" rdf:resource="http://ex/o"/>
                     <ex:t rdf:parseType="Triple"><rdf:Description rdf:about="http://ex/a"><ex:b rdf:resource="http://ex/c"/></rdf:Description></ex:t>
                     <ex:d its:dir="rtl" xml:lang="ar" xmlns:its="http://www.w3.org/2005/11/its">x</ex:d>
                     <ex:e xml:lang="en">sticky</ex:e>
                   </rdf:Description>"#
            )
            .unwrap(),
            [
                "<http://ex/s> <http://ex/p> \"o\" .".to_owned(),
                format!("<http://base/dir/doc#st> <{R}type> <{R}Statement> ."),
                format!("<http://base/dir/doc#st> <{R}subject> <http://ex/s> ."),
                format!("<http://base/dir/doc#st> <{R}predicate> <http://ex/p> ."),
                format!("<http://base/dir/doc#st> <{R}object> \"o\" ."),
                "<http://ex/s> <http://ex/q> <http://ex/o> .".into(),
                format!("<http://ex/r> <{R}reifies> <<( <http://ex/s> <http://ex/q> <http://ex/o> )>> ."),
                "<http://ex/s> <http://ex/t> <<( <http://ex/a> <http://ex/b> <http://ex/c> )>> .".into(),
                "<http://ex/s> <http://ex/d> \"x\"@ar--rtl .".into(),
                // Jena does not take its:dir back at the end of the element.
                "<http://ex/s> <http://ex/e> \"sticky\"@en--rtl .".into(),
            ]
        );
    }

    #[test]
    fn where_jena_differs_from_the_grammar() {
        // Property attributes after rdf:type are dropped; unprefixed `about` is a property attribute.
        assert_eq!(
            lines(r#"<rdf:Description rdf:about="http://ex/s" ex:a="1" rdf:type="http://ex/T" ex:b="2" about="x"/>"#).unwrap(),
            ["<http://ex/s> <http://ex/a> \"1\" .".to_owned(), format!("<http://ex/s> <{R}type> <http://ex/T> ."),]
        );
        assert_eq!(
            lines(r#"<rdf:Description rdf:about="http://ex/s" about="x"/>"#).unwrap(),
            ["<http://ex/s> <http://base/dir/about> \"x\" ."]
        );
        // The document element may be the one node element.
        assert_eq!(
            document(r#"<ex:T xmlns:ex="http://ex/" xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#" rdf:about="http://ex/s"/>"#)
                .unwrap(),
            [format!("<http://ex/s> <{R}type> <http://ex/T> .")]
        );
        for (body, why) in [
            (r#"<rdf:Description rdf:about="a b"/>"#, "Space found in IRI"),
            (r#"<rdf:Description><ex:p rdf:resource="http://ex/o"> </ex:p></rdf:Description>"#, "Expected empty element after"),
            (r#"<rdf:Description><ex:p rdf:parseType="Other">x</ex:p></rdf:Description>"#, "Not a legal value for rdf:parseType"),
            (r#"<rdf:Description>text</rdf:Description>"#, "Non-whitespace text content between element tags: 'text'"),
            (r#"<rdf:Description rdf:about="a" rdf:nodeID="b"/>"#, "Both rdf:about and rdf:NodeID"),
            (r#"<rdf:Description rdf:li="x"/>"#, "Not allowed as a property attribute 'rdf:li'"),
            (r#"<rdf:li/>"#, "Not allowed as a node element tag"),
            (r#"<rdf:Description><rdf:Description/></rdf:Description>"#, "QName not allowed for property"),
            (r#"<rdf:Description><ex:p><ex:A/><ex:B/></ex:p></rdf:Description>"#, "only one node element permitted"),
            (r#"<rdf:Description><ex:p>text<ex:A/></ex:p></rdf:Description>"#, "XML content before nested element"),
            (r#"<rdf:Description foo="x"/>"#, "Non-namespaced attribute not allowed"),
            (r#"<rdf:Description><ex:p rdf:parseType="Triple"/></rdf:Description>"#, "No triple for parse type"),
            (r#"<rdf:Description><ex:p xml:lang=" ">x</ex:p></rdf:Description>"#, "all white space"),
        ] {
            let message = lines(body).expect_err(body).to_string();
            assert!(message.contains(why), "{body}: {message}");
        }
    }
}
