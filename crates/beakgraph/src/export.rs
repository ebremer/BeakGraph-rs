//! Writing a store back out as RDF.
//!
//! Every syntax streams straight off the `GSPO` index: graph after graph in id
//! order, each in subject, predicate, object order - the order, and the bytes,
//! of the reference's `-export NT|NQ|TTL|TRIG`.

use std::borrow::Cow;
use std::cell::Cell;
use std::fmt::Write as _;
use std::io::Write;

use crate::dict::IdSpace;
use crate::store::BeakGraph;
use crate::term::{Term, has_scheme};
use crate::{Error, Result, iri};

mod java;
mod jsonld;
mod rdfxml;
mod turtle;
mod xmlchar;

#[cfg(feature = "sparql")]
pub(crate) use jsonld::{graph_mem_fast_order, hash_set_order};
pub use jsonld::{write_graph_jsonld, write_jsonld};
pub use rdfxml::write_graph_rdfxml;
#[doc(hidden)]
pub use turtle::jena_str_of_triple;
pub use turtle::{write_turtle, write_turtle_pretty, write_turtle_stream};

/// The graph the writers keep VoID statistics in (SPEC §10.1).
pub const VOID_GRAPH: &str = "urn:x-beakgraph:void";
/// The graph of the spatial index (SPEC §10.2).
pub const SPATIAL_GRAPH: &str = "urn:x-beakgraph:Spatial";
/// The prefix of the spatial grid-tile graphs.
pub const GRID_GRAPH_PREFIX: &str = "urn:x-beakgraph:grid:";

/// Whether `graph` is one of the graphs a writer derives - statistics, the
/// spatial index and its tiles - which an export leaves out.
pub fn is_metadata_graph(graph: &Term) -> bool {
    matches!(graph, Term::Iri(i) if &**i == VOID_GRAPH || &**i == SPATIAL_GRAPH || i.starts_with(GRID_GRAPH_PREFIX))
}

/// What an export wrote.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct Exported {
    /// Statements written.
    pub quads: u64,
    /// Graphs written, the default graph among them when it has any statement.
    pub graphs: u64,
    /// Whether any statement was outside the default graph.
    pub named_graphs: bool,
    /// Whether a document-relative IRI was written as it is stored, for want
    /// of a base to resolve it against (Turtle and TriG only: the line-based
    /// syntaxes refuse one).
    pub relative_iris: bool,
}

/// The IRIs an export writes: a document-relative one resolved against the
/// base when there is one, else kept as stored, and noted.
struct Resolver<'a> {
    base: Option<&'a str>,
    unresolved: Cell<bool>,
}

impl<'a> Resolver<'a> {
    fn new(base: Option<&'a str>) -> Self {
        Resolver { base, unresolved: Cell::new(false) }
    }

    fn map<'i>(&self, iri: &'i str) -> Cow<'i, str> {
        if has_scheme(iri) {
            return Cow::Borrowed(iri);
        }
        match self.base {
            // As the reference resolves: by Jena's rules, and what Jena does
            // not take for an IRI stays the reference it is.
            Some(base) => iri::resolve_checked(base, iri).map_or(Cow::Borrowed(iri), Cow::Owned),
            None => {
                self.unresolved.set(true);
                Cow::Borrowed(iri)
            }
        }
    }
}

/// Writes terms in N-Triples syntax, relative IRIs resolved against a base.
struct TermText<'a> {
    iris: Resolver<'a>,
}

impl TermText<'_> {
    /// `term` appended to `out`. A relative IRI without a base to resolve it
    /// against is an error: the line-based syntaxes cannot carry one.
    fn write(&self, term: &Term, out: &mut String) -> Result<()> {
        term.write_nt(out, &|i: &str| self.iris.map(i)).expect("writing to a String does not fail");
        if self.iris.unresolved.get() {
            return Err(Error::invalid(
                "the store holds document-relative IRIs, which N-Triples and N-Quads cannot carry: pass -base <URL the store is served from> to resolve them",
            ));
        }
        Ok(())
    }
}

/// Writes the store as N-Quads - as N-Triples when `quads` is false, the
/// graph names left out. Relative IRIs are resolved against `base`; without
/// one, a store that holds any cannot be written in these syntaxes.
pub fn write_lines(bg: &BeakGraph, out: impl Write, quads: bool, base: Option<&str>) -> Result<Exported> {
    crate::remote::caught(|| lines(bg, out, quads, base))
}

fn lines(bg: &BeakGraph, mut out: impl Write, quads: bool, base: Option<&str>) -> Result<Exported> {
    let text = TermText { iris: Resolver::new(base) };
    let dictionary = bg.dictionary();
    let mut exported = Exported::default();
    let mut line = String::new();
    // The subject and predicate of consecutive rows repeat: keep their text.
    let mut subject_text = String::new();
    let (mut predicate, mut predicate_text) = (0u64, String::new());
    for g in bg.graph_ids_raw() {
        let graph = dictionary.entity(g)?;
        if is_metadata_graph(&graph) {
            continue;
        }
        let mut graph_text = String::new();
        if !graph.is_default_graph() && quads {
            graph_text.push(' ');
            text.write(&graph, &mut graph_text)?;
        }
        let mut any = false;
        let mut subject = 0u64;
        for ids in bg.quad_ids_raw(g, None, None, None) {
            if ids.subject != subject {
                subject = ids.subject;
                subject_text.clear();
                text.write(&dictionary.term(IdSpace::Entity, subject)?, &mut subject_text)?;
                predicate = 0;
            }
            if ids.predicate != predicate {
                predicate = ids.predicate;
                predicate_text.clear();
                text.write(&dictionary.term(IdSpace::Predicate, predicate)?, &mut predicate_text)?;
            }
            line.clear();
            line.push_str(&subject_text);
            line.push(' ');
            line.push_str(&predicate_text);
            line.push(' ');
            text.write(&dictionary.term(IdSpace::Object, ids.object)?, &mut line)?;
            let _ = writeln!(line, "{graph_text} .");
            out.write_all(line.as_bytes())?;
            exported.quads += 1;
            any = true;
        }
        if any {
            exported.graphs += 1;
            exported.named_graphs |= !graph.is_default_graph();
        }
    }
    out.flush()?;
    Ok(exported)
}

/// Whether the store holds any statement outside the default graph and the
/// derived metadata graphs: what makes an export of triples one of quads.
pub fn has_named_graphs(bg: &BeakGraph) -> Result<bool> {
    crate::remote::caught(|| named_graphs(bg))
}

fn named_graphs(bg: &BeakGraph) -> Result<bool> {
    for graph in bg.graphs() {
        let graph = graph?;
        if !graph.is_default_graph() && !is_metadata_graph(&graph) {
            return Ok(true);
        }
    }
    Ok(false)
}
