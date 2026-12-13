//! Finding quads by their terms, and counting them off the index.
//!
//! A pattern names each position by a term or leaves it a variable (`None`).
//! A bound term is looked up exactly as it is stored - `"042"^^xsd:int` does
//! not find the stored `"42"^^xsd:int`, as it does not in the reference;
//! [`crate::ingest::canonical_numeric`] gives the stored form of a number.
//!
//! With a base ([`BeakGraph::set_base`]) the store answers as the reference's
//! dataset does when it is served from that URL: a document-relative IRI goes
//! out resolved against the base, and a pattern that names such a resource by
//! its absolute IRI finds it - the absolute IRI itself when the store holds
//! it, else the first relative form it holds ([`iri::storage_candidates`]).

use crate::dict::IdSpace;
use crate::store::{BeakGraph, QuadIds};
use crate::term::{DEFAULT_GRAPH, DEFAULT_GRAPH_NODE, Literal, Quad, Term, UNION_GRAPH, has_scheme};
use crate::{Result, iri};

/// A pattern's ids. `None` in a position: a variable.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct PatternIds {
    graph: GraphIds,
    subject: Option<u64>,
    predicate: Option<u64>,
    object: Option<u64>,
}

/// The graphs a pattern reads.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum GraphIds {
    /// Every graph, the default graph among them.
    #[default]
    Any,
    /// One graph, by its entity id.
    One(u64),
    /// The union of the named graphs, each triple once.
    Union,
}

impl BeakGraph {
    /// The quads of the store that match a pattern of terms, graph after
    /// graph in id order, each graph in index order. `None` is a variable; a
    /// `graph` of `None` is every graph, the default graph among them, named
    /// [`DEFAULT_GRAPH`] (as is the other sentinel, [`DEFAULT_GRAPH_NODE`],
    /// when a pattern names it). A `graph` of [`UNION_GRAPH`] is the union of
    /// the named graphs: each triple once, in a quad named [`UNION_GRAPH`], as
    /// the reference's `find` gives it. A term the store does not hold matches
    /// nothing. Relative IRIs are resolved against the base, if there is one.
    pub fn quads_matching(
        &self,
        graph: Option<&Term>,
        subject: Option<&Term>,
        predicate: Option<&Term>,
        object: Option<&Term>,
    ) -> Result<QuadsMatching<'_>> {
        crate::remote::caught(|| {
            let mut union = None;
            let ids: Box<dyn Iterator<Item = QuadIds> + '_> = match self.pattern_ids(graph, subject, predicate, object)? {
                None => Box::new(std::iter::empty()),
                Some(PatternIds { graph, subject: s, predicate: p, object: o }) => match graph {
                    GraphIds::One(g) => Box::new(self.quad_ids_raw(g, s, p, o)),
                    GraphIds::Any => Box::new(self.graph_ids_raw().flat_map(move |g| self.quad_ids_raw(g, s, p, o))),
                    GraphIds::Union => {
                        union = Some(Term::iri(UNION_GRAPH));
                        Box::new(self.union_quad_ids_raw(self.named_graph_ids()?, s, p, o))
                    }
                },
            };
            Ok(QuadsMatching { bg: self, ids, union, last: Default::default() })
        })
    }

    /// How many quads match a pattern of terms: what [`BeakGraph::quads_matching`]
    /// would return, counted off the index (see [`BeakGraph::count_ids`]) - but
    /// in the union graph, where a triple two graphs hold is one, by a scan.
    pub fn count(&self, graph: Option<&Term>, subject: Option<&Term>, predicate: Option<&Term>, object: Option<&Term>) -> Result<u64> {
        crate::remote::caught(|| self.count_terms(graph, subject, predicate, object))
    }

    fn count_terms(&self, graph: Option<&Term>, subject: Option<&Term>, predicate: Option<&Term>, object: Option<&Term>) -> Result<u64> {
        Ok(match self.pattern_ids(graph, subject, predicate, object)? {
            None => 0,
            Some(PatternIds { graph: GraphIds::Union, subject: s, predicate: p, object: o }) => {
                self.union_quad_ids_raw(self.named_graph_ids()?, s, p, o).count() as u64
            }
            Some(p) => {
                let graph = match p.graph {
                    GraphIds::One(g) => Some(g),
                    _ => None,
                };
                self.count_ids_raw(graph, p.subject, p.predicate, p.object)
            }
        })
    }

    /// How many quads match a pattern of ids, read off the index rather than
    /// scanned: graph, subject, predicate and object, or the leading ones of
    /// `GPOS`'s order - predicate, object - cost a few binary searches and
    /// `select1`. An object bound without its predicate or subject is counted
    /// one predicate of the graph at a time, a subject and object without the
    /// predicate one predicate of the subject at a time. `graph` `None` sums
    /// over every graph.
    pub fn count_ids(&self, graph: Option<u64>, subject: Option<u64>, predicate: Option<u64>, object: Option<u64>) -> Result<u64> {
        crate::remote::caught(|| Ok(self.count_ids_raw(graph, subject, predicate, object)))
    }

    pub(crate) fn count_ids_raw(&self, graph: Option<u64>, subject: Option<u64>, predicate: Option<u64>, object: Option<u64>) -> u64 {
        let in_graph = |g: u64| {
            if subject.is_none() && (predicate.is_some() || object.is_some()) {
                self.gpos().count(g, [predicate, object, subject])
            } else {
                self.gspo().count(g, [subject, predicate, object])
            }
        };
        match graph {
            Some(g) => in_graph(g),
            None => self.graph_ids_raw().map(in_graph).sum(),
        }
    }

    /// `COUNT(DISTINCT ?s)` over the quads of graph `graph` (an entity id):
    /// the length of its run in `GSPO`'s first level.
    pub fn distinct_subjects(&self, graph: u64) -> Result<u64> {
        crate::remote::caught(|| Ok(self.distinct_subjects_raw(graph)))
    }

    pub(crate) fn distinct_subjects_raw(&self, graph: u64) -> u64 {
        self.gspo().first_level_len(graph)
    }

    /// `COUNT(DISTINCT ?p)` over the quads of graph `graph`: the length of its
    /// run in `GPOS`'s first level.
    pub fn distinct_predicates(&self, graph: u64) -> Result<u64> {
        crate::remote::caught(|| Ok(self.distinct_predicates_raw(graph)))
    }

    pub(crate) fn distinct_predicates_raw(&self, graph: u64) -> u64 {
        self.gpos().first_level_len(graph)
    }

    /// Each predicate id of graph `graph` with how many quads have it, in id
    /// order - `SELECT ?p (COUNT(*) AS ?n) { ?s ?p ?o } GROUP BY ?p` - from
    /// `GPOS` alone, without reading a row.
    pub fn quads_by_predicate(&self, graph: u64) -> crate::store::Checked<impl Iterator<Item = (u64, u64)> + '_> {
        crate::store::Checked::new(|| self.quads_by_predicate_raw(graph))
    }

    pub(crate) fn quads_by_predicate_raw(&self, graph: u64) -> impl Iterator<Item = (u64, u64)> + '_ {
        self.gpos().first_level_counts(graph)
    }

    /// The ids of a pattern of terms; `None` when a bound term is not in the
    /// store, so that nothing matches.
    fn pattern_ids(
        &self,
        graph: Option<&Term>,
        subject: Option<&Term>,
        predicate: Option<&Term>,
        object: Option<&Term>,
    ) -> Result<Option<PatternIds>> {
        let default_graph = Term::iri(DEFAULT_GRAPH);
        let graph = graph.map(|g| if matches!(g, Term::Iri(i) if &**i == DEFAULT_GRAPH_NODE) { &default_graph } else { g });
        let mut ids = PatternIds::default();
        match graph {
            Some(Term::Iri(i)) if &**i == UNION_GRAPH => ids.graph = GraphIds::Union,
            Some(g) => match self.dictionary().locate(IdSpace::Entity, &self.to_storage(g)?)? {
                Some(id) => ids.graph = GraphIds::One(id),
                None => return Ok(None),
            },
            None => {}
        }
        for (term, space, slot) in [
            (subject, IdSpace::Entity, &mut ids.subject),
            (predicate, IdSpace::Predicate, &mut ids.predicate),
            (object, IdSpace::Object, &mut ids.object),
        ] {
            if let Some(term) = term {
                match self.dictionary().locate(space, &self.to_storage(term)?)? {
                    Some(id) => *slot = Some(id),
                    None => return Ok(None),
                }
            }
        }
        Ok(Some(ids))
    }

    /// A term as it leaves the store: its document-relative IRIs resolved
    /// against the base (`RelativeIRIResolver.storageToAbsolute`). What Jena
    /// does not resolve stays the reference it is.
    pub(crate) fn to_absolute(&self, term: Term) -> Term {
        match self.base() {
            Some(base) => absolute(base, term),
            None => term,
        }
    }

    /// A term as the store would hold it (`RelativeIRIResolver.absoluteToStorage`):
    /// an absolute IRI the store does not hold, which a relative IRI it holds
    /// resolves to against the base, becomes that relative IRI; so does a
    /// literal's datatype. Inside triple terms and sequences too. And an
    /// absolute IRI with `.` or `..` segments that the store does not hold is
    /// the IRI without them if the store holds that: a parser resolves every
    /// IRI it reads, and Jena's resolver removes them from an absolute one too
    /// (`<eXAMPLE://a/./b/../b/c>` is stored as `<eXAMPLE://a/b/c>`), as it does
    /// from a query's.
    pub(crate) fn to_storage(&self, term: &Term) -> Result<Term> {
        let term = match self.base() {
            Some(base) => self.storage(base, term)?,
            None => term.clone(),
        };
        if let Term::Iri(i) = &term {
            let dotted = |s: &str| s.contains("/./") || s.contains("/../") || s.ends_with("/.") || s.ends_with("/..");
            if has_scheme(i) && dotted(i.split(['?', '#']).next().unwrap_or("")) && !self.holds(&term)? {
                let resolved = Term::iri(iri::resolve_lenient(i, i));
                if self.holds(&resolved)? {
                    return Ok(resolved);
                }
            }
        }
        Ok(term)
    }

    fn storage(&self, base: &str, term: &Term) -> Result<Term> {
        Ok(match term {
            Term::Iri(i) if has_scheme(i) && !self.holds(term)? => {
                let mut found = None;
                for candidate in iri::storage_candidates(base, i) {
                    let relative = Term::iri(candidate);
                    if self.holds(&relative)? {
                        found = Some(relative);
                        break;
                    }
                }
                found.unwrap_or_else(|| term.clone())
            }
            Term::Literal(l) if l.language().is_none() && has_scheme(l.datatype()) && !self.holds(term)? => {
                let mut found = None;
                for candidate in iri::storage_candidates(base, l.datatype()) {
                    let relative = Term::Literal(Literal::typed(l.lexical(), candidate));
                    if self.holds(&relative)? {
                        found = Some(relative);
                        break;
                    }
                }
                found.unwrap_or_else(|| term.clone())
            }
            Term::Triple(t) => {
                Term::triple(self.storage(base, &t.subject)?, self.storage(base, &t.predicate)?, self.storage(base, &t.object)?)
            }
            Term::Sequence(elements) => {
                Term::Sequence(elements.iter().map(|e| e.as_ref().map(|t| self.storage(base, t)).transpose()).collect::<Result<_>>()?)
            }
            other => other.clone(),
        })
    }

    /// Whether the dictionary holds `term`, in any position: the reference's
    /// test before it rewrites a term (`BeakGraph.storedTerm`).
    fn holds(&self, term: &Term) -> Result<bool> {
        let dictionary = self.dictionary();
        Ok(match term {
            Term::Iri(_) | Term::Blank(_) => {
                dictionary.locate(IdSpace::Entity, term)?.is_some() || dictionary.locate(IdSpace::Predicate, term)?.is_some()
            }
            _ => dictionary.locate(IdSpace::Object, term)?.is_some(),
        })
    }
}

/// `term` with its relative IRIs resolved against `base`, as a term, inside
/// triple terms and sequences, and as a literal's datatype.
fn absolute(base: &str, term: Term) -> Term {
    let resolve =
        |reference: &str| -> std::sync::Arc<str> { iri::resolve_checked(base, reference).map_or_else(|_| reference.into(), Into::into) };
    match term {
        Term::Iri(i) if !has_scheme(&i) => Term::Iri(resolve(&i)),
        Term::Literal(l) if l.language().is_none() && !has_scheme(l.datatype()) => {
            Term::Literal(Literal::typed(l.lexical(), resolve(l.datatype())))
        }
        Term::Triple(t) => {
            let t = *t;
            Term::triple(absolute(base, t.subject), absolute(base, t.predicate), absolute(base, t.object))
        }
        Term::Sequence(elements) => Term::Sequence(elements.into_iter().map(|e| e.map(|t| absolute(base, t))).collect()),
        other => other,
    }
}

/// The quads that match a pattern of terms. See [`BeakGraph::quads_matching`].
pub struct QuadsMatching<'a> {
    bg: &'a BeakGraph,
    ids: Box<dyn Iterator<Item = QuadIds> + 'a>,
    /// The name every quad is given in the union graph.
    union: Option<Term>,
    /// The terms of the last graph, subject and predicate, by id: consecutive
    /// quads share them.
    last: [Option<(u64, Term)>; 3],
}

impl std::fmt::Debug for QuadsMatching<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("QuadsMatching").field("union", &self.union).finish_non_exhaustive()
    }
}

impl QuadsMatching<'_> {
    fn term(&mut self, slot: usize, space: IdSpace, id: u64) -> Result<Term> {
        if let Some((last, term)) = &self.last[slot] {
            if *last == id {
                return Ok(term.clone());
            }
        }
        let term = self.bg.to_absolute(self.bg.dictionary().term_raw(space, id)?);
        self.last[slot] = Some((id, term.clone()));
        Ok(term)
    }

    fn quad(&mut self, ids: QuadIds) -> Result<Quad> {
        Ok(Quad {
            graph: match &self.union {
                Some(name) => name.clone(),
                None => self.term(0, IdSpace::Entity, ids.graph)?,
            },
            subject: self.term(1, IdSpace::Entity, ids.subject)?,
            predicate: self.term(2, IdSpace::Predicate, ids.predicate)?,
            object: self.bg.to_absolute(self.bg.dictionary().term_raw(IdSpace::Object, ids.object)?),
        })
    }
}

impl Iterator for QuadsMatching<'_> {
    type Item = Result<Quad>;

    fn next(&mut self) -> Option<Result<Quad>> {
        // A remote read that fails is an error, and the end.
        match crate::remote::caught(|| Ok(self.ids.next().map(|ids| self.quad(ids)))) {
            Ok(quad) => quad,
            Err(e) => {
                self.ids = Box::new(std::iter::empty());
                Some(Err(e))
            }
        }
    }
}
