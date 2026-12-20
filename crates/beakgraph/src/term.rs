//! RDF terms as a store holds them.
//!
//! Five kinds: IRIs (absolute, or document-relative and stored so, SPEC §9.2),
//! blank nodes, literals, RDF 1.2 triple terms, and RDF-array sequences, whose
//! elements are terms or empty slots (format v7, SPEC §7.6b).

use std::sync::Arc;

use std::fmt::{self, Write};

/// `http://www.w3.org/2001/XMLSchema#`
pub const XSD: &str = "http://www.w3.org/2001/XMLSchema#";
/// `http://www.w3.org/1999/02/22-rdf-syntax-ns#`
pub const RDF: &str = "http://www.w3.org/1999/02/22-rdf-syntax-ns#";
/// `rdf:first`: the element of a list's cell.
pub(crate) const RDF_FIRST: &str = "http://www.w3.org/1999/02/22-rdf-syntax-ns#first";
/// `rdf:rest`: the cell after a list's cell, or [`RDF_NIL`].
pub(crate) const RDF_REST: &str = "http://www.w3.org/1999/02/22-rdf-syntax-ns#rest";
/// `rdf:nil`: the empty list.
pub(crate) const RDF_NIL: &str = "http://www.w3.org/1999/02/22-rdf-syntax-ns#nil";
/// The datatype of a simple literal.
pub const XSD_STRING: &str = "http://www.w3.org/2001/XMLSchema#string";
/// The datatype of a language-tagged literal.
pub const RDF_LANG_STRING: &str = "http://www.w3.org/1999/02/22-rdf-syntax-ns#langString";
/// The datatype of a language-tagged literal with a base direction.
pub const RDF_DIR_LANG_STRING: &str = "http://www.w3.org/1999/02/22-rdf-syntax-ns#dirLangString";
/// The name the default graph is stored under (SPEC §9.1).
pub const DEFAULT_GRAPH: &str = "urn:x-arq:DefaultGraph";
/// The other default-graph sentinel of the term order (SPEC §6.1).
pub const DEFAULT_GRAPH_NODE: &str = "urn:x-arq:DefaultGraphNode";
/// The union of the named graphs, as a graph name in a pattern.
pub const UNION_GRAPH: &str = "urn:x-arq:UnionGraph";

/// The base direction of a language-tagged literal (RDF 1.2).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Direction {
    /// Left to right.
    Ltr,
    /// Right to left.
    Rtl,
}

impl Direction {
    /// `ltr` or `rtl`.
    pub fn as_str(self) -> &'static str {
        match self {
            Direction::Ltr => "ltr",
            Direction::Rtl => "rtl",
        }
    }
}

/// A literal: a lexical form with a datatype, or with a language tag and
/// possibly a base direction.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Literal {
    lexical: Arc<str>,
    datatype: Arc<str>,
    language: Option<Arc<str>>,
    direction: Option<Direction>,
}

impl Literal {
    /// A literal of datatype `xsd:string`.
    pub fn simple(lexical: impl Into<Arc<str>>) -> Self {
        Literal { lexical: lexical.into(), datatype: XSD_STRING.into(), language: None, direction: None }
    }

    /// A literal with a datatype IRI. Use [`Literal::lang`] for language-tagged ones.
    pub fn typed(lexical: impl Into<Arc<str>>, datatype: impl Into<Arc<str>>) -> Self {
        Literal { lexical: lexical.into(), datatype: datatype.into(), language: None, direction: None }
    }

    /// A language-tagged literal, with a base direction or without.
    pub fn lang(lexical: impl Into<Arc<str>>, language: impl Into<Arc<str>>, direction: Option<Direction>) -> Self {
        Literal {
            lexical: lexical.into(),
            datatype: if direction.is_some() { RDF_DIR_LANG_STRING } else { RDF_LANG_STRING }.into(),
            language: Some(language.into()),
            direction,
        }
    }

    /// The lexical form.
    pub fn lexical(&self) -> &str {
        &self.lexical
    }

    /// The datatype IRI: `rdf:langString` or `rdf:dirLangString` for a language-tagged literal.
    pub fn datatype(&self) -> &str {
        &self.datatype
    }

    /// The language tag, if the literal has one.
    pub fn language(&self) -> Option<&str> {
        self.language.as_deref()
    }

    /// The base direction, if the literal has one.
    pub fn direction(&self) -> Option<Direction> {
        self.direction
    }
}

/// An RDF 1.2 triple term, `<<( s p o )>>`.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct TripleTerm {
    /// An IRI or a blank node.
    pub subject: Term,
    /// An IRI.
    pub predicate: Term,
    /// Any term.
    pub object: Term,
}

/// An RDF term.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum Term {
    /// An IRI, absolute or - without a scheme - a document-relative reference kept as written.
    Iri(Arc<str>),
    /// A blank node, by label.
    Blank(Arc<str>),
    /// A literal.
    Literal(Literal),
    /// A triple term.
    Triple(Box<TripleTerm>),
    /// A sequence; `None` is an empty slot, `undef`.
    Sequence(Vec<Option<Term>>),
}

impl Term {
    /// An IRI term.
    ///
    /// A term prints as N-Quads writes it:
    ///
    /// ```
    /// use beakgraph::{Literal, Term};
    ///
    /// assert_eq!(Term::iri("http://ex/s").to_string(), "<http://ex/s>");
    /// let n = Term::Literal(Literal::typed("42", "http://www.w3.org/2001/XMLSchema#int"));
    /// assert_eq!(n.to_string(), r#""42"^^<http://www.w3.org/2001/XMLSchema#int>"#);
    /// let hello = Term::Literal(Literal::lang("hello", "en", None));
    /// assert_eq!(hello.to_string(), r#""hello"@en"#);
    /// ```
    pub fn iri(iri: impl Into<Arc<str>>) -> Self {
        Term::Iri(iri.into())
    }

    /// A blank node term.
    pub fn blank(label: impl Into<Arc<str>>) -> Self {
        Term::Blank(label.into())
    }

    /// A triple term.
    pub fn triple(subject: Term, predicate: Term, object: Term) -> Self {
        Term::Triple(Box::new(TripleTerm { subject, predicate, object }))
    }

    /// The IRI string, when the term is an IRI.
    pub fn as_iri(&self) -> Option<&str> {
        match self {
            Term::Iri(i) => Some(i),
            _ => None,
        }
    }

    /// The literal, when the term is one.
    pub fn as_literal(&self) -> Option<&Literal> {
        match self {
            Term::Literal(l) => Some(l),
            _ => None,
        }
    }

    /// Whether the term is an IRI without a scheme: a relative reference (SPEC §9.2).
    pub fn is_relative_iri(&self) -> bool {
        matches!(self, Term::Iri(i) if !has_scheme(i))
    }

    /// Whether the term is the name the default graph is stored under.
    pub fn is_default_graph(&self) -> bool {
        matches!(self, Term::Iri(i) if &**i == DEFAULT_GRAPH)
    }

    /// Writes the term in N-Triples syntax, as the reference's exports spell it
    /// (blank node labels prefixed `B`, as Jena encodes them; sequences in
    /// rdf-array's syntax). `resolve` maps each IRI to what is written.
    pub fn write_nt(&self, out: &mut impl Write, resolve: &dyn Fn(&str) -> std::borrow::Cow<'_, str>) -> fmt::Result {
        match self {
            Term::Iri(iri) => {
                out.write_char('<')?;
                write_iri(out, &resolve(iri))?;
                out.write_char('>')
            }
            Term::Blank(label) => {
                out.write_str("_:B")?;
                // Jena's encoding of a label: anything but ASCII letters and digits as X<hex>.
                for c in label.chars() {
                    if c.is_ascii_alphanumeric() {
                        out.write_char(c)?;
                    } else {
                        write!(out, "X{:X}", c as u32)?;
                    }
                }
                Ok(())
            }
            Term::Literal(l) => {
                write_quoted(out, &l.lexical)?;
                if let Some(lang) = &l.language {
                    write!(out, "@{lang}")?;
                    if let Some(d) = l.direction {
                        write!(out, "--{}", d.as_str())?;
                    }
                } else if &*l.datatype != XSD_STRING {
                    out.write_str("^^<")?;
                    write_iri(out, &resolve(&l.datatype))?;
                    out.write_char('>')?;
                }
                Ok(())
            }
            Term::Triple(t) => {
                out.write_str("<<( ")?;
                t.subject.write_nt(out, resolve)?;
                out.write_char(' ')?;
                t.predicate.write_nt(out, resolve)?;
                out.write_char(' ')?;
                t.object.write_nt(out, resolve)?;
                out.write_str(" )>>")
            }
            Term::Sequence(elements) => {
                if elements.is_empty() {
                    return out.write_str("()");
                }
                out.write_str("( ")?;
                for e in elements {
                    match e {
                        Some(t) => t.write_nt(out, resolve)?,
                        None => out.write_str("undef")?,
                    }
                    out.write_char(' ')?;
                }
                out.write_char(')')
            }
        }
    }
}

/// A lexical form between double quotes, as Jena writes one in N-Triples,
/// Turtle and TriG alike.
pub(crate) fn write_quoted(out: &mut impl Write, lexical: &str) -> fmt::Result {
    out.write_char('"')?;
    for c in lexical.chars() {
        match c {
            '"' => out.write_str("\\\"")?,
            '\\' => out.write_str("\\\\")?,
            '\n' => out.write_str("\\n")?,
            '\r' => out.write_str("\\r")?,
            '\t' => out.write_str("\\t")?,
            '\u{c}' => out.write_str("\\f")?,
            // Jena writes the replacement character as an escape, so that it shows.
            '\u{fffd}' => out.write_str("\\uFFFD")?,
            c => out.write_char(c)?,
        }
    }
    out.write_char('"')
}

/// An IRI between its angle brackets, as Jena writes one: a character an IRI
/// may not hold - a space, `<>"{}|^` and the backtick, a backslash, DEL - as a
/// `\u` escape. Of the control characters Jena escapes those below 20, in
/// decimal, where 0x20 was meant; an export is the reference's byte for byte
/// only with the same slip.
pub(crate) fn write_iri(out: &mut impl Write, iri: &str) -> fmt::Result {
    for c in iri.chars() {
        match c {
            '\u{0}'..='\u{13}' | ' ' | '<' | '>' | '"' | '{' | '}' | '|' | '^' | '`' | '\\' | '\u{7f}' => {
                write!(out, "\\u{:04X}", c as u32)?
            }
            c => out.write_char(c)?,
        }
    }
    Ok(())
}

/// The term in N-Triples syntax, IRIs as stored.
impl fmt::Display for Term {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.write_nt(f, &|iri| std::borrow::Cow::Borrowed(iri))
    }
}

impl From<Literal> for Term {
    fn from(l: Literal) -> Self {
        Term::Literal(l)
    }
}

/// Whether `iri` starts with an RFC 3986 scheme: `ALPHA *( ALPHA / DIGIT / "+" / "-" / "." ) ":"`.
/// An IRI without one is a relative reference (SPEC §9.2); the empty string is one.
#[doc(hidden)]
pub fn has_scheme(iri: &str) -> bool {
    let bytes = iri.as_bytes();
    if !bytes.first().is_some_and(u8::is_ascii_alphabetic) {
        return false;
    }
    for &b in &bytes[1..] {
        match b {
            b':' => return true,
            b if b.is_ascii_alphanumeric() || matches!(b, b'+' | b'-' | b'.') => {}
            _ => return false,
        }
    }
    false
}

/// A quad: a triple in a graph. The default graph is named [`DEFAULT_GRAPH`].
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Quad {
    /// The graph's name: an IRI or a blank node.
    pub graph: Term,
    /// An IRI or a blank node.
    pub subject: Term,
    /// An IRI.
    pub predicate: Term,
    /// Any term.
    pub object: Term,
}

/// The quad as an N-Quads line without its line end: no graph name for the
/// default graph, IRIs as stored.
impl fmt::Display for Quad {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} {} {}", self.subject, self.predicate, self.object)?;
        if !self.graph.is_default_graph() {
            write!(f, " {}", self.graph)?;
        }
        f.write_str(" .")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn schemes() {
        for iri in ["http://ex/", "urn:x-arq:DefaultGraph", "a+b-c.d:rest", "x:"] {
            assert!(has_scheme(iri), "{iri}");
        }
        for iri in ["", "sib.png", "#f", "?q", "../t.png", "/LICENSE", "sub/x:y", "1a:b", ":x", "a b:c"] {
            assert!(!has_scheme(iri), "{iri}");
        }
    }

    #[test]
    fn n_triples_spellings() {
        assert_eq!(Term::iri("http://ex/a").to_string(), "<http://ex/a>");
        assert_eq!(Term::iri("http://ex/a b{c}\u{1}\u{1f}é").to_string(), "<http://ex/a\\u0020b\\u007Bc\\u007D\\u0001\u{1f}é>");
        assert_eq!(Term::from(Literal::simple("\u{8}\u{c}\u{fffd}")).to_string(), "\"\u{8}\\f\\uFFFD\"");
        assert_eq!(Term::blank("b00000000000000000002").to_string(), "_:Bb00000000000000000002");
        assert_eq!(Term::from(Literal::simple("a\nb\t\"q\"\\")).to_string(), r#""a\nb\t\"q\"\\""#);
        assert_eq!(Term::from(Literal::typed("typed", XSD_STRING)).to_string(), "\"typed\"");
        assert_eq!(Term::from(Literal::typed("42", format!("{XSD}int"))).to_string(), "\"42\"^^<http://www.w3.org/2001/XMLSchema#int>");
        assert_eq!(Term::from(Literal::lang("hello", "en-US", None)).to_string(), "\"hello\"@en-US");
        assert_eq!(Term::from(Literal::lang("hello", "en", Some(Direction::Rtl))).to_string(), "\"hello\"@en--rtl");
        let inner = Term::triple(Term::iri("http://ex/x"), Term::iri("http://ex/y"), Literal::simple("z").into());
        let outer = Term::triple(Term::blank("b1"), Term::iri("http://ex/b"), inner);
        assert_eq!(outer.to_string(), "<<( _:Bb1 <http://ex/b> <<( <http://ex/x> <http://ex/y> \"z\" )>> )>>");
        assert_eq!(Term::Sequence(vec![]).to_string(), "()");
        let seq = Term::Sequence(vec![Some(Literal::simple("a").into()), None, Some(Term::Sequence(vec![]))]);
        assert_eq!(seq.to_string(), "( \"a\" undef () )");
    }
}
