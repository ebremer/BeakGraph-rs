//! Writing a store (SPEC §7, §8): the in-memory engine.
//!
//! Quads are collected, their terms sorted into the three sections of the
//! dictionary - ids are ranks in the term order of SPEC §6 - and the quads,
//! as tuples of ids, sorted twice into the indexes `GSPO` and `GPOS`. Every
//! dataset is the one the reference's writers make from the same quads.
//!
//! On several threads ([`StoreBuilder::threads`]) the sections are sorted
//! and encoded at once, each sort's merges spread over the threads, and the
//! two indexes built at once; each part is encoded into a plan of its calls and the
//! plans written in the order one thread writes them, so the store is the
//! same, byte for byte, for every number of threads.

use std::cmp::Ordering;
use std::collections::{HashMap, HashSet};
use std::path::Path;

use crate::arrays::{ArrayOptions, SequenceArrays, packs_as_numbers};
use crate::container::write::AttrValue;
use crate::container::{Container, StoreWriter};
use crate::order::zones::{Circle, Zones, at_utc};
use crate::order::{self, TermOrder, Value};
use crate::par::{self, FastBuild};
use crate::store::{ARRAYS_ONLY_FORMAT_VERSION, DICTIONARY, FORMAT_VERSION, NO_RDF_ARRAY_FORMAT_VERSION, TIMELINE_FORMAT_VERSION};
use crate::term::{Quad, Term, TripleTerm};
use crate::{Error, Result};

mod emit;
mod external;
mod spill;

pub use external::{DiskOptions, DiskStoreBuilder};

use emit::{IndexBuilder, Resolve, SectionBuilder, Smalls};
use spill::{Column, Encoded};

/// The terms of one section in the order they were met, and where each is.
#[derive(Default)]
struct Interner {
    index: HashMap<Term, u32, FastBuild>,
    terms: Vec<Term>,
}

impl Interner {
    fn intern(&mut self, term: &Term) -> u32 {
        if let Some(&i) = self.index.get(term) {
            return i;
        }
        let i = self.terms.len() as u32;
        self.index.insert(term.clone(), i);
        self.terms.push(term.clone());
        i
    }
}

/// An object as a quad holds it before ids exist: an entity, or a node of the literals section.
#[derive(Clone, Copy, PartialEq, Eq)]
enum ObjectRef {
    Entity(u32),
    Literal(u32),
}

/// Builds a store in memory from normalized quads ([`crate::ingest::Normalizer`]).
#[derive(Default)]
pub struct StoreBuilder {
    entities: Interner,
    predicates: Interner,
    literals: Interner,
    quads: Vec<(u32, u32, u32, ObjectRef)>,
    source_quads: u64,
    /// Whether to write the element index of the sequences (`-seqindex`, SPEC §7.6d).
    sequence_index: bool,
    /// Threads to build with; 0 for all the processors.
    threads: usize,
    /// Whether the store may hold sequences (`-rdfarray`).
    rdf_array: bool,
    /// The first sequence met with rdf-array off: what the write refuses.
    refused: Option<Error>,
    /// The native arrays (`-arrays`, SPEC §7.6c), when asked for.
    arrays: Option<ArrayOptions>,
    /// The zstd level asked for (`-zstd-level`); zstd's default when `None`.
    zstd_level: Option<i32>,
    /// `-arrays-only`: what the ingest decided of each quad's object that is a sequence.
    held: Held,
}

/// What `-arrays-only` (SPEC §7.6e) decides as the quads come, by literal
/// index: a quad's object that packs as numbers is a candidate, its inside
/// not walked (its leaves get rows only if something else holds them); any
/// other sequence is walked at every depth, and a sequence met inside one
/// walked keeps its elements, whether or not it packs elsewhere.
#[derive(Default)]
struct Held {
    objects: HashSet<u32>,
    candidates: HashSet<u32>,
    walked: HashSet<u32>,
    nested: HashSet<u32>,
}

/// What a writer writes into: a store, or a [`Plan`] of it.
pub(crate) trait Out {
    /// Creates the group at `path`.
    fn group(&mut self, path: &str) -> Result<()>;
    /// Writes the byte array at `path`.
    fn array(&mut self, path: &str, bytes: &[u8]) -> Result<()>;
    /// Writes the byte array at `path`, taking it.
    fn array_owned(&mut self, path: &str, bytes: Vec<u8>) -> Result<()> {
        self.array(path, &bytes)
    }
    /// Sets an attribute of the node at `path`.
    fn attr(&mut self, path: &str, name: &str, value: AttrValue) -> Result<()>;
    /// Writes the byte array at `path`, in memory or in a file of a workspace.
    fn encoded(&mut self, path: &str, bytes: Encoded) -> Result<()> {
        match bytes {
            Encoded::Memory(b) => self.array_owned(path, b),
            Encoded::File(file, len) => self.array_file(path, &file, len),
        }
    }
    /// Writes the byte array at `path` from a file, which it takes over.
    fn array_file(&mut self, path: &str, file: &Path, len: u64) -> Result<()>;
}

impl Out for StoreWriter {
    fn group(&mut self, path: &str) -> Result<()> {
        StoreWriter::group(self, path)
    }

    fn array(&mut self, path: &str, bytes: &[u8]) -> Result<()> {
        StoreWriter::array(self, path, bytes)
    }

    fn array_file(&mut self, path: &str, file: &Path, len: u64) -> Result<()> {
        StoreWriter::array_file(self, path, file, len)
    }

    fn attr(&mut self, path: &str, name: &str, value: AttrValue) -> Result<()> {
        StoreWriter::attr(self, path, name, value)
    }
}

/// One call to an [`Out`].
enum Op {
    Group(String),
    Array(String, Encoded),
    Attr(String, String, AttrValue),
}

/// The calls a part of a store makes, kept to be made on the store in their
/// turn: what lets parts be encoded on other threads and written in order.
#[derive(Default)]
pub(crate) struct Plan(Vec<Op>);

impl Out for Plan {
    fn group(&mut self, path: &str) -> Result<()> {
        self.0.push(Op::Group(path.to_owned()));
        Ok(())
    }

    fn array(&mut self, path: &str, bytes: &[u8]) -> Result<()> {
        self.0.push(Op::Array(path.to_owned(), Encoded::Memory(bytes.to_vec())));
        Ok(())
    }

    fn array_owned(&mut self, path: &str, bytes: Vec<u8>) -> Result<()> {
        self.0.push(Op::Array(path.to_owned(), Encoded::Memory(bytes)));
        Ok(())
    }

    fn encoded(&mut self, path: &str, bytes: Encoded) -> Result<()> {
        self.0.push(Op::Array(path.to_owned(), bytes));
        Ok(())
    }

    fn array_file(&mut self, path: &str, file: &Path, len: u64) -> Result<()> {
        self.encoded(path, Encoded::File(file.to_owned(), len))
    }

    fn attr(&mut self, path: &str, name: &str, value: AttrValue) -> Result<()> {
        self.0.push(Op::Attr(path.to_owned(), name.to_owned(), value));
        Ok(())
    }
}

impl Plan {
    /// Makes the calls on `out`, in the order they were made here.
    pub(crate) fn apply(self, out: &mut impl Out) -> Result<()> {
        for op in self.0 {
            match op {
                Op::Group(path) => out.group(&path)?,
                Op::Array(path, bytes) => out.encoded(&path, bytes)?,
                Op::Attr(path, name, value) => out.attr(&path, &name, value)?,
            }
        }
        Ok(())
    }
}

/// `f` run into a new [`Plan`].
fn planned(f: impl FnOnce(&mut Plan) -> Result<()>) -> Result<Plan> {
    let mut plan = Plan::default();
    f(&mut plan)?;
    Ok(plan)
}

/// A section's terms in id order: `sorted[id - 1]` is the index of the term
/// with that id, and `rank[index]` the id of a term.
struct Ranked {
    sorted: Vec<u32>,
    rank: Vec<u32>,
}

/// Refuses what is made of sequences in a build that holds none: the
/// element index (`-seqindex`) and the native arrays (`-arrays`).
pub(crate) fn check_rdf_array(rdf_array: bool, sequence_index: bool, arrays: bool) -> Result<()> {
    if !rdf_array && (sequence_index || arrays) {
        return Err(Error::invalid(
            "the native arrays and the element index (-arrays, -arrays-only, -seqindex) are made of RDF-array sequences, and rdf-array is off",
        ));
    }
    Ok(())
}

/// Why `sequence` cannot be stored with rdf-array off: the store is stamped
/// format v6, which has no sequences.
pub(crate) fn sequence_refused(sequence: &Term) -> Error {
    let spelled = sequence.to_string();
    let shown: String = spelled.chars().take(200).collect();
    let more = if shown.len() < spelled.len() { " ..." } else { "" };
    Error::invalid(format!("an RDF-array sequence cannot be stored with rdf-array off: {shown}{more}"))
}

/// The format version a build stamps (SPEC §4.1): the least that has what the
/// store holds. `arrays_only`: whether a sequence is held only in the arrays.
pub(crate) fn format_version(rdf_array: bool, arrays_only: bool, order: TermOrder) -> u32 {
    match order {
        TermOrder::Timeline => TIMELINE_FORMAT_VERSION,
        TermOrder::Fields if arrays_only => ARRAYS_ONLY_FORMAT_VERSION,
        TermOrder::Fields if rdf_array => FORMAT_VERSION,
        TermOrder::Fields => NO_RDF_ARRAY_FORMAT_VERSION,
    }
}

/// Why two neighbours `a` and `b` of a section's sorted terms cannot be
/// stored: they compare `Equal`, or the order put `a` after `b`.
pub(crate) fn rank_error(name: &str, a: &Term, b: &Term, how: Ordering) -> Error {
    if how == Ordering::Equal {
        Error::invalid(format!("dictionary '{name}': two terms compare equal and would share one id: {a} and {b}"))
    } else {
        Error::invalid(format!(
            "dictionary '{name}': the term order is not consistent over these terms: {a} sorts after {b}: an internal error"
        ))
    }
}

/// A section's terms sorted by `cmp`, which takes any comparison: the
/// standard sorts may panic on one that is not a total order. The writers take
/// one that is ([`term_order`]), and that it was is checked here. A stable merge
/// sort, on `threads` threads, whose result is the same on any number of them
/// ([`par::merge_sort`]).
fn rank_section(name: &str, terms: &[Term], threads: usize, cmp: impl Fn(u32, u32) -> Ordering + Sync) -> Result<Ranked> {
    let mut sorted: Vec<u32> = (0..terms.len() as u32).collect();
    par::merge_sort(&mut sorted, threads, &|a: &u32, b: &u32| cmp(*a, *b) == Ordering::Less);
    for pair in sorted.windows(2) {
        let (a, b) = (&terms[pair[0] as usize], &terms[pair[1] as usize]);
        match cmp(pair[0], pair[1]) {
            Ordering::Less => {}
            other => return Err(rank_error(name, a, b, other)),
        }
    }
    let mut rank = vec![0u32; terms.len()];
    for (position, &index) in sorted.iter().enumerate() {
        rank[index as usize] = position as u32 + 1;
    }
    Ok(Ranked { sorted, rank })
}

/// The order a store of the literals `terms` is written in, `values` their
/// values ([`crate::order::zones`]): the one of every version up to v8, unless
/// it goes round in a circle on them.
fn term_order(terms: &[Term], values: &[Option<Value>], threads: usize) -> TermOrder {
    let mut zones = Zones::default();
    values.iter().flatten().for_each(|v| zones.note(v));
    if !zones.may_circle() {
        return TermOrder::Fields;
    }
    let literal = |i: u32| {
        let i = i as usize;
        (terms[i].as_literal().expect("a literal has a value"), values[i].as_ref().expect("a literal's"))
    };
    let mut concerned: Vec<u32> =
        (0..terms.len() as u32).filter(|&i| values[i as usize].as_ref().is_some_and(|v| zones.concerns(v))).collect();
    par::merge_sort(&mut concerned, threads, &|a: &u32, b: &u32| {
        let ((x, vx), (y, vy)) = (literal(*a), literal(*b));
        at_utc(x, vx, y, vy) == Ordering::Less
    });
    let mut circle = Circle::default();
    let circular = concerned.into_iter().map(literal).any(|(l, v)| circle.closes(l, v));
    if circular { TermOrder::Timeline } else { TermOrder::Fields }
}

impl StoreBuilder {
    /// An empty store.
    pub fn new() -> Self {
        StoreBuilder::default()
    }

    /// Whether the store may hold RDF-array sequences (`-rdfarray`): on, it is
    /// format v7. Off, the default, it is format v6, which builds before v7
    /// read, and a sequence among the quads is the error of
    /// [`StoreBuilder::write`].
    pub fn rdf_array(mut self, on: bool) -> Self {
        self.rdf_array = on;
        self
    }

    /// Writes the element index of the sequences too (`-seqindex`, SPEC
    /// §7.6d): which sequences hold each element. Off by default, as in the
    /// reference; a store without sequences, or whose sequences are all `()`,
    /// has none either way. It needs [`StoreBuilder::rdf_array`].
    pub fn sequence_index(mut self, on: bool) -> Self {
        self.sequence_index = on;
        self
    }

    /// Writes the native arrays too (`-arrays`, SPEC §7.6c, §7.6e): the
    /// numeric sequences, and those that mix types by position, laid out a
    /// second time as typed arrays; with [`ArrayOptions::only`] the sequences
    /// of the tensor and ragged classes are held only there (format v8). Set
    /// it before the first quad: `-arrays-only` decides as the quads come. It
    /// needs [`StoreBuilder::rdf_array`].
    pub fn arrays(mut self, options: Option<ArrayOptions>) -> Self {
        self.arrays = options;
        self
    }

    /// Builds on `threads` threads (0, the default: all the processors). The
    /// store is the same, byte for byte, whatever the number.
    pub fn threads(mut self, threads: usize) -> Self {
        self.threads = threads;
        self
    }

    /// Compresses the string dictionaries' long fragments (SPEC §5.4), and
    /// in Zarr the compressed typed arrays, at zstd `level` (`-zstd-level`):
    /// 1, the fastest, to 22, the smallest; `None`, the default, is zstd's
    /// default, 3. The store reads the same at any level.
    pub fn zstd_level(mut self, level: Option<i32>) -> Self {
        self.zstd_level = level;
        self
    }

    /// How many quads were added, duplicates and derived ones included.
    pub fn len(&self) -> u64 {
        self.quads.len() as u64
    }

    /// How many source quads were added, duplicates included: the store's `numQuads`.
    pub(crate) fn source_quads(&self) -> u64 {
        self.source_quads
    }

    /// Whether no quad was added.
    pub fn is_empty(&self) -> bool {
        self.quads.is_empty()
    }

    /// Adds a source quad, already normalized. It counts toward `numQuads` (SPEC §9.6).
    pub fn add(&mut self, quad: &Quad) {
        self.source_quads += 1;
        self.add_row(quad);
    }

    /// Adds a quad a writer derives - statistics, the spatial index - which is
    /// indexed like any other and not counted in `numQuads` (SPEC §10).
    pub fn add_derived(&mut self, quad: &Quad) {
        self.add_row(quad);
    }

    fn add_row(&mut self, quad: &Quad) {
        let g = self.entities.intern(&quad.graph);
        let s = self.entities.intern(&quad.subject);
        let p = self.predicates.intern(&quad.predicate);
        let o = match &quad.object {
            Term::Sequence(elements) if self.arrays.as_ref().is_some_and(|a| a.only) => self.object_sequence(&quad.object, elements),
            other => self.object(other),
        };
        self.quads.push((g, s, p, o));
    }

    /// `-arrays-only`: a quad's object that is a sequence, by the rule of [`Held`].
    fn object_sequence(&mut self, term: &Term, elements: &[Option<Term>]) -> ObjectRef {
        let i = self.literals.intern(term);
        if self.held.objects.insert(i) {
            let min_leaves = self.arrays.as_ref().expect("-arrays-only").min_leaves;
            if packs_as_numbers(elements, min_leaves) {
                self.held.candidates.insert(i);
            } else {
                self.walk_elements(i, elements);
            }
        }
        ObjectRef::Literal(i)
    }

    /// `-arrays-only`: registers the elements of the sequence `i`, once, and those of the sequences in it.
    fn walk_elements(&mut self, i: u32, elements: &[Option<Term>]) {
        if !self.held.walked.insert(i) {
            return;
        }
        for e in elements.iter().flatten() {
            match e {
                Term::Sequence(inner) => {
                    let j = self.literals.intern(e);
                    self.held.nested.insert(j);
                    self.walk_elements(j, inner);
                }
                other => {
                    self.object(other);
                }
            }
        }
    }

    /// Registers an object and, through a triple term or a sequence, every
    /// term inside it: each has a dictionary entry of its own (SPEC §7.6a, §7.6b).
    fn object(&mut self, term: &Term) -> ObjectRef {
        match term {
            Term::Iri(_) | Term::Blank(_) => ObjectRef::Entity(self.entities.intern(term)),
            Term::Literal(_) => ObjectRef::Literal(self.literals.intern(term)),
            Term::Triple(t) => {
                self.entities.intern(&t.subject);
                self.predicates.intern(&t.predicate);
                self.object(&t.object);
                ObjectRef::Literal(self.literals.intern(term))
            }
            Term::Sequence(elements) => {
                if !self.rdf_array && self.refused.is_none() {
                    self.refused = Some(sequence_refused(term));
                }
                for e in elements.iter().flatten() {
                    self.object(e);
                }
                ObjectRef::Literal(self.literals.intern(term))
            }
        }
    }

    /// Writes the store to `dest`, in the container its name says.
    pub fn write(self, dest: &Path) -> Result<()> {
        self.write_in(dest, Container::for_destination(dest))
    }

    /// Writes the store to `dest` in `container`.
    pub fn write_in(self, dest: &Path, container: Container) -> Result<()> {
        self.write_versioned(dest, container).map(|_| ())
    }

    /// Writes the store to `dest` in `container`: its format version.
    pub(crate) fn write_versioned(mut self, dest: &Path, container: Container) -> Result<u32> {
        check_rdf_array(self.rdf_array, self.sequence_index, self.arrays.is_some())?;
        if let Some(refused) = self.refused.take() {
            return Err(refused);
        }
        self.zstd_level.map(crate::bits::zstd::check_level).transpose()?;
        let mut w = StoreWriter::create_in(dest, container)?;
        if let Some(level) = self.zstd_level {
            w.zstd_level(level)?;
        }
        let version = self.write_to(&mut w)?;
        w.commit()?;
        Ok(version)
    }

    fn write_to(self, w: &mut StoreWriter) -> Result<u32> {
        let threads = par::threads(self.threads);
        let bg = ".BG";
        w.group(bg)?;
        w.attr(bg, "numQuads", self.source_quads as i64)?;
        // A literal's value is worked out once, not at every comparison.
        let values: Vec<Option<Value>> = par::map(threads, &self.literals.terms, |t| t.as_literal().map(order::value_of));
        let order = term_order(&self.literals.terms, &values, threads);
        let mut version = format_version(self.rdf_array, false, order);
        w.attr(bg, "formatVersion", version as i32)?;
        let dictionary = format!("{bg}/{DICTIONARY}");
        w.group(&dictionary)?;

        // Ids are ranks in the term order (SPEC §6), section by section, the sections at once.
        let (ent, pred, lit) = (&self.entities.terms, &self.predicates.terms, &self.literals.terms);
        let (entities, (predicates, literals)) = par::join(
            threads,
            || rank_section("entities", ent, threads, |a, b| order.compare(&ent[a as usize], &ent[b as usize])),
            || {
                par::join(
                    threads,
                    || rank_section("predicates", pred, threads, |a, b| order.compare(&pred[a as usize], &pred[b as usize])),
                    || {
                        rank_section("literals", lit, threads, |a, b| match (&lit[a as usize], &lit[b as usize]) {
                            (Term::Literal(x), Term::Literal(y)) => {
                                let (vx, vy) =
                                    (values[a as usize].as_ref().expect("a literal"), values[b as usize].as_ref().expect("a literal"));
                                order.compare_valued(x, vx, y, vy)
                            }
                            (x, y) => order.compare(x, y),
                        })
                    },
                )
            },
        );
        let (entities, predicates, literals) = (entities?, predicates?, literals?);
        let num_entities = self.entities.terms.len() as u64;

        // The native arrays (SPEC §7.6c): the sequence suffix classified, and
        // with -arrays-only (§7.6e) which sequences are held only there.
        let (arrays, held_only) = self.classify_arrays(&literals, num_entities)?;
        if !held_only.is_empty() {
            version = format_version(self.rdf_array, true, order);
            w.attr(bg, "formatVersion", version as i32)?;
        }

        // The quads as ids (SPEC §7.1).
        let tuples: Vec<[u64; 4]> = par::map(threads, &self.quads, |&(g, s, p, o)| {
            [
                entities.rank[g as usize] as u64,
                entities.rank[s as usize] as u64,
                predicates.rank[p as usize] as u64,
                match o {
                    ObjectRef::Entity(i) => entities.rank[i as usize] as u64,
                    ObjectRef::Literal(i) => num_entities + literals.rank[i as usize] as u64,
                },
            ]
        });

        // Every part at once, each into a plan; the plans are written in the
        // order one thread writes the parts.
        let ids =
            Ids { builder: &self, entities: &entities, predicates: &predicates, literals: &literals, num_entities, held_only: &held_only };
        let section_arrays = arrays.as_ref().map(|a| (a.classes().to_vec(), !held_only.is_empty()));
        let section_arrays = &section_arrays;
        let (ids, tuples, dictionary) = (&ids, &tuples, &dictionary);
        let sequence_index = self.sequence_index;
        let level = self.zstd_level.unwrap_or(crate::bits::zstd::DEFAULT_LEVEL);
        type Job<'j> = Box<dyn FnOnce() -> Result<Plan> + Send + 'j>;
        let mut jobs: Vec<Job<'_>> = Vec::new();
        // The sections of the dictionary (SPEC §7.2).
        for (name, interner, ranked, literal) in [
            ("entities", &self.entities, &entities, false),
            ("predicates", &self.predicates, &predicates, false),
            ("literals", &self.literals, &literals, true),
        ] {
            jobs.push(Box::new(move || {
                planned(|p| {
                    let nodes: Vec<&Term> = ranked.sorted.iter().map(|&i| &interner.terms[i as usize]).collect();
                    let mut smalls = Smalls::default();
                    nodes.iter().for_each(|t| smalls.note(t));
                    let mut section = SectionBuilder::new(None, literal, smalls, sequence_index, threads, level)?;
                    if let (true, Some((classes, only))) = (literal, section_arrays) {
                        section.sequence_arrays(classes.clone(), *only);
                    }
                    section.push_batch(&nodes, ids)?;
                    section.finish(p, &format!("{dictionary}/{name}"), num_entities, None)
                })
            }));
        }
        // The role lists: which ids occur as a graph, a subject, an object (SPEC §7.8).
        for (name, position) in [("graphs", 0usize), ("subjects", 1), ("objects", 3)] {
            jobs.push(Box::new(move || {
                let mut used: Vec<u64> = tuples.iter().map(|t| t[position]).collect();
                used.sort_unstable();
                used.dedup();
                let mut col = Column::memory();
                used.into_iter().try_for_each(|v| col.push(v))?;
                planned(|p| emit::put_blocked(p, None, &format!("{dictionary}/{name}"), &mut col).map(|_| ()))
            }));
        }
        // The two indexes (SPEC §8). The directory's superblock entries are
        // sized as the reference sizes them: by the rows before deduplication.
        let max_ones = tuples.len() as u64 + num_entities + 128;
        for (name, order, letters) in [("GSPO", [0usize, 1, 2, 3], ['s', 'p', 'o']), ("GPOS", [0, 2, 3, 1], ['p', 'o', 's'])] {
            jobs.push(Box::new(move || {
                let mut keys: Vec<[u64; 4]> = tuples.iter().map(|t| [t[order[0]], t[order[1]], t[order[2]], t[order[3]]]).collect();
                par::sort_unstable(&mut keys, threads);
                planned(|p| {
                    let mut index = IndexBuilder::new(None, letters, num_entities, max_ones)?;
                    keys.iter().try_for_each(|&k| index.push(k))?;
                    index.finish(p, &format!("{bg}/{name}"))
                })
            }));
        }
        for plan in par::run_all(threads, jobs) {
            plan?.apply(w)?;
        }
        // The arrays last, after the indexes, as the reference writes them.
        if let (Some(arrays), Some(options)) = (&arrays, &self.arrays) {
            arrays.write(w, bg, options.compress)?;
        }
        Ok(version)
    }

    /// The arrays of the sequence suffix, when `-arrays` asks for them and a
    /// sequence packs; and with `-arrays-only`, the literal indices of the
    /// sequences held only there (empty when none is: the store is then v7).
    fn classify_arrays(&self, literals: &Ranked, num_entities: u64) -> Result<(Option<SequenceArrays>, HashSet<u32>)> {
        let Some(options) = &self.arrays else { return Ok((None, HashSet::new())) };
        options.check()?;
        let held = &self.held;
        let packed: HashSet<u32> = held.candidates.difference(&held.nested).copied().collect();
        let held_back: HashSet<u32> =
            if packed.is_empty() { HashSet::new() } else { held.candidates.intersection(&held.nested).copied().collect() };
        let mut is_object = vec![false; self.literals.terms.len()];
        for &(_, _, _, o) in &self.quads {
            if let ObjectRef::Literal(i) = o {
                is_object[i as usize] = true;
            }
        }
        let terms = &self.literals.terms;
        let first = literals.sorted.iter().rposition(|&i| !matches!(terms[i as usize], Term::Sequence(_))).map_or(0, |p| p + 1);
        let suffix = &literals.sorted[first..];
        let first_object_id = num_entities + first as u64 + 1;
        let mut arrays = SequenceArrays::classify(
            suffix.iter().map(|&i| {
                let Term::Sequence(elements) = &terms[i as usize] else { unreachable!("the sequence suffix") };
                (is_object[i as usize] && !held_back.contains(&i), elements.as_slice())
            }),
            first_object_id,
            options,
        );
        // Every sequence held only in the arrays must have a tensor or ragged class: else it would be nowhere.
        for (k, &i) in suffix.iter().enumerate() {
            if packed.contains(&i) && !arrays.numeric_class_holds(k) {
                return Err(Error::invalid(format!(
                    "-arrays-only left {} without its elements, but no tensor or ragged class holds it: an internal error",
                    terms[i as usize]
                )));
            }
        }
        if !packed.is_empty() {
            // A class is shared when a leaf or inner sequence of a row has a dictionary row.
            let index = &self.literals.index;
            fn holds_kept(elements: &[Option<Term>], index: &HashMap<Term, u32, FastBuild>) -> bool {
                elements.iter().flatten().any(|e| index.contains_key(e) || matches!(e, Term::Sequence(inner) if holds_kept(inner, index)))
            }
            let sharing: HashSet<u64> = suffix
                .iter()
                .enumerate()
                .filter(|(_, i)| packed.contains(i))
                .filter(|(_, i)| matches!(&terms[**i as usize], Term::Sequence(e) if holds_kept(e, index)))
                .map(|(k, _)| first_object_id + k as u64)
                .collect();
            arrays.mark_shared(|id| sharing.contains(&id));
        }
        Ok((if arrays.is_empty() { None } else { Some(arrays) }, packed))
    }
}

/// The element index (SPEC §7.6d, the reference's `SequenceIndex.build`):
/// the transpose of `sequenceStarts` and `sequenceElements`. The distinct
/// element ids ascending (0, a slot, first); for each, where its sequences
/// start; and the sequences' ordinals, ascending within an element and each
/// once however often the sequence holds it. A function of the sequences
/// alone, so every writer writes the same bytes.
#[doc(hidden)]
pub fn sequence_index(starts: &[u64], elements: &[u64]) -> [Vec<u64>; 3] {
    let mut pairs: Vec<(u64, u64)> = Vec::with_capacity(elements.len());
    for (k, w) in starts.windows(2).enumerate() {
        pairs.extend(elements[w[0] as usize..w[1] as usize].iter().map(|&e| (e, k as u64)));
    }
    pairs.sort_unstable();
    pairs.dedup();
    let (mut ids, mut first, mut ordinals) = (Vec::new(), Vec::new(), Vec::with_capacity(pairs.len()));
    for (i, &(element, ordinal)) in pairs.iter().enumerate() {
        if i == 0 || pairs[i - 1].0 != element {
            ids.push(element);
            first.push(ordinals.len() as u64);
        }
        ordinals.push(ordinal);
    }
    first.push(ordinals.len() as u64);
    [ids, first, ordinals]
}

/// The ids of terms, once every section is ranked.
struct Ids<'a> {
    builder: &'a StoreBuilder,
    entities: &'a Ranked,
    predicates: &'a Ranked,
    literals: &'a Ranked,
    num_entities: u64,
    /// `-arrays-only`: the literal indices of the sequences held only in the arrays.
    held_only: &'a HashSet<u32>,
}

impl Ids<'_> {
    fn lookup(interner: &Interner, ranked: &Ranked, term: &Term) -> Result<u64> {
        interner
            .index
            .get(term)
            .map(|&i| ranked.rank[i as usize] as u64)
            .ok_or_else(|| Error::invalid(format!("a term inside a triple term or a sequence has no dictionary entry: {term}")))
    }

    fn entity(&self, term: &Term) -> Result<u64> {
        Self::lookup(&self.builder.entities, self.entities, term)
    }

    fn predicate(&self, term: &Term) -> Result<u64> {
        Self::lookup(&self.builder.predicates, self.predicates, term)
    }

    /// The id of a term in the object space: an entity's own, a literal's after the entities (SPEC §7.1).
    fn object(&self, term: &Term) -> Result<u64> {
        match term {
            Term::Iri(_) | Term::Blank(_) => self.entity(term),
            _ => Ok(self.num_entities + Self::lookup(&self.builder.literals, self.literals, term)?),
        }
    }
}

impl Resolve for Ids<'_> {
    fn triple(&self, t: &TripleTerm) -> Result<Option<[u64; 3]>> {
        Ok(Some([self.entity(&t.subject)?, self.predicate(&t.predicate)?, self.object(&t.object)?]))
    }

    fn element(&self, t: &Term) -> Result<Option<u64>> {
        self.object(t).map(Some)
    }

    fn held_only(&self, t: &Term) -> bool {
        !self.held_only.is_empty() && self.builder.literals.index.get(t).is_some_and(|i| self.held_only.contains(i))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_sort_takes_a_comparison_that_is_no_order() {
        // Rock, paper, scissors: every pair has an answer and there is no order.
        let beats = |a: u32, b: u32| match (a % 3, b % 3) {
            (x, y) if x == y => a.cmp(&b),
            (0, 1) | (1, 2) | (2, 0) => Ordering::Less,
            _ => Ordering::Greater,
        };
        let mut items: Vec<u32> = (0..1000).rev().collect();
        par::merge_sort(&mut items, 1, &par::less_of(|a: &u32, b: &u32| beats(*a, *b)));
        let mut seen = items.clone();
        seen.sort_unstable();
        assert_eq!(seen, (0..1000).collect::<Vec<_>>(), "a permutation of its input");
        // And a real order is sorted.
        let mut items: Vec<u32> = (0..1000).map(|i| (i * 7919) % 1000).collect();
        par::merge_sort(&mut items, 4, &|a: &u32, b: &u32| a < b);
        assert_eq!(items, (0..1000).collect::<Vec<_>>());
    }
}
