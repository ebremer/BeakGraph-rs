//! Writing a store whose terms and quads do not fit in memory (`-method
//! 1/4/5`): the engine that sorts on disk.
//!
//! Each quad's terms go to three sorters, one a section, tagged with the
//! quad's row and their place in it; a sorter that holds more than its budget
//! sorts what it holds and writes it to the workspace as a run. Merging a
//! section's runs gives its terms in id order: each new term is the next id,
//! a node of the section built as it comes, and each tag a record of the id
//! at its place in its row. The records, sorted by row, give each quad as
//! ids, and those, sorted twice more, the two indexes. The ids of the terms
//! inside triple terms and sequences are looked up last, by sorting the
//! lookups by term and merging them with each section's terms.
//!
//! Every dataset goes through the encoders the in-memory engine uses, from
//! columns kept in the workspace, and in the same order: the store is the
//! one that engine writes from the same quads, byte for byte.
//!
//! With `-arrays` the sequence suffix is classified as the merge meets it,
//! and with `-arrays-only` (format v8, SPEC §7.6e) each sequence held only in
//! the arrays is decided there too, from what its records say: a quad's
//! object, packing as numbers, and held by no sequence stored with its
//! elements. Such a sequence's leaves were never sent to the sorters, as the
//! in-memory engine never interns them, and whether a class shares values
//! with the dictionary is found by looking its leaves up, as the composites'
//! parts are. The arrays themselves are held in memory, as that engine holds
//! them.

use std::cmp::Ordering;
use std::fs::File;
use std::io::{BufReader, BufWriter, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use super::emit::{Composites, IndexBuilder, Resolve, SectionBuilder, Smalls};
use super::spill::{Budget, Bytes, Column, Record, Sorter, Workspace, put_term, term_bytes};
use super::{Plan, rank_error};
use crate::arrays::{ArrayOptions, ArraysBuilder, packs_as_numbers};
use crate::container::{Container, StoreWriter};
use crate::order::zones::{Circle, Zones, at_utc};
use crate::order::{self, TermOrder, Value};
use crate::store::DICTIONARY;
use crate::term::{Quad, Term, TripleTerm};
use crate::{Error, Result};

/// What the engine may hold in memory, and where it writes the rest.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct DiskOptions {
    /// The directory the workspace is made in (`-workdir`); the destination's when `None`.
    pub workdir: Option<PathBuf>,
    /// Bytes of terms each term sorter holds before it writes a run (`-spillMB`).
    pub spill_bytes: usize,
    /// Terms each term sorter holds before it writes a run (`-termSpillBatch`).
    pub term_batch: usize,
    /// Records each sorter of numbers holds before it writes a run (`-idSpillBatch`).
    pub id_batch: usize,
    /// Runs merged at once (`-mergeFanIn`).
    pub fan_in: usize,
}

impl Default for DiskOptions {
    /// The reference's defaults for its parallel disk engines, and 256 MiB a term sorter.
    fn default() -> Self {
        DiskOptions { workdir: None, spill_bytes: 256 << 20, term_batch: 524_288, id_batch: 4 << 20, fan_in: 128 }
    }
}

/// The tag of a term that is no quad's: one inside a triple term or a sequence.
const INSIDE: u64 = u64::MAX;

/// With `-arrays-only`, the tag of a sequence that is an element of a
/// sequence stored with its elements: no such sequence is held only in the
/// arrays (SPEC §7.6e). The smallest tag that is no quad's.
const NESTED: u64 = u64::MAX - 1;

/// A term met in a quad (its row and place, `4 * row + place`) or inside a
/// composite term (`INSIDE`), with its value when it is a literal.
struct TermRecord {
    term: Term,
    tag: u64,
    value: Option<Value>,
}

impl TermRecord {
    fn new(term: Term, tag: u64) -> Self {
        let value = term.as_literal().map(order::value_of);
        TermRecord { term, tag, value }
    }
}

/// Two terms with their values in `order` (SPEC §6), a literal's value worked out once.
fn compare(order: TermOrder, a: (&Term, &Option<Value>), b: (&Term, &Option<Value>)) -> Ordering {
    match (a, b) {
        ((Term::Literal(x), Some(vx)), (Term::Literal(y), Some(vy))) => order.compare_valued(x, vx, y, vy),
        ((x, _), (y, _)) => order.compare(x, y),
    }
}

/// How a section's terms are sorted in `order`.
fn term_order(order: TermOrder) -> fn(&TermRecord, &TermRecord) -> Ordering {
    match order {
        TermOrder::Fields => |a, b| compare(TermOrder::Fields, (&a.term, &a.value), (&b.term, &b.value)),
        TermOrder::Timeline => |a, b| compare(TermOrder::Timeline, (&a.term, &a.value), (&b.term, &b.value)),
    }
}

impl Record for TermRecord {
    fn write(&self, out: &mut Vec<u8>) {
        put_term(out, &self.term);
        put_u64(out, self.tag.wrapping_add(1));
    }

    fn read(b: &mut Bytes<'_>) -> Result<Self> {
        let term = b.term()?;
        let tag = b.varint()?.wrapping_sub(1);
        Ok(TermRecord::new(term, tag))
    }

    fn weight(&self) -> usize {
        term_bytes(&self.term) + 48
    }
}

fn put_u64(out: &mut Vec<u8>, mut v: u64) {
    while v >= 0x80 {
        out.push(v as u8 | 0x80);
        v >>= 7;
    }
    out.push(v as u8);
}

/// Numbers sorted as they read, left to right.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
struct Ids<const N: usize>([u64; N]);

impl<const N: usize> Record for Ids<N> {
    fn write(&self, out: &mut Vec<u8>) {
        self.0.iter().for_each(|&v| put_u64(out, v));
    }

    fn read(b: &mut Bytes<'_>) -> Result<Self> {
        let mut v = [0u64; N];
        for x in v.iter_mut() {
            *x = b.varint()?;
        }
        Ok(Ids(v))
    }

    fn weight(&self) -> usize {
        8 * N
    }
}

fn by_ids<const N: usize>(a: &Ids<N>, b: &Ids<N>) -> Ordering {
    a.0.cmp(&b.0)
}

/// Which composite a lookup is for, and where in it: a triple term's ordinal
/// among the triple terms (`kind` 0) or a sequence's among the sequences
/// (`kind` 1), and the place.
struct Lookup {
    term: Term,
    value: Option<Value>,
    kind: u64,
    ordinal: u64,
    slot: u64,
}

impl Record for Lookup {
    fn write(&self, out: &mut Vec<u8>) {
        put_term(out, &self.term);
        put_u64(out, self.kind);
        put_u64(out, self.ordinal);
        put_u64(out, self.slot);
    }

    fn read(b: &mut Bytes<'_>) -> Result<Self> {
        let term = b.term()?;
        let value = term.as_literal().map(order::value_of);
        Ok(Lookup { term, value, kind: b.varint()?, ordinal: b.varint()?, slot: b.varint()? })
    }

    fn weight(&self) -> usize {
        term_bytes(&self.term) + 72
    }
}

/// How lookups are sorted, to be met with a section's terms in `order`.
fn lookup_order(order: TermOrder) -> fn(&Lookup, &Lookup) -> Ordering {
    match order {
        TermOrder::Fields => |a, b| compare(TermOrder::Fields, (&a.term, &a.value), (&b.term, &b.value)),
        TermOrder::Timeline => |a, b| compare(TermOrder::Timeline, (&a.term, &a.value), (&b.term, &b.value)),
    }
}

/// The places of a quad, as tags count them.
const GRAPH: u64 = 0;
const SUBJECT: u64 = 1;
const PREDICATE: u64 = 2;
const OBJECT: u64 = 3;

type TermSorter = Sorter<TermRecord, fn(&TermRecord, &TermRecord) -> Ordering>;
type IdSorter<const N: usize> = Sorter<Ids<N>, fn(&Ids<N>, &Ids<N>) -> Ordering>;
type LookupSorter = Sorter<Lookup, fn(&Lookup, &Lookup) -> Ordering>;

/// Builds a store from normalized quads with bounded memory, sorting on disk.
pub struct DiskStoreBuilder {
    ws: Arc<Workspace>,
    options: DiskOptions,
    threads: usize,
    sequence_index: bool,
    entities: TermSorter,
    predicates: TermSorter,
    literals: TermSorter,
    /// The small dictionaries of the literals section, noted as terms come.
    smalls: Smalls,
    /// The timezones of the literals, noted as they come: what says whether
    /// they may need another order than the one they are being sorted in.
    zones: Zones,
    rows: u64,
    source_quads: u64,
    /// Whether the store may hold sequences (`-rdfarray`).
    rdf_array: bool,
    /// The native arrays (`-arrays` and its settings, SPEC §7.6c, §7.6e).
    arrays: Option<ArrayOptions>,
    /// The zstd level asked for (`-zstd-level`); zstd's default when `None`.
    zstd_level: Option<i32>,
}

impl DiskStoreBuilder {
    /// A builder whose workspace is made in `options.workdir`, or else in
    /// `near`, the directory the store is to be written in.
    pub fn new(near: &Path, options: DiskOptions, sequence_index: bool, threads: usize) -> Result<Self> {
        let threads = crate::par::threads(threads);
        let parent = options.workdir.clone().unwrap_or_else(|| near.to_owned());
        let ws = Workspace::create(&parent)?;
        let budget = Budget { records: options.term_batch, bytes: options.spill_bytes, fan_in: options.fan_in };
        let sorter = |what| TermSorter::new(&ws, what, budget, threads, term_order(TermOrder::Fields));
        Ok(DiskStoreBuilder {
            entities: sorter("entities"),
            predicates: sorter("predicates"),
            literals: sorter("literals"),
            ws: Arc::clone(&ws),
            options,
            threads,
            sequence_index,
            smalls: Smalls::default(),
            zones: Zones::default(),
            rows: 0,
            source_quads: 0,
            rdf_array: false,
            arrays: None,
            zstd_level: None,
        })
    }

    /// Whether the store may hold RDF-array sequences (`-rdfarray`), as
    /// [`crate::writer::StoreBuilder::rdf_array`] has it; off, the default, a
    /// sequence is the error of the call that adds it. Set it before the
    /// first quad.
    pub fn rdf_array(mut self, on: bool) -> Self {
        self.rdf_array = on;
        self
    }

    /// Writes the native arrays too (`-arrays`), and with `only` in the
    /// options holds the numeric sequences only there (`-arrays-only`). It
    /// needs [`DiskStoreBuilder::rdf_array`].
    pub fn arrays(mut self, options: Option<ArrayOptions>) -> Self {
        self.arrays = options;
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
        self.rows
    }

    /// How many source quads were added, duplicates included: the store's `numQuads`.
    pub(crate) fn source_quads(&self) -> u64 {
        self.source_quads
    }

    /// Whether no quad was added.
    pub fn is_empty(&self) -> bool {
        self.rows == 0
    }

    /// Adds a source quad, already normalized. It counts toward `numQuads` (SPEC §9.6).
    pub fn add(&mut self, quad: &Quad) -> Result<()> {
        self.source_quads += 1;
        self.add_row(quad)
    }

    /// Adds a quad a writer derives, indexed like any other and not counted in `numQuads`.
    pub fn add_derived(&mut self, quad: &Quad) -> Result<()> {
        self.add_row(quad)
    }

    fn add_row(&mut self, quad: &Quad) -> Result<()> {
        let row = self.rows;
        self.rows += 1;
        self.entities.push(TermRecord::new(quad.graph.clone(), 4 * row + GRAPH))?;
        self.entities.push(TermRecord::new(quad.subject.clone(), 4 * row + SUBJECT))?;
        self.predicates.push(TermRecord::new(quad.predicate.clone(), 4 * row + PREDICATE))?;
        match (&quad.object, self.arrays.as_ref().filter(|a| a.only)) {
            (Term::Sequence(elements), Some(options)) => {
                // `-arrays-only`: a sequence that packs as numbers may be held only in the
                // arrays, so its elements are not sent; another's are, its sequences marked.
                if !packs_as_numbers(elements, options.min_leaves) {
                    self.walk(elements)?;
                }
                self.literals.push(TermRecord::new(quad.object.clone(), 4 * row + OBJECT))
            }
            _ => self.object(&quad.object, 4 * row + OBJECT),
        }
    }

    /// `-arrays-only`: the elements of a sequence stored with its elements,
    /// a sequence among them tagged [`NESTED`] and its own elements sent too.
    fn walk(&mut self, elements: &[Option<Term>]) -> Result<()> {
        for e in elements.iter().flatten() {
            match e {
                Term::Sequence(inner) => {
                    self.walk(inner)?;
                    self.literals.push(TermRecord::new(e.clone(), NESTED))?;
                }
                other => self.object(other, INSIDE)?,
            }
        }
        Ok(())
    }

    /// An object, or a term inside one, to its section, and through a triple
    /// term or a sequence every term inside it (SPEC §7.6a, §7.6b).
    fn object(&mut self, term: &Term, tag: u64) -> Result<()> {
        match term {
            Term::Iri(_) | Term::Blank(_) => self.entities.push(TermRecord::new(term.clone(), tag)),
            Term::Literal(_) => {
                self.smalls.note(term);
                let record = TermRecord::new(term.clone(), tag);
                record.value.iter().for_each(|v| self.zones.note(v));
                self.literals.push(record)
            }
            Term::Triple(t) => {
                self.entities.push(TermRecord::new(t.subject.clone(), INSIDE))?;
                self.predicates.push(TermRecord::new(t.predicate.clone(), INSIDE))?;
                self.object(&t.object, INSIDE)?;
                self.literals.push(TermRecord::new(term.clone(), tag))
            }
            Term::Sequence(_) if !self.rdf_array => Err(super::sequence_refused(term)),
            Term::Sequence(elements) => {
                for e in elements.iter().flatten() {
                    self.object(e, INSIDE)?;
                }
                self.literals.push(TermRecord::new(term.clone(), tag))
            }
        }
    }

    /// Writes the store to `dest` in `container`.
    pub fn write_in(self, dest: &Path, container: Container) -> Result<()> {
        self.write_versioned(dest, container).map(|_| ())
    }

    /// Writes the store to `dest` in `container`: its format version.
    pub(crate) fn write_versioned(self, dest: &Path, container: Container) -> Result<u32> {
        super::check_rdf_array(self.rdf_array, self.sequence_index, self.arrays.is_some())?;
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
        let DiskStoreBuilder {
            ws,
            options,
            threads,
            sequence_index,
            entities,
            predicates,
            literals,
            smalls,
            zones,
            rows,
            source_quads,
            rdf_array,
            arrays,
            zstd_level,
        } = self;
        let level = zstd_level.unwrap_or(crate::bits::zstd::DEFAULT_LEVEL);
        if let Some(a) = &arrays {
            a.check()?;
        }
        let id_budget = Budget { records: options.id_batch, bytes: usize::MAX, fan_in: options.fan_in };
        let term_budget = Budget { records: options.term_batch, bytes: options.spill_bytes, fan_in: options.fan_in };
        let bg = ".BG";
        w.group(bg)?;
        w.attr(bg, "numQuads", source_quads as i64)?;
        let (order, literals) = in_an_order(literals, &zones, &ws, term_budget, threads)?;
        let mut version = super::format_version(rdf_array, false, order);
        w.attr(bg, "formatVersion", version as i32)?;
        let dictionary = format!("{bg}/{DICTIONARY}");
        w.group(&dictionary)?;
        let wsr = Some(&*ws);
        let (entity_terms, predicate_terms, literal_terms) =
            (ws.file("entity-terms"), ws.file("predicate-terms"), ws.file("literal-terms"));
        let placed = || -> IdSorter<2> { Sorter::new(&ws, "placed", id_budget, threads, by_ids::<2>) };
        let section =
            |literal: bool, smalls: Smalls| SectionBuilder::new(Some(Arc::clone(&ws)), literal, smalls, sequence_index, threads, level);

        // The three sections at once, each merged into its terms in id order:
        // its section built (into a plan of the workspace's files, written
        // in order below), and each of its terms' places in the quads, its id
        // in its section (a literal's made an object's below).
        let (merged_entities, merged_predicates, merged_literals) = std::thread::scope(|scope| {
            let entities_job = scope.spawn(|| -> Result<_> {
                let (mut graphs, mut subjects, mut objects) =
                    (Column::new(wsr, "graphs")?, Column::new(wsr, "subjects")?, Column::new(wsr, "objects")?);
                let (mut builder, mut placed) = (section(false, Smalls::default())?, placed());
                let count = merge_section("entities", order, entities, &entity_terms, &mut builder, &mut placed, |_, id, met| {
                    if met.places & 1 << GRAPH != 0 {
                        graphs.push(id)?;
                    }
                    if met.places & 1 << SUBJECT != 0 {
                        subjects.push(id)?;
                    }
                    if met.places & 1 << OBJECT != 0 {
                        objects.push(id)?;
                    }
                    Ok(false)
                })?;
                let mut plan = Plan::default();
                builder.finish(&mut plan, &format!("{dictionary}/entities"), count, None)?;
                Ok((plan, count, placed, [graphs, subjects, objects]))
            });
            let predicates_job = scope.spawn(|| -> Result<_> {
                let (mut builder, mut placed) = (section(false, Smalls::default())?, placed());
                merge_section("predicates", order, predicates, &predicate_terms, &mut builder, &mut placed, |_, _, _| Ok(false))?;
                Ok((builder, placed))
            });
            // The literals, here; the ids of the terms inside composites are looked up after.
            let literals_job = || -> Result<_> {
                let lookups = || -> LookupSorter { Sorter::new(&ws, "lookups", term_budget, threads, lookup_order(order)) };
                let (mut entity_lookups, mut predicate_lookups, mut literal_lookups) = (lookups(), lookups(), lookups());
                let mut element_ids: IdSorter<3> = Sorter::new(&ws, "element-ids", id_budget, threads, by_ids::<3>);
                let mut objects = Column::new(wsr, "literal-objects")?;
                let (mut builder, mut placed) = (section(true, smalls)?, placed());
                let (mut triples, mut sequences) = (0u64, 0u64);
                // -arrays: the suffix classified as it comes; -arrays-only: which sequences are
                // held only in the arrays, and their parts, to find which classes share values.
                let mut classified = arrays.as_ref().map(ArraysBuilder::new);
                let only = arrays.as_ref().filter(|a| a.only).map(|a| a.min_leaves);
                let (mut held, mut probes) = (Vec::new(), lookups());
                let count = merge_section("literals", order, literals, &literal_terms, &mut builder, &mut placed, |term, id, met| {
                    let object = met.places & 1 << OBJECT != 0;
                    if object {
                        objects.push(id)?;
                    }
                    let to_entities = |t: &Term| matches!(t, Term::Iri(_) | Term::Blank(_));
                    match term {
                        Term::Triple(t) => {
                            let lookup = |term: &Term, slot| Lookup {
                                value: term.as_literal().map(order::value_of),
                                term: term.clone(),
                                kind: 0,
                                ordinal: triples,
                                slot,
                            };
                            entity_lookups.push(lookup(&t.subject, 0))?;
                            predicate_lookups.push(lookup(&t.predicate, 1))?;
                            let object = lookup(&t.object, 2);
                            if to_entities(&t.object) {
                                entity_lookups.push(object)?
                            } else {
                                literal_lookups.push(object)?
                            }
                            triples += 1;
                        }
                        Term::Sequence(elements) => {
                            // Held only in the arrays: a quad's object that packs as numbers, held
                            // by no sequence stored with its elements (SPEC §7.6e).
                            let candidate = only.is_some_and(|min| object && packs_as_numbers(elements, min));
                            let held_only = candidate && !met.nested;
                            if let Some(c) = &mut classified {
                                c.push(object, candidate && met.nested, elements);
                            }
                            if held_only {
                                held.push(sequences);
                                probe_parts(&mut probes, elements, sequences)?;
                            } else {
                                for (slot, e) in elements.iter().enumerate() {
                                    match e {
                                        // 0 is an empty slot (SPEC §7.6b).
                                        None => element_ids.push(Ids([sequences, slot as u64, 0]))?,
                                        Some(t) => {
                                            let lookup = Lookup {
                                                value: t.as_literal().map(order::value_of),
                                                term: t.clone(),
                                                kind: 1,
                                                ordinal: sequences,
                                                slot: slot as u64,
                                            };
                                            if to_entities(t) { entity_lookups.push(lookup)? } else { literal_lookups.push(lookup)? }
                                        }
                                    }
                                }
                            }
                            sequences += 1;
                            return Ok(held_only);
                        }
                        _ => {}
                    }
                    Ok(false)
                })?;
                let arrays_part = (classified, held, probes, count);
                Ok((builder, placed, objects, [entity_lookups, predicate_lookups, literal_lookups], element_ids, arrays_part))
            };
            let literals = literals_job();
            fn joined<T>(h: std::thread::ScopedJoinHandle<'_, T>) -> T {
                h.join().unwrap_or_else(|e| std::panic::resume_unwind(e))
            }
            (joined(entities_job), joined(predicates_job), literals)
        });
        let (entities_plan, num_entities, placed_entities, [mut graphs, mut subjects, mut objects]) = merged_entities?;
        let (predicates_builder, placed_predicates) = merged_predicates?;
        let (
            mut literals_builder,
            placed_literals,
            literal_objects,
            [entity_lookups, predicate_lookups, literal_lookups],
            mut element_ids,
            (classified, held, probes, num_literals),
        ) = merged_literals?;
        entities_plan.apply(w)?;
        predicates_builder.finish(w, &format!("{dictionary}/predicates"), num_entities, None)?;

        // The composites' terms looked up in each section.
        let mut triple_ids: IdSorter<3> = Sorter::new(&ws, "triple-ids", id_budget, threads, by_ids::<3>);
        for (sorter, terms, base) in
            [(entity_lookups, &entity_terms, 0), (predicate_lookups, &predicate_terms, 0), (literal_lookups, &literal_terms, num_entities)]
        {
            look_up(sorter, terms, base, &mut triple_ids, &mut element_ids)?;
        }
        let mut triple_terms = Column::new(wsr, "triple-terms")?;
        let mut merged = triple_ids.finish()?;
        while let Some(Ids([_, _, id])) = merged.next()? {
            triple_terms.push(id)?;
        }
        let mut elements = Column::new(wsr, "elements")?;
        let mut pairs: IdSorter<2> = Sorter::new(&ws, "element-pairs", id_budget, threads, by_ids::<2>);
        let mut merged = element_ids.finish()?;
        while let Some(Ids([ordinal, _, id])) = merged.next()? {
            elements.push(id)?;
            if sequence_index {
                pairs.push(Ids([id, ordinal]))?;
            }
        }
        // The element index (SPEC §7.6d), as `sequence_index` makes it: its pairs sorted, each once.
        let index = if sequence_index {
            let (mut ids, mut first, mut ordinals) =
                (Column::new(wsr, "index-ids")?, Column::new(wsr, "index-first")?, Column::new(wsr, "index-ordinals")?);
            let mut merged = pairs.finish()?;
            let mut last: Option<[u64; 2]> = None;
            while let Some(Ids(pair)) = merged.next()? {
                if last == Some(pair) {
                    continue;
                }
                if last.is_none_or(|l| l[0] != pair[0]) {
                    ids.push(pair[0])?;
                    first.push(ordinals.len())?;
                }
                ordinals.push(pair[1])?;
                last = Some(pair);
            }
            first.push(ordinals.len())?;
            Some([ids, first, ordinals])
        } else {
            None
        };
        // The native arrays (SPEC §7.6c), and with -arrays-only (§7.6e) the classes that share
        // values with the dictionary: those of a row one of whose parts the literals hold.
        let arrays = match (classified, &arrays) {
            (Some(classified), Some(options)) => {
                let first_object_id = num_entities + num_literals - classified.len() as u64 + 1;
                let mut a = classified.finish(first_object_id, !held.is_empty());
                if let Some(&k) = held.iter().find(|&&k| !a.numeric_class_holds(k as usize)) {
                    return Err(Error::invalid(format!(
                        "-arrays-only left sequence {} without its elements, but no tensor or ragged class holds it: an internal error",
                        first_object_id + k
                    )));
                }
                if !held.is_empty() {
                    let sharing = probe(probes, &literal_terms, order)?;
                    a.mark_shared(|id| sharing.contains(&(id - first_object_id)));
                    version = super::format_version(rdf_array, true, order);
                    w.attr(bg, "formatVersion", version as i32)?;
                }
                (!a.is_empty()).then_some((a, options.compress))
            }
            _ => None,
        };
        if let Some((a, _)) = &arrays {
            literals_builder.sequence_arrays(a.classes().to_vec(), !held.is_empty());
        }
        literals_builder.finish(w, &format!("{dictionary}/literals"), num_entities, Some(Composites { triple_terms, elements, index }))?;

        // The role lists (SPEC §7.8): the literals' objects after the entities'.
        let mut literal_objects = literal_objects;
        literal_objects.for_each(|id| objects.push(num_entities + id))?;
        for (name, col) in [("graphs", &mut graphs), ("subjects", &mut subjects), ("objects", &mut objects)] {
            super::emit::put_blocked(w, wsr, &format!("{dictionary}/{name}"), col)?;
        }

        // The quads as ids (SPEC §7.1), each row's four places in turn from
        // the three sections' records, into both indexes' orders.
        let tuple_budget = Budget { records: options.id_batch, bytes: usize::MAX, fan_in: options.fan_in };
        let mut gspo: IdSorter<4> = Sorter::new(&ws, "gspo", tuple_budget, threads, by_ids::<4>);
        let mut gpos: IdSorter<4> = Sorter::new(&ws, "gpos", tuple_budget, threads, by_ids::<4>);
        let mut sources = [placed_entities.finish()?, placed_predicates.finish()?, placed_literals.finish()?];
        let mut heads: [Option<Ids<2>>; 3] = [sources[0].next()?, sources[1].next()?, sources[2].next()?];
        let (mut row, mut expected) = ([0u64; 4], 0u64);
        while let Some(i) = (0..3).filter(|&i| heads[i].is_some()).min_by_key(|&i| heads[i].expect("some").0[0]) {
            let Ids([tag, id]) = heads[i].take().expect("some");
            heads[i] = sources[i].next()?;
            if tag != expected {
                return Err(Error::invalid(format!("the disk engine lost a place of row {}: an internal error", expected / 4)));
            }
            // A literal's id in its section, made its id in the object space.
            row[(tag & 3) as usize] = if i == 2 { num_entities + id } else { id };
            expected += 1;
            if tag & 3 == OBJECT {
                let [g, s, p, o] = row;
                gspo.push(Ids([g, s, p, o]))?;
                gpos.push(Ids([g, p, o, s]))?;
            }
        }
        if expected != 4 * rows {
            return Err(Error::invalid("the disk engine lost a row: an internal error"));
        }

        // The two indexes (SPEC §8) at once, sized as the in-memory engine sizes them.
        let max_ones = rows + num_entities + 128;
        let index = |name: &str, sorter: IdSorter<4>, letters: [char; 3]| -> Result<Plan> {
            let mut index = IndexBuilder::new(Some(Arc::clone(&ws)), letters, num_entities, max_ones)?;
            let mut merged = sorter.finish()?;
            while let Some(Ids(k)) = merged.next()? {
                index.push(k)?;
            }
            let mut plan = Plan::default();
            index.finish(&mut plan, &format!("{bg}/{name}"))?;
            Ok(plan)
        };
        let (gspo, gpos) = crate::par::join(threads, || index("GSPO", gspo, ['s', 'p', 'o']), || index("GPOS", gpos, ['p', 'o', 's']));
        gspo?.apply(w)?;
        gpos?.apply(w)?;
        // The arrays last, after the indexes, as the reference writes them.
        if let Some((a, compress)) = &arrays {
            a.write(w, bg, *compress)?;
        }
        Ok(version)
    }
}

/// The order the store is written in, and the literals sorted in it, which
/// were sorted in the order of the versions up to v8 as they came. Where that
/// one goes round in a circle on them ([`crate::order::zones`]) they are sorted
/// again, and so are first, to know, those a circle can be among.
fn in_an_order(
    mut literals: TermSorter,
    zones: &Zones,
    ws: &Arc<Workspace>,
    budget: Budget,
    threads: usize,
) -> Result<(TermOrder, TermSorter)> {
    if !zones.may_circle() {
        return Ok((TermOrder::Fields, literals));
    }
    let utc: fn(&TermRecord, &TermRecord) -> Ordering = |a, b| match (&a.term, &a.value, &b.term, &b.value) {
        (Term::Literal(x), Some(vx), Term::Literal(y), Some(vy)) => at_utc(x, vx, y, vy),
        _ => Ordering::Equal,
    };
    let mut concerned = TermSorter::new(ws, "zones", budget, threads, utc);
    literals.each(|r| match &r.value {
        Some(v) if zones.concerns(v) => concerned.push(TermRecord { term: r.term.clone(), tag: INSIDE, value: r.value.clone() }),
        _ => Ok(()),
    })?;
    let mut merged = concerned.finish()?;
    let (mut circle, mut last) = (Circle::default(), None);
    while let Some(r) = merged.next()? {
        if last.as_ref() == Some(&r.term) {
            continue;
        }
        if let (Term::Literal(l), Some(v)) = (&r.term, &r.value)
            && circle.closes(l, v)
        {
            drop(merged);
            let mut sorted = TermSorter::new(ws, "literals", budget, threads, term_order(TermOrder::Timeline));
            literals.drain(|r| sorted.push(r))?;
            return Ok((TermOrder::Timeline, sorted));
        }
        last = Some(r.term);
    }
    Ok((TermOrder::Fields, literals))
}

/// `-arrays-only`: every leaf and inner sequence of the held sequence with
/// ordinal `ordinal`, at every depth, to be looked for among the literals.
fn probe_parts(probes: &mut LookupSorter, elements: &[Option<Term>], ordinal: u64) -> Result<()> {
    for e in elements.iter().flatten() {
        probes.push(Lookup { value: e.as_literal().map(order::value_of), term: e.clone(), kind: 2, ordinal, slot: 0 })?;
        if let Term::Sequence(inner) = e {
            probe_parts(probes, inner, ordinal)?;
        }
    }
    Ok(())
}

/// The ordinals of the sequences one of whose probed parts is among the
/// section's terms at `terms`: both in the section's order, merged.
fn probe(sorter: LookupSorter, terms: &Path, order: TermOrder) -> Result<std::collections::HashSet<u64>> {
    let mut merged = sorter.finish()?;
    let mut file = TermFile::open(terms)?;
    let with_value = |t: Term| {
        let value = t.as_literal().map(order::value_of);
        (t, value)
    };
    let mut current = file.next()?.map(with_value);
    let mut found = std::collections::HashSet::new();
    while let Some(l) = merged.next()? {
        while let Some((t, v)) = &current {
            match compare(order, (t, v), (&l.term, &l.value)) {
                Ordering::Less => current = file.next()?.map(with_value),
                Ordering::Equal => {
                    found.insert(l.ordinal);
                    break;
                }
                Ordering::Greater => break,
            }
        }
    }
    Ok(found)
}

/// The nodes a section builder takes at once.
const NODE_BATCH: usize = 1 << 16;

/// The resolver of a batch of a section whose composites' parts are looked
/// up after it: the sequences of the batch held only in the arrays, by address.
struct Later(std::collections::HashSet<usize>);

impl Resolve for Later {
    fn triple(&self, _: &TripleTerm) -> Result<Option<[u64; 3]>> {
        Ok(None)
    }

    fn element(&self, _: &Term) -> Result<Option<u64>> {
        Ok(None)
    }

    fn held_only(&self, t: &Term) -> bool {
        !self.0.is_empty() && self.0.contains(&(t as *const Term as usize))
    }
}

/// What the records of one term said: the places of the quads it is in, and
/// whether a sequence stored with its elements holds it (`-arrays-only`).
#[derive(Clone, Copy, Default)]
struct Met {
    places: u8,
    nested: bool,
}

/// Merges a section's runs, sorted in `order`: each new term, the next id, goes to `section`,
/// to the file `terms` (for the lookups) and to `each` with what its records
/// said, which answers whether the term is a sequence held only in the
/// arrays; each of its places, with its id in the section, to `placed`. The
/// section's size.
fn merge_section(
    name: &str,
    order: TermOrder,
    sorter: TermSorter,
    terms: &Path,
    section: &mut SectionBuilder,
    placed: &mut IdSorter<2>,
    mut each: impl FnMut(&Term, u64, Met) -> Result<bool>,
) -> Result<u64> {
    let mut merged = sorter.finish()?;
    let mut out = BufWriter::with_capacity(1 << 16, File::create(terms)?);
    let mut buf = Vec::new();
    let mut batch: Vec<(Term, bool)> = Vec::with_capacity(NODE_BATCH);
    let flush = |batch: &mut Vec<(Term, bool)>, section: &mut SectionBuilder| -> Result<()> {
        let nodes: Vec<&Term> = batch.iter().map(|(t, _)| t).collect();
        let held = batch.iter().filter(|(_, held)| *held).map(|(t, _)| t as *const Term as usize).collect();
        section.push_batch(&nodes, &Later(held))?;
        batch.clear();
        Ok(())
    };
    // A term is handed on once its records are read: what they say decides how it is stored.
    let mut done = |term: Term, id: u64, met: Met, batch: &mut Vec<(Term, bool)>, section: &mut SectionBuilder| -> Result<()> {
        let held = each(&term, id, met)?;
        buf.clear();
        put_term(&mut buf, &term);
        out.write_all(&(buf.len() as u32).to_le_bytes())?;
        out.write_all(&buf)?;
        batch.push((term, held));
        if batch.len() == NODE_BATCH {
            flush(batch, section)?;
        }
        Ok(())
    };
    let (mut id, mut met) = (0u64, Met::default());
    let mut prev: Option<TermRecord> = None;
    while let Some(rec) = merged.next()? {
        let same = prev.as_ref().is_some_and(|p| p.term == rec.term);
        if !same {
            if let Some(p) = prev.take() {
                match compare(order, (&p.term, &p.value), (&rec.term, &rec.value)) {
                    Ordering::Less => {}
                    other => return Err(rank_error(name, &p.term, &rec.term, other)),
                }
                done(p.term, id, met, &mut batch, section)?;
            }
            id += 1;
            met = Met::default();
        }
        if rec.tag < NESTED {
            met.places |= 1 << (rec.tag & 3);
            placed.push(Ids([rec.tag, id]))?;
        }
        met.nested |= rec.tag == NESTED;
        prev = Some(rec);
    }
    if let Some(p) = prev {
        done(p.term, id, met, &mut batch, section)?;
    }
    flush(&mut batch, section)?;
    out.flush()?;
    Ok(id)
}

/// A section's terms, as `merge_section` wrote them, read in id order.
struct TermFile {
    r: BufReader<File>,
    buf: Vec<u8>,
}

impl TermFile {
    fn open(path: &Path) -> Result<Self> {
        Ok(TermFile { r: BufReader::with_capacity(1 << 16, File::open(path)?), buf: Vec::new() })
    }

    fn next(&mut self) -> Result<Option<Term>> {
        let mut len = [0u8; 4];
        match self.r.read_exact(&mut len) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof => return Ok(None),
            Err(e) => return Err(e.into()),
        }
        self.buf.resize(u32::from_le_bytes(len) as usize, 0);
        self.r.read_exact(&mut self.buf)?;
        Bytes::new(&self.buf).term().map(Some)
    }
}

/// Finds each looked-up term among a section's terms - both in the
/// section's order - and records its id, plus `base`, for its composite.
fn look_up(sorter: LookupSorter, terms: &Path, base: u64, triple_ids: &mut IdSorter<3>, element_ids: &mut IdSorter<3>) -> Result<()> {
    let mut merged = sorter.finish()?;
    let mut file = TermFile::open(terms)?;
    let (mut current, mut id): (Option<Term>, u64) = (None, 0);
    while let Some(l) = merged.next()? {
        while current.as_ref() != Some(&l.term) {
            current = file.next()?;
            id += 1;
            if current.is_none() {
                return Err(Error::invalid(format!("a term inside a triple term or a sequence has no dictionary entry: {}", l.term)));
            }
        }
        let target = if l.kind == 0 { &mut *triple_ids } else { &mut *element_ids };
        target.push(Ids([l.ordinal, l.slot, base + id]))?;
    }
    Ok(())
}
