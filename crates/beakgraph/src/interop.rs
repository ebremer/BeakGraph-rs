//! Terms and quads to and from [`oxrdf`]'s (feature `oxrdf`), the model the
//! SPARQL crates work on.
//!
//! What the two models disagree on:
//!
//! - `oxrdf` has no RDF-array sequence: a sequence has no `oxrdf` form;
//! - an `oxrdf` IRI is absolute: a document-relative one has none either -
//!   give the store a base ([`BeakGraph::set_base`](crate::BeakGraph::set_base)),
//!   and its terms come out resolved;
//! - an `oxrdf` language tag is lower case, where the store keeps the case
//!   Jena gives a tag (`en-US`): a tag is lowered on the way out and given
//!   Jena's case again on the way in ([`crate::rdf::format_language_tag`]), so
//!   that a term that went out is found again;
//! - an IRI is taken as the store holds it, unchecked: the reference's parser
//!   took it, and some it takes `oxrdf` would not (a space in an IRI, with a
//!   warning).

use oxrdf as ox;

use crate::rdf::format_language_tag;
use crate::term::{DEFAULT_GRAPH, Direction, Literal, Quad, Term, XSD_STRING, has_scheme};
use crate::{Error, Result};

impl Term {
    /// The term in `oxrdf`'s model. An error for a sequence, which `oxrdf`
    /// has no term for, and for a document-relative IRI.
    pub fn to_oxrdf(&self) -> Result<ox::Term> {
        self.to_oxrdf_with(Strict)
    }

    /// The term in `oxrdf`'s model, `mode` saying how strictly.
    pub(crate) fn to_oxrdf_with(&self, mode: Mode) -> Result<ox::Term> {
        Ok(match self {
            Term::Iri(_) | Term::Blank(_) => self.to_oxrdf_subject(mode)?.into(),
            Term::Literal(l) => ox::Term::Literal(literal_to_oxrdf(l, mode)?),
            Term::Triple(t) => ox::Term::Triple(Box::new(ox::Triple::new(
                t.subject.to_oxrdf_subject(mode)?,
                named_node(t.predicate.as_iri().ok_or_else(|| Error::invalid(format!("a predicate is an IRI: {}", t.predicate)))?, mode)?,
                t.object.to_oxrdf_with(mode)?,
            ))),
            Term::Sequence(_) => return Err(Error::unsupported(format!("oxrdf has no term for an RDF-array sequence: {self}"))),
        })
    }

    /// The term as an `oxrdf` subject: an IRI or a blank node.
    fn to_oxrdf_subject(&self, mode: Mode) -> Result<ox::NamedOrBlankNode> {
        match self {
            Term::Iri(i) => Ok(named_node(i, mode)?.into()),
            Term::Blank(label) => {
                Ok(ox::BlankNode::new(&**label).map_err(|e| Error::invalid(format!("blank node label '{label}': {e}")))?.into())
            }
            other => Err(Error::invalid(format!("a subject is an IRI or a blank node: {other}"))),
        }
    }

    /// The term of `oxrdf`'s `term`, in the form the store holds terms in.
    pub fn from_oxrdf(term: &ox::Term) -> Term {
        match term {
            ox::Term::NamedNode(n) => Term::iri(n.as_str()),
            ox::Term::BlankNode(b) => Term::blank(b.as_str()),
            ox::Term::Literal(l) => Term::Literal(literal_from_oxrdf(l)),
            ox::Term::Triple(t) => {
                Term::triple(Term::from_oxrdf(&t.subject.clone().into()), Term::iri(t.predicate.as_str()), Term::from_oxrdf(&t.object))
            }
        }
    }
}

impl Quad {
    /// The quad in `oxrdf`'s model; the default graph is `oxrdf`'s.
    pub fn to_oxrdf(&self) -> Result<ox::Quad> {
        let graph = if self.graph.is_default_graph() { ox::GraphName::DefaultGraph } else { self.graph.to_oxrdf_subject(Strict)?.into() };
        let predicate = named_node(
            self.predicate.as_iri().ok_or_else(|| Error::invalid(format!("a predicate is an IRI: {}", self.predicate)))?,
            Strict,
        )?;
        Ok(ox::Quad::new(self.subject.to_oxrdf_subject(Strict)?, predicate, self.object.to_oxrdf()?, graph))
    }

    /// The quad of `oxrdf`'s `quad`, the default graph named [`DEFAULT_GRAPH`].
    pub fn from_oxrdf(quad: &ox::Quad) -> Quad {
        Quad {
            graph: match &quad.graph_name {
                ox::GraphName::DefaultGraph => Term::iri(DEFAULT_GRAPH),
                ox::GraphName::NamedNode(n) => Term::iri(n.as_str()),
                ox::GraphName::BlankNode(b) => Term::blank(b.as_str()),
            },
            subject: Term::from_oxrdf(&quad.subject.clone().into()),
            predicate: Term::iri(quad.predicate.as_str()),
            object: Term::from_oxrdf(&quad.object),
        }
    }
}

/// How a term is given `oxrdf`'s form.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Mode {
    /// As [`Term::to_oxrdf`] does: absolute IRIs only, language tags lower case.
    Strict,
    /// As the reference's results give a term: a document-relative IRI as it
    /// is (Jena writes `<sib.png>`), a language tag in the case Jena gives it.
    AsJena,
}

use Mode::{AsJena, Strict};

fn named_node(iri: &str, mode: Mode) -> Result<ox::NamedNode> {
    if mode == Strict && !has_scheme(iri) {
        return Err(Error::invalid(format!(
            "<{iri}> is a document-relative IRI, which oxrdf cannot hold: give the store a base (BeakGraph::set_base)"
        )));
    }
    Ok(ox::NamedNode::new_unchecked(iri))
}

fn literal_to_oxrdf(l: &Literal, mode: Mode) -> Result<ox::Literal> {
    let lexical = l.lexical();
    Ok(match (l.language(), l.direction()) {
        (Some(tag), direction) if mode == AsJena => match direction {
            None => ox::Literal::new_language_tagged_literal_unchecked(lexical, tag),
            Some(d) => ox::Literal::new_directional_language_tagged_literal_unchecked(lexical, tag, base_direction(d)),
        },
        (Some(tag), direction) => {
            let lower = tag.to_ascii_lowercase();
            match direction {
                None => ox::Literal::new_language_tagged_literal(lexical, lower.as_str())
                    .unwrap_or_else(|_| ox::Literal::new_language_tagged_literal_unchecked(lexical, lower)),
                Some(d) => {
                    let d = base_direction(d);
                    ox::Literal::new_directional_language_tagged_literal(lexical, lower.as_str(), d)
                        .unwrap_or_else(|_| ox::Literal::new_directional_language_tagged_literal_unchecked(lexical, lower, d))
                }
            }
        }
        (None, _) if l.datatype() == XSD_STRING => ox::Literal::new_simple_literal(lexical),
        (None, _) => ox::Literal::new_typed_literal(lexical, named_node(l.datatype(), mode)?),
    })
}

fn base_direction(d: Direction) -> ox::BaseDirection {
    match d {
        Direction::Ltr => ox::BaseDirection::Ltr,
        Direction::Rtl => ox::BaseDirection::Rtl,
    }
}

fn literal_from_oxrdf(l: &ox::Literal) -> Literal {
    match l.language() {
        Some(tag) => {
            let direction = l.direction().map(|d| match d {
                ox::BaseDirection::Ltr => Direction::Ltr,
                ox::BaseDirection::Rtl => Direction::Rtl,
            });
            Literal::lang(l.value(), format_language_tag(tag), direction)
        }
        None => Literal::typed(l.value(), l.datatype().as_str()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn terms_go_and_come_back() {
        let terms = [
            Term::iri("http://ex/s"),
            Term::blank("b00000000000000000001"),
            Literal::simple("plain").into(),
            Literal::typed("42", "http://www.w3.org/2001/XMLSchema#int").into(),
            Literal::lang("hello", "en-US", None).into(),
            Literal::lang("zebra", "de-Latn-DE", Some(Direction::Rtl)).into(),
            Term::triple(
                Term::blank("b1"),
                Term::iri("http://ex/p"),
                Term::triple(Term::iri("http://ex/a"), Term::iri("http://ex/b"), Literal::simple("c").into()),
            ),
        ];
        for term in terms {
            let ox = term.to_oxrdf().unwrap();
            assert_eq!(Term::from_oxrdf(&ox), term, "{ox}");
        }
        // oxrdf's tags are lower case.
        let ox = Term::from(Literal::lang("hello", "en-US", None)).to_oxrdf().unwrap();
        assert_eq!(ox.to_string(), "\"hello\"@en-us");
    }

    #[test]
    fn what_oxrdf_cannot_hold() {
        assert!(Term::iri("sib.png").to_oxrdf().is_err());
        assert!(Term::from(Literal::typed("u", "relType")).to_oxrdf().is_err());
        assert!(Term::Sequence(vec![Some(Literal::simple("a").into()), None]).to_oxrdf().is_err());
    }

    #[test]
    fn quads_and_the_default_graph() {
        let quad = Quad {
            graph: Term::iri(DEFAULT_GRAPH),
            subject: Term::iri("http://ex/s"),
            predicate: Term::iri("http://ex/p"),
            object: Literal::simple("o").into(),
        };
        let ox = quad.to_oxrdf().unwrap();
        assert_eq!(ox.graph_name, ox::GraphName::DefaultGraph);
        assert_eq!(Quad::from_oxrdf(&ox), quad);
        let named = Quad { graph: Term::blank("g"), ..quad };
        assert_eq!(Quad::from_oxrdf(&named.to_oxrdf().unwrap()), named);
    }
}
