//! An open store: the dictionary, the two indexes and the role lists (SPEC §4).

use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::{Arc, RwLock};

use crate::bits::IdSeq;
use crate::container::{Container, Group, Store};
use crate::dict::{Dictionary, IdSpace, id_seq};
use crate::index::{Bound, Index, Position, Scan};
use crate::order::TermOrder;
use crate::term::{DEFAULT_GRAPH, DEFAULT_GRAPH_NODE, Quad, Term, UNION_GRAPH, has_scheme};
use crate::{Error, Result, iri};

/// The format version the writers stamp a store with when rdf-array is on
/// (SPEC §4.1): 7, or [`ARRAYS_ONLY_FORMAT_VERSION`]. With it off, the default,
/// [`NO_RDF_ARRAY_FORMAT_VERSION`]. On or off, [`TIMELINE_FORMAT_VERSION`] for
/// a store that needs it.
pub const FORMAT_VERSION: u32 = 7;

/// The format version the writers stamp a store with when rdf-array is off:
/// it then holds no sequence, so it has v6's shape, and builds before v7 read
/// it (SPEC §4.1).
pub const NO_RDF_ARRAY_FORMAT_VERSION: u32 = 6;

/// The format version of a store that holds sequences only in `/.BG/arrays`
/// (`-arrays-only`, SPEC §4.1, §7.6e).
pub const ARRAYS_ONLY_FORMAT_VERSION: u32 = 8;

/// The format version of a store that holds dates or times of several
/// timezones that the order of the versions before goes round in a circle on:
/// its terms are in the order [`crate::order::TermOrder::Timeline`]. It may
/// hold sequences, and sequences only in the arrays, or none.
pub const TIMELINE_FORMAT_VERSION: u32 = 9;

/// The newest format version this build reads (SPEC §4.1).
pub const MAX_FORMAT_VERSION: u32 = TIMELINE_FORMAT_VERSION;

/// The name of the dictionary group.
pub const DICTIONARY: &str = "dictionary";

/// A quad as ids: an entity id for the graph and for the subject, a predicate
/// id, and an object-space id (SPEC §7.1).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct QuadIds {
    /// The graph's entity id.
    pub graph: u64,
    /// The subject's entity id.
    pub subject: u64,
    /// The predicate's id.
    pub predicate: u64,
    /// The object's id in the object space.
    pub object: u64,
}

/// A BeakGraph store, open for reading.
///
/// A clone is the same open store, which it costs next to nothing to make:
/// what was read of it and is kept for the next one that asks is shared,
/// while the base ([`BeakGraph::set_base`]) and how queries are read
/// ([`BeakGraph::set_rdf_array`], `set_query_stack`) are each one's own.
///
/// ```
/// use beakgraph::BeakGraph;
///
/// let here = BeakGraph::open("../../testdata/appendix_a/appendixA.h5")?;
/// let there = here.clone().with_base("http://example.org/doc")?;
/// assert_eq!((here.base(), there.base()), (None, Some("http://example.org/doc")));
/// assert_eq!(here.num_quads(), there.num_quads());
/// # Ok::<_, beakgraph::Error>(())
/// ```
#[derive(Clone, Debug)]
pub struct BeakGraph {
    /// What its clones share.
    open: Arc<Open>,
    /// The URL the store is served from, against which its document-relative
    /// IRIs are resolved on the way out (and named on the way in).
    base: Option<Box<str>>,
    /// Whether a query may spell sequences (SPARQL-array).
    rdf_array: bool,
    /// The stack a query has, in bytes.
    #[cfg(feature = "sparql")]
    query_stack: usize,
}

/// A store's own parts, and what was read of it: the same whatever its base.
#[derive(Debug)]
struct Open {
    container: Container,
    format_version: u32,
    num_quads: i64,
    dictionary: Dictionary,
    gspo: Index,
    gpos: Index,
    graphs: Option<IdSeq>,
    subjects: Option<IdSeq>,
    objects: Option<IdSeq>,
    /// The graphs each predicate is in, and each predicate with an object: where a read of
    /// several graphs looks.
    holders: Holders,
    /// What the query planner read of the store's counts, kept for the next
    /// query, as the reference keeps its `PredicateFigures`.
    #[cfg(feature = "sparql")]
    planning: crate::sparql::Planning,
}

impl BeakGraph {
    /// Opens the store at `path`: an HDF5 file, a Zarr directory store or a
    /// Zarr ZIP archive, told apart by what is there. An `http:` URL is a
    /// store read in place by range requests ([`crate::remote`]), whose base
    /// is the URL (without its query) unless one is set: its relative IRIs
    /// resolve against where it is served from, as the reference resolves them.
    ///
    /// ```
    /// use beakgraph::BeakGraph;
    ///
    /// // One store in each container, as the reference wrote it: the same quads.
    /// for name in ["appendixA.h5", "appendixA.zarr", "appendixA.zarr.zip"] {
    ///     let bg = BeakGraph::open(format!("../../testdata/appendix_a/{name}"))?;
    ///     assert_eq!(bg.num_quads(), 24);
    /// }
    /// # Ok::<_, beakgraph::Error>(())
    /// ```
    pub fn open(path: impl AsRef<Path>) -> Result<Self> {
        let path = path.as_ref();
        crate::remote::caught(|| {
            let store = Store::open(path)?;
            let url = path.to_str().filter(|p| crate::remote::is_url(p)).and_then(crate::remote::http::Url::parse);
            let url = url.map(|url| url.without_query());
            let named = || url.clone().unwrap_or_else(|| path.display().to_string());
            let mut bg = Self::from_group(store.store_group()?, store.container()).map_err(|e| annotate(e, &named()))?;
            if let Some(url) = &url {
                bg.set_base(Some(url))?;
            }
            Ok(bg)
        })
    }

    /// Opens a store held in memory: the bytes of an HDF5 file or of a Zarr
    /// ZIP archive (a Zarr directory store is no single file).
    pub fn from_bytes(bytes: Vec<u8>) -> Result<Self> {
        let store = Store::from_bytes(bytes, "(in memory)")?;
        Self::from_group(store.store_group()?, store.container())
    }

    /// Opens the HDF5 store whose bytes `blocks` gives, read in place as they
    /// are needed; `name` is for messages. A block that cannot be read is the
    /// error of the call that needed it.
    ///
    /// ```
    /// use std::sync::Arc;
    /// use beakgraph::{BeakGraph, Blocks};
    ///
    /// struct InMemory(Vec<u8>);
    /// impl Blocks for InMemory {
    ///     fn len(&self) -> u64 {
    ///         self.0.len() as u64
    ///     }
    ///     fn block_size(&self) -> u64 {
    ///         4096
    ///     }
    ///     fn block(&self, index: u64) -> std::io::Result<Arc<[u8]>> {
    ///         let start = index as usize * 4096;
    ///         Ok(self.0[start..(start + 4096).min(self.0.len())].into())
    ///     }
    /// }
    ///
    /// let bytes = std::fs::read("../../testdata/appendix_a/appendixA.h5").unwrap();
    /// let bg = BeakGraph::open_blocks(Arc::new(InMemory(bytes)), "appendixA.h5")?;
    /// assert_eq!(bg.num_quads(), 24);
    /// assert_eq!(bg.quads_matching(None, None, None, None)?.count(), BeakGraph::open("../../testdata/appendix_a/appendixA.h5")?.quads_matching(None, None, None, None)?.count());
    /// # Ok::<_, beakgraph::Error>(())
    /// ```
    pub fn open_blocks(blocks: Arc<dyn crate::remote::Blocks>, name: &str) -> Result<Self> {
        crate::remote::caught(|| {
            let store = Store::open_blocks(blocks, name)?;
            Self::from_group(store.store_group()?, store.container()).map_err(|e| annotate(e, name))
        })
    }

    /// How many terms each of the dictionary's caches keeps (1,048,576 unless
    /// set): fewer where many stores are open at once. What they hold is
    /// dropped. A store's clones share them.
    pub fn set_cached_terms(&mut self, terms: u64) {
        self.open.dictionary.set_cached_terms(terms);
    }

    /// Opens the store in `bg`, the `.BG` group of an open container.
    #[doc(hidden)]
    pub fn from_group(bg: &Group, container: Container) -> Result<Self> {
        // A file with no formatVersion attribute is version 1 (SPEC §4.1).
        let format_version = if bg.has_attr("formatVersion") { bg.int_attr("formatVersion")? } else { 1 };
        if format_version > MAX_FORMAT_VERSION as i64 {
            return Err(Error::unsupported(format!(
                "format version {format_version} is newer than this build supports ({MAX_FORMAT_VERSION}). Upgrade BeakGraph."
            )));
        }
        if format_version < 1 {
            return Err(Error::format(format!("formatVersion {format_version} on '{}'", bg.path())));
        }
        let format_version = format_version as u32;
        let num_quads = if bg.has_attr("numQuads") { bg.int_attr("numQuads")? } else { 0 };
        let dictionary_group = bg
            .group(DICTIONARY)
            .ok_or_else(|| Error::format(format!("'{}' has no '{DICTIONARY}' group (SPECIFICATIONS.md §4)", bg.path())))?;
        let dictionary = Dictionary::open_with(dictionary_group, bg.group(crate::arrays::ARRAYS), TermOrder::of_version(format_version))?;
        let index = |name: &'static str, order: [Position; 3]| -> Result<Index> {
            match bg.group(name) {
                Some(group) => Index::open(group, name, order, format_version),
                // A conformant store holds both index groups (SPEC §8).
                None if dictionary.is_empty() => Index::open(&Group::default(), name, order, format_version),
                None => Err(Error::format(format!(
                    "'{}' has no '{name}' index; a store holds both GSPO and GPOS (SPECIFICATIONS.md §8)",
                    bg.path()
                ))),
            }
        };
        let gspo = index("GSPO", [Position::S, Position::P, Position::O])?;
        let gpos = index("GPOS", [Position::P, Position::O, Position::S])?;
        if !dictionary.is_empty() && (gspo.levels().is_none() != gpos.levels().is_none()) {
            return Err(Error::format("one of the indexes GSPO and GPOS has rows and the other has none (SPECIFICATIONS.md §8)"));
        }
        let open = Open {
            container,
            format_version,
            num_quads,
            graphs: id_seq(dictionary_group, "graphs")?,
            subjects: id_seq(dictionary_group, "subjects")?,
            objects: id_seq(dictionary_group, "objects")?,
            dictionary,
            gspo,
            gpos,
            holders: Holders::default(),
            #[cfg(feature = "sparql")]
            planning: Default::default(),
        };
        Ok(BeakGraph {
            open: Arc::new(open),
            base: None,
            rdf_array: false,
            #[cfg(feature = "sparql")]
            query_stack: crate::sparql::QUERY_STACK,
        })
    }

    /// Sets the URL the store is served from, or none. With a base, every
    /// term this API gives out has its document-relative IRIs resolved
    /// against it - as a term, inside triple terms and sequences, and as a
    /// literal's datatype - and a term given to it that names a stored
    /// relative IRI by its absolute form finds it, as the reference's
    /// dataset does. The id-level API ([`BeakGraph::dictionary`],
    /// [`BeakGraph::quad_ids`]) is the store's own form, always.
    ///
    /// A base must be an absolute IRI.
    pub fn set_base(&mut self, base: Option<&str>) -> Result<()> {
        if let Some(base) = base {
            if !has_scheme(base) {
                return Err(Error::invalid(format!("a base must be an absolute IRI: <{base}>")));
            }
            if let Some(why) = iri::jena_syntax_error(base) {
                return Err(Error::invalid(format!("not a usable base IRI: <{base}>: {why}")));
            }
        }
        self.base = base.map(Into::into);
        Ok(())
    }

    /// The store with `base` as its base: see [`BeakGraph::set_base`].
    pub fn with_base(mut self, base: &str) -> Result<Self> {
        self.set_base(Some(base))?;
        Ok(self)
    }

    /// The URL the store is served from, if it was given one.
    pub fn base(&self) -> Option<&str> {
        self.base.as_deref()
    }

    /// Whether the queries parsed for this store ([`BeakGraph::parse_query`])
    /// are read as SPARQL-array: a collection `( 1 ?x )` a sequence pattern,
    /// `UNNEST`, `SEQ`, `s[i]` and the rest. Off, the default, they are
    /// SPARQL: a collection is an `rdf:first` / `rdf:rest` list, and the rest
    /// of SPARQL-array an error. What is read of the store is the same: the
    /// sequences it holds are given out either way.
    ///
    /// [`BeakGraph::parse_query`]: #method.parse_query
    pub fn set_rdf_array(&mut self, on: bool) {
        self.rdf_array = on;
    }

    /// The store with rdf-array on or off: see [`BeakGraph::set_rdf_array`].
    pub fn with_rdf_array(mut self, on: bool) -> Self {
        self.set_rdf_array(on);
        self
    }

    /// Whether queries are read as SPARQL-array ([`BeakGraph::set_rdf_array`]).
    pub fn rdf_array(&self) -> bool {
        self.rdf_array
    }

    /// How much stack, in bytes, the threads that parse and evaluate this
    /// store's queries have: [`QUERY_STACK`](crate::sparql::QUERY_STACK)
    /// unless it is said here. A thread that runs out of stack ends the
    /// process, so a query so deep that it may - some 200 brackets within one
    /// another in 2 MiB, 400 `UNION`s or `OPTIONAL`s one after the other, 650
    /// triple patterns in a block; as many times more as the stack is larger,
    /// and an eighth as many in a debug build, whose frames are larger - is an
    /// error. For deeper ones, use threads of more
    /// (`std::thread::Builder::stack_size`) and say so. Those a query is split
    /// among are given as much.
    #[cfg(feature = "sparql")]
    pub fn set_query_stack(&mut self, bytes: usize) {
        self.query_stack = bytes;
    }

    /// The store with a stack for its queries: see [`BeakGraph::set_query_stack`].
    #[cfg(feature = "sparql")]
    pub fn with_query_stack(mut self, bytes: usize) -> Self {
        self.set_query_stack(bytes);
        self
    }

    /// The stack its queries have, in bytes ([`BeakGraph::set_query_stack`]).
    #[cfg(feature = "sparql")]
    pub fn query_stack(&self) -> usize {
        self.query_stack
    }

    /// The container the store was opened from.
    pub fn container(&self) -> Container {
        self.open.container
    }

    /// The store's format version (SPEC §4.1).
    pub fn format_version(&self) -> u32 {
        self.open.format_version
    }

    /// The count of source quads the writer recorded: before deduplication,
    /// and without any injected metadata (SPEC §9.6). Informational.
    pub fn num_quads(&self) -> i64 {
        self.open.num_quads
    }

    /// Whether the store holds nothing (SPEC §7.9).
    pub fn is_empty(&self) -> bool {
        self.open.dictionary.is_empty()
    }

    /// What the query planner read of the store's counts.
    #[cfg(feature = "sparql")]
    pub(crate) fn planning(&self) -> &crate::sparql::Planning {
        &self.open.planning
    }

    /// The dictionary.
    pub fn dictionary(&self) -> &Dictionary {
        &self.open.dictionary
    }

    /// The `GSPO` index.
    #[doc(hidden)]
    pub fn gspo(&self) -> &Index {
        &self.open.gspo
    }

    /// The `GPOS` index.
    #[doc(hidden)]
    pub fn gpos(&self) -> &Index {
        &self.open.gpos
    }

    /// The entity ids used as a graph name, ascending (SPEC §7.8). The default
    /// graph's sentinel is among them like any other name.
    pub fn graph_ids(&self) -> Checked<impl Iterator<Item = u64> + '_> {
        Checked::new(|| self.graph_ids_raw())
    }

    /// [`BeakGraph::graph_ids`], a failed remote read a panic ([`crate::remote`]).
    pub(crate) fn graph_ids_raw(&self) -> impl Iterator<Item = u64> + '_ {
        self.open.graphs.iter().flat_map(IdSeq::iter)
    }

    /// The entity id of the default graph's name, [`DEFAULT_GRAPH`], if the
    /// store holds that name.
    pub fn default_graph_id(&self) -> Result<Option<u64>> {
        self.open.dictionary.locate(IdSpace::Entity, &Term::iri(DEFAULT_GRAPH))
    }

    /// The ids of the named graphs, ascending: every graph but the default
    /// graph, under either of its names, and a graph named
    /// [`UNION_GRAPH`], a name that stands for the union of the others (the
    /// reference's `BGDatasetGraph.listGraphNodes`).
    pub fn named_graph_ids(&self) -> Result<Vec<u64>> {
        crate::remote::caught(|| {
            let mut sentinels = Vec::with_capacity(3);
            for name in [DEFAULT_GRAPH, DEFAULT_GRAPH_NODE, UNION_GRAPH] {
                sentinels.extend(self.open.dictionary.locate(IdSpace::Entity, &Term::iri(name))?);
            }
            Ok(self.graph_ids_raw().filter(|g| !sentinels.contains(g)).collect())
        })
    }

    /// The entity ids used as a subject, ascending.
    pub fn subject_ids(&self) -> Checked<impl Iterator<Item = u64> + '_> {
        Checked::new(|| self.subject_ids_raw())
    }

    pub(crate) fn subject_ids_raw(&self) -> impl Iterator<Item = u64> + '_ {
        self.open.subjects.iter().flat_map(IdSeq::iter)
    }

    /// How many distinct terms the store uses as an object, in any graph.
    pub fn distinct_objects(&self) -> u64 {
        self.open.objects.as_ref().map_or(0, IdSeq::len)
    }

    /// The object-space ids used as an object, ascending.
    pub fn object_ids(&self) -> Checked<impl Iterator<Item = u64> + '_> {
        Checked::new(|| self.object_ids_raw())
    }

    pub(crate) fn object_ids_raw(&self) -> impl Iterator<Item = u64> + '_ {
        self.open.objects.iter().flat_map(IdSeq::iter)
    }

    /// The graph names, in id order, resolved against the base if there is one.
    pub fn graphs(&self) -> impl Iterator<Item = Result<Term>> + '_ {
        self.graph_ids().map(|id| id.and_then(|id| self.open.dictionary.entity(id)).map(|t| self.to_absolute(t)))
    }

    /// The quads of graph `graph` whose subject, predicate and object are the
    /// ids given; `None` is a variable. Ids are those of SPEC §7.1: entity ids
    /// for graph and subject, a predicate id, an object-space id.
    ///
    /// The index is chosen by which positions are bound (SPEC §8.5): `GSPO`
    /// when the subject is, `GPOS` when the predicate is and the subject is
    /// not; a pattern that binds only the object is one `GPOS` probe for each
    /// predicate of the graph; one that binds nothing scans the graph in
    /// `GSPO` order.
    pub fn quad_ids(&self, graph: u64, subject: Option<u64>, predicate: Option<u64>, object: Option<u64>) -> Checked<QuadIdIter<'_>> {
        Checked::new(|| self.quad_ids_raw(graph, subject, predicate, object))
    }

    pub(crate) fn quad_ids_raw(&self, graph: u64, subject: Option<u64>, predicate: Option<u64>, object: Option<u64>) -> QuadIdIter<'_> {
        self.quad_ids_within_raw(graph, subject, predicate, object.into())
    }

    /// [`BeakGraph::quad_ids`] with the object an id, a range of ids or a
    /// variable: a range of ids is a range of rows under the subject or the
    /// predicate, so `?s <p> ?o` with `?o` in a range reads only those rows.
    pub fn quad_ids_within(&self, graph: u64, subject: Option<u64>, predicate: Option<u64>, object: Bound) -> Checked<QuadIdIter<'_>> {
        Checked::new(|| self.quad_ids_within_raw(graph, subject, predicate, object))
    }

    pub(crate) fn quad_ids_within_raw(&self, graph: u64, subject: Option<u64>, predicate: Option<u64>, object: Bound) -> QuadIdIter<'_> {
        let through_gpos = subject.is_none() && (predicate.is_some() || object != Bound::Any);
        let scan = if through_gpos {
            self.open.gpos.scan_within(graph, [predicate.into(), object, Bound::Any])
        } else {
            self.open.gspo.scan_within(graph, [subject.into(), predicate.into(), object])
        };
        QuadIdIter { graph, through_gpos, scan }
    }

    /// The `GSPO` first-level rows of graph `graph`: its subjects' rows.
    #[cfg_attr(not(feature = "sparql"), allow(dead_code))]
    pub(crate) fn gspo_run(&self, graph: u64) -> std::ops::Range<u64> {
        self.open.gspo.graph_run(graph)
    }

    /// The quads of graph `graph` under the `GSPO` first-level rows `rows`
    /// (a part of [`BeakGraph::gspo_run`]), nothing bound.
    #[cfg_attr(not(feature = "sparql"), allow(dead_code))]
    pub(crate) fn quad_ids_rows(&self, graph: u64, rows: std::ops::Range<u64>) -> QuadIdIter<'_> {
        QuadIdIter { graph, through_gpos: false, scan: self.open.gspo.scan_rows(rows) }
    }

    /// The terms of a quad of ids, resolved against the base if there is one.
    pub fn quad(&self, ids: QuadIds) -> Result<Quad> {
        // Each term is read inside `caught` (`Dictionary::term`).
        let term = |space, id| self.open.dictionary.term(space, id).map(|t| self.to_absolute(t));
        Ok(Quad {
            graph: term(IdSpace::Entity, ids.graph)?,
            subject: term(IdSpace::Entity, ids.subject)?,
            predicate: term(IdSpace::Predicate, ids.predicate)?,
            object: term(IdSpace::Object, ids.object)?,
        })
    }

    /// The triples a pattern matches in the graphs `graphs`, each once though
    /// several of the graphs hold it: their RDF merge, the set the SPARQL
    /// union graph and a `FROM` list read (the reference's
    /// `HDF5Reader.readUnion`). A quad's graph is the first of `graphs` that
    /// holds its triple. Graph after graph, so a triple seen is remembered
    /// until the scan ends.
    pub fn union_quad_ids(
        &self,
        graphs: Vec<u64>,
        subject: Option<u64>,
        predicate: Option<u64>,
        object: Option<u64>,
    ) -> Checked<UnionQuadIds<'_>> {
        Checked::new(|| self.union_quad_ids_raw(graphs, subject, predicate, object))
    }

    pub(crate) fn union_quad_ids_raw(
        &self,
        graphs: Vec<u64>,
        subject: Option<u64>,
        predicate: Option<u64>,
        object: Option<u64>,
    ) -> UnionQuadIds<'_> {
        self.union_quad_ids_within_raw(graphs, subject, predicate, object.into())
    }

    /// [`BeakGraph::union_quad_ids`] with the object as [`BeakGraph::quad_ids_within`] takes it.
    pub fn union_quad_ids_within(
        &self,
        graphs: Vec<u64>,
        subject: Option<u64>,
        predicate: Option<u64>,
        object: Bound,
    ) -> Checked<UnionQuadIds<'_>> {
        Checked::new(|| self.union_quad_ids_within_raw(graphs, subject, predicate, object))
    }

    pub(crate) fn union_quad_ids_within_raw(
        &self,
        graphs: Vec<u64>,
        subject: Option<u64>,
        predicate: Option<u64>,
        object: Bound,
    ) -> UnionQuadIds<'_> {
        let mut graphs = graphs;
        // Only the graphs that hold the predicate - with the object, when it is one id: a graph
        // without it matches nothing, and the others keep their order. A store without a `GPOS`
        // or a list of its graphs tells none apart.
        let told = self.open.gpos.levels().is_some() && self.open.graphs.is_some();
        if let (true, Some(p)) = (told && graphs.len() > 1, predicate) {
            let holders = match object {
                Bound::Is(o) => self.graphs_with_predicate_object(p, o),
                _ => self.graphs_with_predicate(p),
            };
            graphs.retain(|g| holders.binary_search(g).is_ok());
        }
        // One graph has nothing to remove.
        let dedupe = graphs.len() > 1;
        UnionQuadIds {
            bg: self,
            graphs: graphs.into_iter(),
            current: None,
            pattern: (subject, predicate, object),
            dedupe,
            seen: HashSet::new(),
        }
    }

    /// The stored graphs whose `GPOS` holds predicate `p`, ascending: one
    /// binary search a graph, once a predicate for the store's lifetime
    /// (`HDF5Reader.graphsWithPredicate`).
    fn graphs_with_predicate(&self, p: u64) -> Arc<[u64]> {
        if let Some(kept) = self.open.holders.predicates.read().unwrap_or_else(|e| e.into_inner()).get(&p) {
            return Arc::clone(kept);
        }
        let graphs: Arc<[u64]> = crate::memory::uncounted(|| {
            let mut graphs: Vec<u64> = self.graph_ids_raw().filter(|&g| self.open.gpos.count(g, [Some(p), None, None]) > 0).collect();
            graphs.sort_unstable();
            graphs.into()
        });
        self.open.holders.predicates.write().unwrap_or_else(|e| e.into_inner()).insert(p, Arc::clone(&graphs));
        graphs
    }

    /// Of [`BeakGraph::graphs_with_predicate`], those whose `GPOS` holds
    /// object `o` under `p`, kept for up to [`HOLDER_PAIRS`] pairs
    /// (`HDF5Reader.graphsWithPredicateObject`): OKN's `rdf:type` is in all its
    /// graphs, a type in one.
    fn graphs_with_predicate_object(&self, p: u64, o: u64) -> Arc<[u64]> {
        if let Some(kept) = self.open.holders.pairs.read().unwrap_or_else(|e| e.into_inner()).get(&(p, o)) {
            return Arc::clone(kept);
        }
        let holders = self.graphs_with_predicate(p);
        let holds = |&g: &u64| self.open.gpos.count(g, [Some(p), Some(o), None]) > 0;
        let graphs: Arc<[u64]> = crate::memory::uncounted(|| holders.iter().copied().filter(holds).collect());
        let mut pairs = self.open.holders.pairs.write().unwrap_or_else(|e| e.into_inner());
        if pairs.len() < HOLDER_PAIRS {
            pairs.insert((p, o), Arc::clone(&graphs));
        }
        graphs
    }

    /// Every quad of the store as ids: graph after graph in id order, each in `GSPO` order.
    pub fn all_quad_ids(&self) -> Checked<impl Iterator<Item = QuadIds> + '_> {
        Checked::new(|| self.all_quad_ids_raw())
    }

    pub(crate) fn all_quad_ids_raw(&self) -> impl Iterator<Item = QuadIds> + '_ {
        self.graph_ids_raw().flat_map(move |g| self.quad_ids_raw(g, None, None, None))
    }
}

/// The pairs of a predicate and an object whose graphs a store keeps: a
/// query names few, but each row's value set in a pattern is one more
/// (`HDF5Reader.MAX_PAIRS`).
const HOLDER_PAIRS: usize = 1 << 16;

/// The stored graphs a predicate, or a predicate with an object, is in -
/// ascending ids, kept while the store is open, as the reference keeps them:
/// a read of several graphs - the union graph, a `FROM` list - looks in
/// those alone, where it made an index lookup in every graph once a row.
#[derive(Debug, Default)]
struct Holders {
    predicates: RwLock<HashMap<u64, GraphIds>>,
    pairs: RwLock<HashMap<(u64, u64), GraphIds>>,
}

/// Graph ids, ascending, shared by the reads that look in them.
type GraphIds = Arc<[u64]>;

/// The values of an iterator over a store, each a `Result`: a remote read
/// that fails ([`crate::remote`]) is an `Err`, and the last item. Over a local
/// store every item is `Ok`.
#[derive(Debug)]
pub struct Checked<I> {
    inner: Option<I>,
    error: Option<Error>,
}

impl<I> Checked<I> {
    /// The iterator `make` makes, made inside [`crate::remote::caught`].
    pub(crate) fn new(make: impl FnOnce() -> I) -> Self {
        match crate::remote::caught(|| Ok(make())) {
            Ok(inner) => Checked { inner: Some(inner), error: None },
            Err(e) => Checked { inner: None, error: Some(e) },
        }
    }
}

impl<I: Iterator> Iterator for Checked<I> {
    type Item = Result<I::Item>;

    fn next(&mut self) -> Option<Result<I::Item>> {
        if let Some(e) = self.error.take() {
            return Some(Err(e));
        }
        let inner = self.inner.as_mut()?;
        match crate::remote::caught(|| Ok(inner.next())) {
            Ok(Some(item)) => Some(Ok(item)),
            Ok(None) => {
                self.inner = None;
                None
            }
            Err(e) => {
                self.inner = None;
                Some(Err(e))
            }
        }
    }
}

impl<I: Iterator> std::iter::FusedIterator for Checked<I> {}

fn annotate(e: Error, path: &str) -> Error {
    match e {
        Error::Format(m) => Error::Format(format!("{path}: {m}")),
        Error::Unsupported(m) => Error::Unsupported(format!("{path}: {m}")),
        other => other,
    }
}

/// The distinct triples a pattern matches in several graphs. See
/// [`BeakGraph::union_quad_ids`].
#[derive(Debug)]
pub struct UnionQuadIds<'a> {
    bg: &'a BeakGraph,
    graphs: std::vec::IntoIter<u64>,
    current: Option<QuadIdIter<'a>>,
    pattern: (Option<u64>, Option<u64>, Bound),
    dedupe: bool,
    seen: HashSet<(u64, u64, u64)>,
}

impl Iterator for UnionQuadIds<'_> {
    type Item = QuadIds;

    fn next(&mut self) -> Option<QuadIds> {
        loop {
            if let Some(q) = self.current.as_mut().and_then(Iterator::next) {
                if !self.dedupe || self.seen.insert((q.subject, q.predicate, q.object)) {
                    return Some(q);
                }
                continue;
            }
            let graph = self.graphs.next()?;
            let (s, p, o) = self.pattern;
            self.current = Some(self.bg.quad_ids_within_raw(graph, s, p, o));
        }
    }
}

/// The quads a pattern matches in one graph, as ids. See [`BeakGraph::quad_ids`].
#[derive(Debug)]
pub struct QuadIdIter<'a> {
    graph: u64,
    through_gpos: bool,
    scan: Scan<'a>,
}

impl QuadIdIter<'_> {
    /// Passes over the next `n` quads without reading them one by one
    /// ([`crate::index::Scan`]'s `skip_rows`); returns how many there were not.
    #[cfg_attr(not(feature = "sparql"), allow(dead_code))]
    pub(crate) fn skip_rows(&mut self, n: u64) -> u64 {
        self.scan.skip_rows(n)
    }
}

impl Iterator for QuadIdIter<'_> {
    type Item = QuadIds;

    #[inline]
    fn next(&mut self) -> Option<QuadIds> {
        let [a, b, c] = self.scan.next()?;
        Some(if self.through_gpos {
            QuadIds { graph: self.graph, subject: c, predicate: a, object: b }
        } else {
            QuadIds { graph: self.graph, subject: a, predicate: b, object: c }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A read that fails where an iterator reads is its last item, an error.
    #[test]
    fn a_failed_read_is_the_last_item() {
        let mut n = 0;
        let ids = std::iter::from_fn(move || {
            n += 1;
            if n == 3 {
                crate::remote::fail(Error::invalid("block 7 could not be read"));
            }
            Some(n)
        });
        let items: Vec<Result<u32>> = Checked::new(|| ids).collect();
        assert_eq!(items.len(), 3);
        assert!(matches!(items[..2], [Ok(1), Ok(2)]));
        assert!(items[2].as_ref().is_err_and(|e| e.to_string().contains("block 7")));
        // One that fails as it is made is an error at once.
        let made: Vec<Result<u32>> =
            Checked::new(|| -> std::iter::Empty<u32> { crate::remote::fail(Error::invalid("no metadata")) }).collect();
        assert!(made.len() == 1 && made[0].is_err());
    }

    /// Passing over rows in the index leaves a scan where passing over them one
    /// by one does, from every row, for scans of each index with each place bound.
    #[test]
    fn rows_passed_over_in_the_index_are_those_read_one_by_one() {
        let bg = BeakGraph::open(concat!(env!("CARGO_MANIFEST_DIR"), "/../../testdata/gen/gen.h5")).unwrap();
        let g = bg.default_graph_id().unwrap().expect("a default graph");
        let some: Vec<QuadIds> = bg.quad_ids_raw(g, None, None, None).step_by(97).take(4).collect();
        assert_eq!(some.len(), 4, "rows to pass over");
        let mut scans: Vec<(Option<u64>, Option<u64>, Bound)> = vec![(None, None, Bound::Any)];
        for q in &some {
            scans.extend([
                (Some(q.subject), None, Bound::Any),
                (None, Some(q.predicate), Bound::Any),
                (None, None, Bound::Is(q.object)),
                (None, Some(q.predicate), Bound::Within(q.object.saturating_sub(40), q.object + 40)),
            ]);
        }
        for (s, p, o) in scans {
            let all: Vec<QuadIds> = bg.quad_ids_within_raw(g, s, p, o).collect();
            for n in (0..=all.len() + 2).step_by(1 + all.len() / 200) {
                let mut ids = bg.quad_ids_within_raw(g, s, p, o);
                let left = ids.skip_rows(n as u64) as usize;
                assert_eq!(left, n.saturating_sub(all.len()), "{s:?} {p:?} {o:?} from {n}");
                assert_eq!(ids.collect::<Vec<_>>(), all.iter().skip(n).copied().collect::<Vec<_>>(), "{s:?} {p:?} {o:?} from {n}");
            }
        }
    }
}
