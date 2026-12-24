//! What a writer does to a quad before it is encoded (SPEC §9): the format
//! stores normalized quads.
//!
//! In the reference's order: the default graph gets its name; an IRI that a
//! parser resolved against the sentinel base goes back to the relative
//! reference it was (§9.2); blank nodes are relabelled, one label a node
//! within a document, in the order they are met; objects typed `xsd:int`,
//! `xsd:long`, `xsd:float` or `xsd:double` whose lexical form is in the
//! type's space are replaced by the term of their value. What the data model
//! does not allow is refused, loudly (§9.5), and so is a text longer than a
//! reader takes (`fits`).

use crate::bits::fcd::MAX_FRAGMENT_BYTES;
use crate::dict::MAX_NESTING;
use crate::iri::storage_form;
use crate::javafmt;
use crate::order::number;
use crate::order::{CDT_LIST, CDT_MAP};
use crate::term::{DEFAULT_GRAPH, DEFAULT_GRAPH_NODE, Literal, Quad, Term, XSD};
use crate::{Error, Result};

/// The canonical term of a literal the format stores by value (SPEC §9.3):
/// `"042"^^xsd:int` is `"42"^^xsd:int`. `None` for every other literal, an
/// ill-typed one among them, which is stored as it is written.
#[doc(hidden)]
pub fn canonical_numeric(literal: &Literal) -> Option<Literal> {
    let local = literal.datatype().strip_prefix(XSD)?;
    if literal.language().is_some() {
        return None;
    }
    let lexical = match local {
        "int" => number::parse_integer_of("int", literal.lexical())?.to_string(),
        "long" => number::parse_integer_of("long", literal.lexical())?.to_string(),
        "float" => javafmt::xsd_float(number::parse_float(literal.lexical())?),
        "double" => javafmt::xsd_double(number::parse_double(literal.lexical())?),
        _ => return None,
    };
    (lexical != literal.lexical()).then(|| Literal::typed(lexical, literal.datatype()))
}

/// `text`, one of a term, is an error where it is longer than a reader takes
/// ([`MAX_FRAGMENT_BYTES`]): written, it would come back from no lookup, nor
/// would the fifteen terms of its block.
pub(crate) fn fits(text: &str) -> Result<()> {
    if text.len() > MAX_FRAGMENT_BYTES as usize {
        let begins: String = text.chars().take(40).collect();
        return Err(Error::invalid(format!(
            "a text of {} bytes, more than the {MAX_FRAGMENT_BYTES} a term of a store may take, so that no reader would read it: \"{begins}...\"",
            text.len()
        )));
    }
    Ok(())
}

/// Normalizes the quads of a build: one for all the documents of a merge, so
/// that blank nodes of different documents stay different nodes.
#[derive(Debug, Default)]
pub struct Normalizer {
    /// The numbers given to the blank nodes of the document being read.
    labels: crate::labels::Labels,
    /// Blank nodes relabelled so far, in every document.
    next: u64,
}

impl Normalizer {
    /// A normalizer that has seen nothing.
    pub fn new() -> Self {
        Normalizer::default()
    }

    /// A normalizer whose table of a document's blank nodes moves into a
    /// file of `dir`, mapped, once it takes more than `budget` bytes: the
    /// same labels, with memory bounded.
    pub fn spilling(dir: &std::path::Path, budget: u64) -> Self {
        Normalizer { labels: crate::labels::Labels::spilling(dir, budget), next: 0 }
    }

    /// Starts a new document: its blank node labels are its own (SPEC §9.4).
    pub fn new_document(&mut self) {
        self.labels.clear();
    }

    /// The stored form of a statement in graph `graph` (`None`: the default graph).
    pub fn quad(&mut self, graph: Option<Term>, subject: Term, predicate: Term, object: Term) -> Result<Quad> {
        let graph = match graph {
            None => Term::iri(DEFAULT_GRAPH),
            // Jena's other name for the default graph is the default graph (`Quad.isDefaultGraph`).
            Some(Term::Iri(g)) if &*g == DEFAULT_GRAPH_NODE => Term::iri(DEFAULT_GRAPH),
            Some(g @ (Term::Iri(_) | Term::Blank(_))) => g,
            Some(other) => {
                return Err(Error::invalid(format!("a graph name must be an IRI or a blank node (SPECIFICATIONS.md §9.5): {other}")));
            }
        };
        if !matches!(subject, Term::Iri(_) | Term::Blank(_)) {
            return Err(Error::invalid(format!("a subject must be an IRI or a blank node (SPECIFICATIONS.md §9.5): {subject}")));
        }
        if !matches!(predicate, Term::Iri(_)) {
            return Err(Error::invalid(format!("a predicate must be an IRI (SPECIFICATIONS.md §9.5): {predicate}")));
        }
        // Blank nodes in the order the reference meets them: graph, subject, object.
        let graph = self.relabel(stored(graph)?)?;
        let subject = self.relabel(stored(subject)?)?;
        let object = self.object(object, 0)?;
        Ok(Quad { graph, subject, predicate: stored(predicate)?, object })
    }

    fn relabel(&mut self, term: Term) -> Result<Term> {
        Ok(match term {
            Term::Blank(label) => Term::Blank(crate::dict::blank_node_label(self.labels.number(&label, &mut self.next)?).into()),
            other => other,
        })
    }

    /// An object, or a term inside one: relabelled, canonical, and checked.
    fn object(&mut self, term: Term, depth: usize) -> Result<Term> {
        if depth > MAX_NESTING {
            return Err(Error::invalid(format!("terms nested deeper than {MAX_NESTING} levels (SPECIFICATIONS.md §9.5)")));
        }
        Ok(match term {
            Term::Blank(_) => self.relabel(term)?,
            Term::Iri(_) => stored(term)?,
            Term::Literal(l) => {
                // A datatype written as a relative reference is stored as one too.
                let l = match storage_form(l.datatype()).filter(|_| l.language().is_none()) {
                    Some(relative) => Literal::typed(l.lexical(), relative),
                    None => l,
                };
                if matches!(l.datatype(), CDT_LIST | CDT_MAP) {
                    // As Jena reads a composite (at parse, in every syntax), and as the reference keeps one.
                    let map = l.datatype() == CDT_MAP;
                    match crate::cdt::check(l.lexical(), map) {
                        Err(why) => {
                            return Err(Error::invalid(format!(
                                "Lexical form '{}' is not a legal instance of {}: {why}",
                                l.lexical(),
                                if map { "cdt:Map" } else { "cdt:List" }
                            )));
                        }
                        Ok(c) if c.blank_node => {
                            return Err(Error::invalid(format!(
                                "a composite literal that holds a blank node cannot be stored: the label would no longer name the graph's node (SPECIFICATIONS.md §9.5): {}",
                                Term::Literal(l)
                            )));
                        }
                        Ok(c) if c.relative_iri => {
                            return Err(Error::invalid(format!(
                                "a composite literal that holds a relative IRI cannot be stored: it is neither relativized nor resolved, so it would name another resource than the same reference outside the literal (SPECIFICATIONS.md §9.5): {}",
                                Term::Literal(l)
                            )));
                        }
                        Ok(_) => {}
                    }
                }
                let l = canonical_numeric(&l).unwrap_or(l);
                fits(l.lexical())?;
                fits(l.datatype())?;
                Term::Literal(l)
            }
            Term::Triple(t) => {
                let t = *t;
                if !matches!(t.subject, Term::Iri(_) | Term::Blank(_)) || !matches!(t.predicate, Term::Iri(_)) {
                    return Err(Error::invalid(
                        "a triple term's subject must be an IRI or a blank node, and its predicate an IRI (SPECIFICATIONS.md §9.5)",
                    ));
                }
                if matches!(t.object, Term::Sequence(_)) {
                    return Err(Error::invalid("a sequence inside a triple term cannot be stored (SPECIFICATIONS.md §9.5)"));
                }
                let subject = self.relabel(stored(t.subject)?)?;
                Term::triple(subject, stored(t.predicate)?, self.object(t.object, depth + 1)?)
            }
            Term::Sequence(elements) => {
                Term::Sequence(elements.into_iter().map(|e| e.map(|t| self.object(t, depth + 1)).transpose()).collect::<Result<_>>()?)
            }
        })
    }
}

/// An IRI in the form it is stored in: the relative reference it was, when a
/// parser resolved it against the sentinel base (SPEC §9.2).
fn stored(term: Term) -> Result<Term> {
    Ok(match &term {
        Term::Iri(iri) => match storage_form(iri) {
            Some(relative) => Term::Iri(relative.into()),
            None => {
                fits(iri)?;
                term
            }
        },
        _ => term,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lit(lexical: &str, datatype: &str) -> Literal {
        Literal::typed(lexical, format!("{XSD}{datatype}"))
    }

    #[test]
    fn value_typed_literals_take_their_canonical_form() {
        for (written, datatype, stored) in [
            ("042", "int", Some("42")),
            ("+17", "int", Some("17")),
            ("-0", "int", Some("0")),
            (" 42 ", "int", Some("42")),
            ("42", "int", None),
            ("2147483648", "int", None),
            ("abc", "int", None),
            ("0042", "long", Some("42")),
            ("1e3", "long", None),
            ("1", "float", Some("1.0")),
            ("1.0E10", "float", None),
            ("0.0001", "float", Some("1.0E-4")),
            ("16777216", "float", Some("1.6777216E7")),
            ("INF", "float", None),
            ("x", "float", None),
            ("1.5E0", "double", Some("1.5")),
            ("-0", "double", Some("-0.0")),
            ("+INF", "double", Some("INF")),
            ("1e400", "double", Some("INF")),
            (" 5.5 ", "double", Some("5.5")),
            ("NaN", "double", None),
            ("007", "integer", None),
            ("1.50", "decimal", None),
        ] {
            let canonical = canonical_numeric(&lit(written, datatype));
            assert_eq!(canonical.as_ref().map(Literal::lexical), stored, "\"{written}\"^^xsd:{datatype}");
        }
    }

    /// What a reader refuses is not written; a number stored by its value is as long as that.
    #[test]
    fn a_text_longer_than_a_reader_takes_is_refused() {
        let object = |o: Term| Normalizer::new().quad(None, Term::iri("http://e/s"), Term::iri("http://e/p"), o).map(|q| q.object);
        let most = "x".repeat(MAX_FRAGMENT_BYTES as usize);
        assert!(object(Term::Literal(Literal::simple(most.as_str()))).is_ok());
        let more = most + "x";
        let refused = [
            object(Term::Literal(Literal::simple(more.as_str()))),
            object(Term::Sequence(vec![Some(Term::Literal(lit(&more, "decimal")))])),
            object(Term::iri(format!("http://e/{more}"))),
        ];
        for made in refused {
            let why = made.unwrap_err().to_string();
            assert!(why.contains("more than the 268435456 a term of a store may take") && why.len() < 300, "{why}");
        }
        let number = "0".repeat(more.len()) + "7";
        assert_eq!(object(Term::Literal(lit(&number, "int"))).unwrap(), Term::Literal(lit("7", "int")));
    }

    #[test]
    fn blank_nodes_are_relabelled_in_the_order_they_are_met_and_scoped_to_their_document() {
        let mut n = Normalizer::new();
        let p = || Term::iri("http://ex/p");
        let q1 = n.quad(None, Term::iri("http://ex/s"), p(), Term::blank("shared")).unwrap();
        let q2 = n.quad(Some(Term::blank("g")), Term::blank("shared"), p(), Term::triple(Term::blank("x"), p(), Term::blank("g"))).unwrap();
        assert_eq!(q1.graph, Term::iri(DEFAULT_GRAPH));
        assert_eq!(q1.object, Term::blank("b00000000000000000000"));
        assert_eq!(q2.graph, Term::blank("b00000000000000000001"));
        assert_eq!(q2.subject, Term::blank("b00000000000000000000"));
        assert_eq!(q2.object, Term::triple(Term::blank("b00000000000000000002"), p(), Term::blank("b00000000000000000001")));
        n.new_document();
        let q3 = n.quad(None, Term::blank("shared"), p(), Term::Sequence(vec![Some(Term::blank("shared")), None])).unwrap();
        assert_eq!(q3.subject, Term::blank("b00000000000000000003"));
        assert_eq!(q3.object, Term::Sequence(vec![Some(Term::blank("b00000000000000000003")), None]));
    }

    #[test]
    fn jena_s_other_default_graph_name_is_the_default_graph() {
        let mut n = Normalizer::new();
        let q = n
            .quad(Some(Term::iri(DEFAULT_GRAPH_NODE)), Term::iri("http://ex/s"), Term::iri("http://ex/p"), Term::iri("http://ex/o"))
            .unwrap();
        assert_eq!(q.graph, Term::iri(DEFAULT_GRAPH));
    }

    #[test]
    fn numbers_are_canonical_at_every_depth() {
        let mut n = Normalizer::new();
        let p = || Term::iri("http://ex/p");
        let inner = Term::triple(Term::iri("http://ex/a"), p(), Term::Literal(lit("007", "int")));
        let q = n
            .quad(None, Term::iri("http://ex/s"), p(), Term::Sequence(vec![Some(inner), Some(Term::Literal(lit("1.50", "double")))]))
            .unwrap();
        assert_eq!(
            q.object.to_string(),
            "( <<( <http://ex/a> <http://ex/p> \"7\"^^<http://www.w3.org/2001/XMLSchema#int> )>> \"1.5\"^^<http://www.w3.org/2001/XMLSchema#double> )"
        );
    }

    #[test]
    fn what_the_data_model_forbids_is_refused() {
        let mut n = Normalizer::new();
        let (s, p, o) = (|| Term::iri("http://ex/s"), || Term::iri("http://ex/p"), || Term::iri("http://ex/o"));
        let lit = || Term::Literal(Literal::simple("x"));
        assert!(n.quad(None, lit(), p(), o()).is_err());
        assert!(n.quad(None, s(), Term::blank("b"), o()).is_err());
        assert!(n.quad(Some(lit()), s(), p(), o()).is_err());
        assert!(n.quad(None, Term::triple(s(), p(), o()), p(), o()).is_err());
        assert!(n.quad(None, Term::Sequence(vec![]), p(), o()).is_err());
        assert!(n.quad(None, s(), p(), Term::triple(lit(), p(), o())).is_err());
        assert!(n.quad(None, s(), p(), Term::triple(s(), p(), Term::Sequence(vec![]))).is_err());
        assert!(n.quad(None, s(), p(), Term::Literal(Literal::typed("[1, _:b]", CDT_LIST))).is_err());
        assert!(n.quad(None, s(), p(), Term::Literal(Literal::typed("[1, \"_:b\"]", CDT_LIST))).is_ok());
        assert!(n.quad(None, s(), p(), Term::triple(Term::blank("b"), p(), lit())).is_ok());
    }
}
