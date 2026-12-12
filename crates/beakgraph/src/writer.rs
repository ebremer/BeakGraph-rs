//! Writing a store (SPEC §7, §8): the in-memory engine.
//!
//! Quads are collected, their terms sorted into the three sections of the
//! dictionary - ids are ranks in the term order of SPEC §6 - and the quads,
//! as tuples of ids, sorted twice into the indexes `GSPO` and `GPOS`. Every
//! dataset is the one the reference's writers make from the same quads.

use std::cmp::Ordering;
use std::collections::HashMap;
use std::path::Path;

use crate::bits::fcd::{BLOCK_SIZE, COMPRESSION_THRESHOLD};
use crate::bits::{BitPackedWriter, BlockedBytes, FcdWriter, RankDirectoryWriter, column_width, min_bits};
use crate::container::{Container, StoreWriter};
use crate::dict::DataType;
use crate::order::{self, Value};
use crate::store::{DICTIONARY, FORMAT_VERSION};
use crate::term::{Direction, Quad, Term, XSD, has_scheme};
use crate::{Error, Result};

/// The terms of one section in the order they were met, and where each is.
#[derive(Default)]
struct Interner {
    index: HashMap<Term, u32>,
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
}

/// A sort that takes any comparison: the standard ones may panic on one that
/// is not a total order, and the reference's order is not one on every input
/// (TODO.md, "Defects found in the reference"). A stable merge sort.
fn merge_sort(items: &mut Vec<u32>, cmp: &impl Fn(u32, u32) -> Ordering) {
    let n = items.len();
    let mut scratch = items.clone();
    let mut width = 1;
    while width < n {
        for start in (0..n).step_by(2 * width) {
            let (mid, end) = ((start + width).min(n), (start + 2 * width).min(n));
            let (mut i, mut j, mut k) = (start, mid, start);
            while i < mid && j < end {
                if cmp(items[j], items[i]) == Ordering::Less {
                    scratch[k] = items[j];
                    j += 1;
                } else {
                    scratch[k] = items[i];
                    i += 1;
                }
                k += 1;
            }
            scratch[k..k + mid - i].copy_from_slice(&items[i..mid]);
            k += mid - i;
            scratch[k..k + end - j].copy_from_slice(&items[j..end]);
        }
        std::mem::swap(items, &mut scratch);
        width *= 2;
    }
}

/// A section's terms in id order: `sorted[id - 1]` is the index of the term
/// with that id, and `rank[index]` the id of a term.
struct Ranked {
    sorted: Vec<u32>,
    rank: Vec<u32>,
}

fn rank_section(name: &str, terms: &[Term], cmp: impl Fn(u32, u32) -> Ordering) -> Result<Ranked> {
    let mut sorted: Vec<u32> = (0..terms.len() as u32).collect();
    merge_sort(&mut sorted, &cmp);
    for pair in sorted.windows(2) {
        match cmp(pair[0], pair[1]) {
            Ordering::Less => {}
            Ordering::Equal => {
                return Err(Error::invalid(format!(
                    "dictionary '{name}': two terms compare equal and would share one id: {} and {}",
                    terms[pair[0] as usize], terms[pair[1] as usize]
                )));
            }
            Ordering::Greater => {
                return Err(Error::invalid(format!(
                    "dictionary '{name}': the format's term order is not consistent over these terms, so no store can hold them: {} sorts after {} (literals of xsd:time, gDay, gMonth or gMonthDay in several timezones do this; see TODO.md, \"Defects found in the reference\")",
                    terms[pair[0] as usize], terms[pair[1] as usize]
                )));
            }
        }
    }
    let mut rank = vec![0u32; terms.len()];
    for (position, &index) in sorted.iter().enumerate() {
        rank[index as usize] = position as u32 + 1;
    }
    Ok(Ranked { sorted, rank })
}

/// A bit-packed dataset with its two attributes.
fn put_packed(w: &mut StoreWriter, path: &str, values: &[u64], width: u32) -> Result<()> {
    if values.is_empty() {
        // A sequence of no bytes is not written (SPEC §5.1).
        return Ok(());
    }
    w.array(path, &BitPackedWriter::pack(values, width))?;
    w.attr(path, "width", width as i32)?;
    w.attr(path, "numEntries", values.len() as i64)
}

/// A block-structured dataset and its directory (SPEC §5.1a). Returns whether there was anything to write.
fn put_blocked(w: &mut StoreWriter, path: &str, values: &[u64]) -> Result<bool> {
    let Some(b) = BlockedBytes::encode(values) else {
        return Ok(false);
    };
    w.array(path, &b.data)?;
    w.attr(path, "numEntries", b.num_entries as i64)?;
    w.attr(path, "blockEntries", b.block_entries as i32)?;
    w.attr(path, "width", b.width as i32)?;
    w.array(&format!("{path}_blocks"), &b.directory)?;
    Ok(true)
}

/// A front-coded dictionary group (SPEC §5.5).
fn put_fcd(w: &mut StoreWriter, path: &str, fcd: FcdWriter) -> Result<()> {
    if fcd.is_empty() {
        return Ok(());
    }
    let f = fcd.finish();
    w.group(path)?;
    w.attr(path, "blockSize", BLOCK_SIZE as i32)?;
    w.attr(path, "numBlocks", f.num_blocks as i64)?;
    w.attr(path, "numEntries", f.num_entries as i64)?;
    w.attr(path, "compression_threshold", COMPRESSION_THRESHOLD as i32)?;
    w.array(&format!("{path}/stringbuffer"), &f.stringbuffer)?;
    w.array(&format!("{path}/offsets"), &f.offsets)?;
    w.attr(&format!("{path}/offsets"), "numEntries", f.num_blocks as i64)?;
    w.array(&format!("{path}/compressed"), &f.compressed)?;
    w.attr(&format!("{path}/compressed"), "width", 1i32)?;
    w.attr(&format!("{path}/compressed"), "numEntries", f.num_entries as i64)
}

/// One level of an index while it is built: ids, run starts, and the directory over them.
#[derive(Default)]
struct LevelWriter {
    ids: Vec<u64>,
    bits: Vec<u64>,
    directory: RankDirectoryWriter,
}

impl LevelWriter {
    fn push(&mut self, id: u64, starts_run: bool) {
        self.ids.push(id);
        self.bits.push(starts_run as u64);
        self.directory.push(starts_run);
    }
}

impl StoreBuilder {
    /// An empty store.
    pub fn new() -> Self {
        StoreBuilder::default()
    }

    /// Writes the element index of the sequences too (`-seqindex`, SPEC
    /// §7.6d): which sequences hold each element. Off by default, as in the
    /// reference; a store without sequences, or whose sequences are all `()`,
    /// has none either way.
    pub fn sequence_index(mut self, on: bool) -> Self {
        self.sequence_index = on;
        self
    }

    /// How many quads were added, duplicates included.
    pub fn len(&self) -> u64 {
        self.quads.len() as u64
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
        let o = self.object(&quad.object);
        self.quads.push((g, s, p, o));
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
        let mut w = StoreWriter::create_in(dest, container)?;
        self.write_to(&mut w)?;
        w.commit()
    }

    fn write_to(self, w: &mut StoreWriter) -> Result<()> {
        let bg = ".BG";
        w.group(bg)?;
        w.attr(bg, "numQuads", self.source_quads as i64)?;
        w.attr(bg, "formatVersion", FORMAT_VERSION as i32)?;
        let dictionary = format!("{bg}/{DICTIONARY}");
        w.group(&dictionary)?;

        // Ids are ranks in the term order (SPEC §6), section by section.
        let entities = rank_section("entities", &self.entities.terms, |a, b| {
            order::compare(&self.entities.terms[a as usize], &self.entities.terms[b as usize])
        })?;
        let predicates = rank_section("predicates", &self.predicates.terms, |a, b| {
            order::compare(&self.predicates.terms[a as usize], &self.predicates.terms[b as usize])
        })?;
        // A literal's value is worked out once, not at every comparison.
        let values: Vec<Option<Value>> = self.literals.terms.iter().map(|t| t.as_literal().map(order::value_of)).collect();
        let literals = rank_section("literals", &self.literals.terms, |a, b| {
            match (&self.literals.terms[a as usize], &self.literals.terms[b as usize]) {
                (Term::Literal(x), Term::Literal(y)) => {
                    let (vx, vy) = (values[a as usize].as_ref().expect("a literal"), values[b as usize].as_ref().expect("a literal"));
                    order::compare_valued(x, vx, y, vy)
                }
                (x, y) => order::compare(x, y),
            }
        })?;
        let num_entities = self.entities.terms.len() as u64;
        let num_predicates = self.predicates.terms.len() as u64;
        let num_literals = self.literals.terms.len() as u64;

        let ids = Ids { builder: &self, entities: &entities, predicates: &predicates, literals: &literals, num_entities };
        self.write_section(w, &format!("{dictionary}/entities"), &self.entities.terms, &entities, false, &ids)?;
        self.write_section(w, &format!("{dictionary}/predicates"), &self.predicates.terms, &predicates, false, &ids)?;
        self.write_section(w, &format!("{dictionary}/literals"), &self.literals.terms, &literals, true, &ids)?;

        // The quads as ids (SPEC §7.1).
        let mut tuples: Vec<[u64; 4]> = self
            .quads
            .iter()
            .map(|&(g, s, p, o)| {
                [
                    entities.rank[g as usize] as u64,
                    entities.rank[s as usize] as u64,
                    predicates.rank[p as usize] as u64,
                    match o {
                        ObjectRef::Entity(i) => entities.rank[i as usize] as u64,
                        ObjectRef::Literal(i) => num_entities + literals.rank[i as usize] as u64,
                    },
                ]
            })
            .collect();

        // The role lists: which ids occur as a graph, a subject, an object (SPEC §7.8).
        for (name, position) in [("graphs", 0), ("subjects", 1), ("objects", 3)] {
            let mut used: Vec<u64> = tuples.iter().map(|t| t[position]).collect();
            used.sort_unstable();
            used.dedup();
            put_blocked(w, &format!("{dictionary}/{name}"), &used)?;
        }

        // The two indexes (SPEC §8). The directory's superblock entries are sized
        // as the reference sizes them: by the rows before deduplication.
        let max_ones = tuples.len() as u64 + num_entities + 128;
        let _ = (num_predicates, num_literals);
        for (name, order, letters) in [("GSPO", [0usize, 1, 2, 3], ['s', 'p', 'o']), ("GPOS", [0, 2, 3, 1], ['p', 'o', 's'])] {
            tuples.sort_unstable_by_key(|t| [t[order[0]], t[order[1]], t[order[2]], t[order[3]]]);
            let group = format!("{bg}/{name}");
            w.group(&group)?;
            let mut levels: [LevelWriter; 3] = Default::default();
            let pad = |levels: &mut [LevelWriter; 3], count: u64| {
                // An entity that names no graph owns one dummy row a level (SPEC §8.2).
                for _ in 0..count {
                    for level in levels.iter_mut() {
                        level.push(0, true);
                    }
                }
            };
            let mut last: Option<[u64; 4]> = None;
            for t in &tuples {
                let k = [t[order[0]], t[order[1]], t[order[2]], t[order[3]]];
                if last == Some(k) {
                    continue; // a duplicate quad (SPEC §9.7)
                }
                let change0 = last.is_none_or(|l| l[0] != k[0]);
                let change1 = change0 || last.is_none_or(|l| l[1] != k[1]);
                let change2 = change1 || last.is_none_or(|l| l[2] != k[2]);
                if change0 {
                    pad(&mut levels, k[0] - last.map_or(0, |l| l[0]) - 1);
                }
                levels[2].push(k[3], change2);
                if change2 {
                    levels[1].push(k[2], change1);
                }
                if change1 {
                    levels[0].push(k[1], change0);
                }
                last = Some(k);
            }
            pad(&mut levels, num_entities - last.map_or(0, |l| l[0]));
            for (level, c) in levels.into_iter().zip(letters) {
                put_packed(w, &format!("{group}/B{c}"), &level.bits, 1)?;
                put_blocked(w, &format!("{group}/S{c}"), &level.ids)?;
                let d = level.directory.finish(max_ones);
                for (prefix, bytes, width, entries) in [("SB", &d.sb, d.sb_width, d.sb_entries), ("BB", &d.bb, d.bb_width, d.bb_entries)] {
                    let path = format!("{group}/{prefix}{c}");
                    w.array(&path, bytes)?;
                    w.attr(&path, "width", width as i32)?;
                    w.attr(&path, "numEntries", entries as i64)?;
                }
            }
        }
        Ok(())
    }

    /// One section of the dictionary: its per-node columns and value stores (SPEC §7.2, §7.3).
    fn write_section(
        &self,
        w: &mut StoreWriter,
        path: &str,
        terms: &[Term],
        ranked: &Ranked,
        literal_section: bool,
        ids: &Ids<'_>,
    ) -> Result<()> {
        if terms.is_empty() {
            // A section a store does not need is absent (SPEC §7.9).
            return Ok(());
        }
        let n = terms.len();
        w.group(path)?;
        let in_order = || ranked.sorted.iter().map(|&i| &terms[i as usize]);

        // The small dictionaries first: every literal's datatype, every language tag, sorted as strings.
        let mut datatype_iris: Vec<&str> = in_order().filter_map(Term::as_literal).map(|l| l.datatype()).collect();
        datatype_iris.sort_unstable_by(|a, b| order::utf16::cmp(a, b));
        datatype_iris.dedup();
        let mut languages: Vec<&str> = in_order().filter_map(Term::as_literal).filter_map(|l| l.language()).collect();
        languages.sort_unstable_by(|a, b| order::utf16::cmp(a, b));
        languages.dedup();
        let any_direction = in_order().filter_map(Term::as_literal).any(|l| l.direction().is_some());
        let datatype_id: HashMap<&str, u64> = datatype_iris.iter().enumerate().map(|(i, d)| (*d, i as u64 + 1)).collect();
        let language_id: HashMap<&str, u64> = languages.iter().enumerate().map(|(i, l)| (*l, i as u64 + 1)).collect();

        let (mut offsets, mut datatypes) = (Vec::with_capacity(n), Vec::with_capacity(n));
        let (mut typed, mut lang_tags, mut lang_dirs) = (Vec::new(), Vec::new(), Vec::new());
        let (mut iri, mut strings) = (FcdWriter::new(), FcdWriter::new());
        let (mut integers, mut longs): (Vec<i64>, Vec<i64>) = (Vec::new(), Vec::new());
        let (mut floats, mut doubles): (Vec<u8>, Vec<u8>) = (Vec::new(), Vec::new());
        let mut triple_terms: Vec<u64> = Vec::new();
        let (mut sequence_starts, mut sequence_elements): (Vec<u64>, Vec<u64>) = (vec![0], Vec::new());
        let (mut sequences, mut slots) = (0u64, 0u64);

        for term in in_order() {
            // Every column has one entry a node; a row that does not use one writes 0 (SPEC §7.2).
            let (mut datatype_ref, mut language_ref, mut direction) = (0u64, 0u64, 0u64);
            let (data_type, offset) = match term {
                Term::Blank(_) => (DataType::Bnode, 0),
                Term::Iri(i) => {
                    let offset = iri.len();
                    iri.push(i);
                    (if has_scheme(i) { DataType::Iri } else { DataType::RelativeIri }, offset)
                }
                Term::Literal(l) => {
                    datatype_ref = datatype_id[l.datatype()];
                    language_ref = l.language().map_or(0, |t| language_id[t]);
                    direction = match l.direction() {
                        None => 0,
                        Some(Direction::Ltr) => 1,
                        Some(Direction::Rtl) => 2,
                    };
                    // The four value-typed routes hold values (SPEC §7.3); ingest has made
                    // their lexical forms canonical, so the value is all there is to keep.
                    let value_typed = l.language().is_none().then(|| l.datatype().strip_prefix(XSD)).flatten();
                    let int = |name| order::number::parse_integer_of(name, l.lexical()).and_then(|v| i64::try_from(v).ok());
                    if let Some(v) = value_typed.filter(|t| *t == "int").and_then(|_| int("int")) {
                        integers.push(v);
                        (DataType::Integer, integers.len() as u64 - 1)
                    } else if let Some(v) = value_typed.filter(|t| *t == "long").and_then(|_| int("long")) {
                        longs.push(v);
                        (DataType::Long, longs.len() as u64 - 1)
                    } else if let Some(v) = value_typed.filter(|t| *t == "float").and_then(|_| order::number::parse_float(l.lexical())) {
                        floats.extend_from_slice(&v.to_bits().to_be_bytes());
                        (DataType::Float, floats.len() as u64 / 4 - 1)
                    } else if let Some(v) = value_typed.filter(|t| *t == "double").and_then(|_| order::number::parse_double(l.lexical())) {
                        doubles.extend_from_slice(&v.to_bits().to_be_bytes());
                        (DataType::Double, doubles.len() as u64 / 8 - 1)
                    } else {
                        let offset = strings.len();
                        strings.push(l.lexical());
                        (DataType::String, offset)
                    }
                }
                Term::Triple(t) => {
                    triple_terms.extend([ids.entity(&t.subject)?, ids.predicate(&t.predicate)?, ids.object(&t.object)?]);
                    (DataType::TripleTerm, triple_terms.len() as u64 / 3 - 1)
                }
                Term::Sequence(elements) => {
                    for e in elements {
                        // 0 is an empty slot: real ids start at 1 (SPEC §7.6b).
                        sequence_elements.push(match e {
                            Some(t) => ids.object(t)?,
                            None => {
                                slots += 1;
                                0
                            }
                        });
                    }
                    sequence_starts.push(sequence_elements.len() as u64);
                    sequences += 1;
                    (DataType::Sequence, sequences - 1)
                }
            };
            datatypes.push(data_type as u64);
            offsets.push(offset);
            typed.push(datatype_ref);
            lang_tags.push(language_ref);
            lang_dirs.push(direction);
        }

        put_packed(w, &format!("{path}/offsets"), &offsets, 1 + min_bits(n as u64))?;
        put_packed(w, &format!("{path}/datatypes"), &datatypes, 1 + min_bits(DataType::COUNT))?;
        put_fcd(w, &format!("{path}/iri"), iri)?;
        if !literal_section {
            return Ok(());
        }
        put_packed(w, &format!("{path}/typedLiterals"), &typed, 1 + min_bits(datatype_iris.len() as u64))?;
        if !languages.is_empty() {
            put_packed(w, &format!("{path}/langTags"), &lang_tags, 1 + min_bits(languages.len() as u64))?;
        }
        if any_direction {
            put_packed(w, &format!("{path}/langDirs"), &lang_dirs, 1 + min_bits(2))?;
        }
        let small = |entries: &[&str]| {
            let mut f = FcdWriter::new();
            entries.iter().for_each(|e| f.push(e));
            f
        };
        put_fcd(w, &format!("{path}/typedLiteralsDictionary"), small(&datatype_iris))?;
        put_fcd(w, &format!("{path}/langs"), small(&languages))?;
        put_fcd(w, &format!("{path}/strings"), strings)?;
        if !integers.is_empty() {
            // 32 bits, two's complement, when any value is negative; else as wide as the greatest needs.
            let negative = integers.iter().any(|&v| v < 0);
            let width = if negative { 32 } else { 1 + min_bits(*integers.iter().max().expect("not empty") as u64) };
            let packed: Vec<u64> = integers.iter().map(|&v| v as i32 as u32 as u64).collect();
            put_packed(w, &format!("{path}/integers"), &packed, width)?;
        }
        if !longs.is_empty() {
            let negative = longs.iter().any(|&v| v < 0);
            let width = if negative { 64 } else { column_width(*longs.iter().max().expect("not empty") as u64) };
            let packed: Vec<u64> = longs.iter().map(|&v| v as u64).collect();
            put_packed(w, &format!("{path}/longs"), &packed, width)?;
        }
        for (name, bytes, size) in [("floats", &floats, 4), ("doubles", &doubles, 8)] {
            if !bytes.is_empty() {
                let dataset = format!("{path}/{name}");
                w.array(&dataset, bytes)?;
                w.attr(&dataset, "numEntries", (bytes.len() / size) as i64)?;
            }
        }
        if !triple_terms.is_empty() {
            put_packed(w, &format!("{path}/tripleTerms"), &triple_terms, column_width(ids.num_entities + n as u64))?;
        }
        if sequences > 0 {
            put_blocked(w, &format!("{path}/sequenceStarts"), &sequence_starts)?;
            if put_blocked(w, &format!("{path}/sequenceElements"), &sequence_elements)? {
                w.attr(&format!("{path}/sequenceElements"), "numSlots", slots as i64)?;
                if self.sequence_index {
                    let [elements, starts, ordinals] = sequence_index(&sequence_starts, &sequence_elements);
                    put_blocked(w, &format!("{path}/sequenceIndexElements"), &elements)?;
                    put_blocked(w, &format!("{path}/sequenceIndexStarts"), &starts)?;
                    put_blocked(w, &format!("{path}/sequenceIndexSequences"), &ordinals)?;
                }
            }
        }
        Ok(())
    }
}

/// The element index (SPEC §7.6d, the reference's `SequenceIndex.build`):
/// the transpose of `sequenceStarts` and `sequenceElements`. The distinct
/// element ids ascending (0, a slot, first); for each, where its sequences
/// start; and the sequences' ordinals, ascending within an element and each
/// once however often the sequence holds it. A function of the sequences
/// alone, so every writer writes the same bytes.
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
        merge_sort(&mut items, &beats);
        let mut seen = items.clone();
        seen.sort_unstable();
        assert_eq!(seen, (0..1000).collect::<Vec<_>>(), "a permutation of its input");
        // And a real order is sorted.
        let mut items: Vec<u32> = (0..1000).map(|i| (i * 7919) % 1000).collect();
        merge_sort(&mut items, &|a: u32, b: u32| a.cmp(&b));
        assert_eq!(items, (0..1000).collect::<Vec<_>>());
    }
}
