//! An open store: the dictionary, the two indexes and the role lists (SPEC §4).

use std::path::Path;

use crate::bits::IdSeq;
use crate::container::{Container, Group, Store};
use crate::dict::{Dictionary, IdSpace, id_seq};
use crate::index::{Index, Position, Scan};
use crate::term::{Quad, Term};
use crate::{Error, Result};

/// The newest format version this build reads (SPEC §4.1).
pub const FORMAT_VERSION: u32 = 7;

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
#[derive(Debug)]
pub struct BeakGraph {
    container: Container,
    format_version: u32,
    num_quads: i64,
    dictionary: Dictionary,
    gspo: Index,
    gpos: Index,
    graphs: Option<IdSeq>,
    subjects: Option<IdSeq>,
    objects: Option<IdSeq>,
}

impl BeakGraph {
    /// Opens the store at `path`: an HDF5 file, a Zarr directory store or a
    /// Zarr ZIP archive, told apart by what is there.
    pub fn open(path: impl AsRef<Path>) -> Result<Self> {
        let path = path.as_ref();
        let store = Store::open(path)?;
        Self::from_group(store.store_group()?, store.container()).map_err(|e| annotate(e, &path.display().to_string()))
    }

    /// Opens the store in `bg`, the `.BG` group of an open container.
    pub fn from_group(bg: &Group, container: Container) -> Result<Self> {
        // A file with no formatVersion attribute is version 1 (SPEC §4.1).
        let format_version = if bg.has_attr("formatVersion") { bg.int_attr("formatVersion")? } else { 1 };
        if format_version > FORMAT_VERSION as i64 {
            return Err(Error::unsupported(format!(
                "format version {format_version} is newer than this build supports ({FORMAT_VERSION}). Upgrade BeakGraph."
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
        let dictionary = Dictionary::open(dictionary_group)?;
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
        Ok(BeakGraph {
            container,
            format_version,
            num_quads,
            graphs: id_seq(dictionary_group, "graphs")?,
            subjects: id_seq(dictionary_group, "subjects")?,
            objects: id_seq(dictionary_group, "objects")?,
            dictionary,
            gspo,
            gpos,
        })
    }

    /// The container the store was opened from.
    pub fn container(&self) -> Container {
        self.container
    }

    /// The store's format version (SPEC §4.1).
    pub fn format_version(&self) -> u32 {
        self.format_version
    }

    /// The count of source quads the writer recorded: before deduplication,
    /// and without any injected metadata (SPEC §9.6). Informational.
    pub fn num_quads(&self) -> i64 {
        self.num_quads
    }

    /// Whether the store holds nothing (SPEC §7.9).
    pub fn is_empty(&self) -> bool {
        self.dictionary.is_empty()
    }

    /// The dictionary.
    pub fn dictionary(&self) -> &Dictionary {
        &self.dictionary
    }

    /// The `GSPO` index.
    pub fn gspo(&self) -> &Index {
        &self.gspo
    }

    /// The `GPOS` index.
    pub fn gpos(&self) -> &Index {
        &self.gpos
    }

    /// The entity ids used as a graph name, ascending (SPEC §7.8). The default
    /// graph's sentinel is among them like any other name.
    pub fn graph_ids(&self) -> impl Iterator<Item = u64> + '_ {
        self.graphs.iter().flat_map(IdSeq::iter)
    }

    /// The entity ids used as a subject, ascending.
    pub fn subject_ids(&self) -> impl Iterator<Item = u64> + '_ {
        self.subjects.iter().flat_map(IdSeq::iter)
    }

    /// The object-space ids used as an object, ascending.
    pub fn object_ids(&self) -> impl Iterator<Item = u64> + '_ {
        self.objects.iter().flat_map(IdSeq::iter)
    }

    /// The graph names, in id order.
    pub fn graphs(&self) -> impl Iterator<Item = Result<Term>> + '_ {
        self.graph_ids().map(|id| self.dictionary.entity(id))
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
    pub fn quad_ids(&self, graph: u64, subject: Option<u64>, predicate: Option<u64>, object: Option<u64>) -> QuadIdIter<'_> {
        let through_gpos = subject.is_none() && (predicate.is_some() || object.is_some());
        let scan = if through_gpos {
            self.gpos.scan(graph, [predicate, object, subject])
        } else {
            self.gspo.scan(graph, [subject, predicate, object])
        };
        QuadIdIter { graph, through_gpos, scan }
    }

    /// The terms of a quad of ids.
    pub fn quad(&self, ids: QuadIds) -> Result<Quad> {
        Ok(Quad {
            graph: self.dictionary.term(IdSpace::Entity, ids.graph)?,
            subject: self.dictionary.term(IdSpace::Entity, ids.subject)?,
            predicate: self.dictionary.term(IdSpace::Predicate, ids.predicate)?,
            object: self.dictionary.term(IdSpace::Object, ids.object)?,
        })
    }

    /// Every quad of the store as ids: graph after graph in id order, each in `GSPO` order.
    pub fn all_quad_ids(&self) -> impl Iterator<Item = QuadIds> + '_ {
        self.graph_ids().flat_map(move |g| self.quad_ids(g, None, None, None))
    }
}

fn annotate(e: Error, path: &str) -> Error {
    match e {
        Error::Format(m) => Error::Format(format!("{path}: {m}")),
        Error::Unsupported(m) => Error::Unsupported(format!("{path}: {m}")),
        other => other,
    }
}

/// The quads a pattern matches in one graph, as ids. See [`BeakGraph::quad_ids`].
#[derive(Debug)]
pub struct QuadIdIter<'a> {
    graph: u64,
    through_gpos: bool,
    scan: Scan<'a>,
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
