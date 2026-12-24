//! The datasets of a store, as every engine writes them: from columns of
//! numbers and streams of terms in id order, kept in memory or in the
//! workspace (`spill`). The in-memory engine and the one that sorts on disk
//! share these encoders, and so write the same bytes.

use std::collections::{HashMap, HashSet};
use std::io::Write;
use std::sync::Arc;

use super::spill::{ByteSink, Column, Encoded, Workspace};
use super::{Out, sequence_index};
use crate::Result;
use crate::bits::bitmap::{BLOCK_BITS, SUPERBLOCK_BITS};
use crate::bits::fcd::{BLOCK_SIZE, COMPRESSION_THRESHOLD};
use crate::bits::{BitPackedWriter, BlockedEncoder, FcdJoin, FcdWriter, byte_rounded, column_width, min_bits};
use crate::dict::DataType;
use crate::order;
use crate::par::{self, FastBuild};
use crate::term::{Direction, Term, TripleTerm, XSD, has_scheme};

/// Bytes a bit-packed encoder holds before it writes them out.
const FLUSH_BYTES: usize = 1 << 16;

/// Packs `col` at `width` bits into a new array: in memory or in the workspace.
fn pack(ws: Option<&Workspace>, col: &mut Column, width: u32, what: &str, map: impl Fn(u64) -> u64) -> Result<Encoded> {
    let mut out = ByteSink::new(ws, what)?;
    let mut w = BitPackedWriter::with_capacity(width, col.len().min(1 << 20));
    col.for_each(|v| {
        w.push(map(v));
        if w.pending_bytes() >= FLUSH_BYTES {
            out.write_all(&w.take_bytes())?;
        }
        Ok(())
    })?;
    out.write_all(&w.finish())?;
    out.finish()
}

/// A bit-packed dataset with its two attributes; nothing for an empty column (SPEC §5.1).
pub(crate) fn put_packed(w: &mut impl Out, ws: Option<&Workspace>, path: &str, col: &mut Column, width: u32) -> Result<()> {
    put_packed_mapped(w, ws, path, col, width, |v| v)
}

fn put_packed_mapped(
    w: &mut impl Out,
    ws: Option<&Workspace>,
    path: &str,
    col: &mut Column,
    width: u32,
    map: impl Fn(u64) -> u64,
) -> Result<()> {
    if col.is_empty() {
        return Ok(());
    }
    let bytes = pack(ws, col, width, "packed", map)?;
    w.encoded(path, bytes)?;
    w.attr(path, "width", (width as i32).into())?;
    w.attr(path, "numEntries", (col.len() as i64).into())
}

/// A block-structured dataset and its directory (SPEC §5.1a); whether there was anything to write.
pub(crate) fn put_blocked(w: &mut impl Out, ws: Option<&Workspace>, path: &str, col: &mut Column) -> Result<bool> {
    if col.is_empty() {
        return Ok(false);
    }
    let mut e = BlockedEncoder::new(col.len(), ByteSink::new(ws, "blocked")?);
    col.for_each(|v| Ok(e.push(v)?))?;
    let (data, done) = e.finish()?;
    w.encoded(path, data.finish()?)?;
    w.attr(path, "numEntries", (done.num_entries as i64).into())?;
    w.attr(path, "blockEntries", (done.block_entries as i32).into())?;
    w.attr(path, "width", (done.width as i32).into())?;
    w.encoded(&format!("{path}_blocks"), Encoded::Memory(done.directory))?;
    Ok(true)
}

/// Strings a front-coded group holds before it encodes them, on every thread.
const FCD_BATCH: usize = 1 << 16;

/// A front-coded dictionary group (SPEC §5.5) built from strings in their
/// order, encoded a batch at a time, the batches' blocks on every thread.
pub(crate) struct FcdStream {
    join: FcdJoin<ByteSink, ByteSink>,
    buffer: ByteSink,
    pending: Vec<String>,
    threads: usize,
    /// The zstd level of the compressed fragments.
    level: i32,
}

impl FcdStream {
    pub(crate) fn new(ws: Option<&Workspace>, threads: usize, level: i32) -> Result<Self> {
        crate::bits::zstd::check_level(level)?;
        Ok(FcdStream {
            join: FcdJoin::new(ByteSink::new(ws, "fcd-offsets")?, ByteSink::new(ws, "fcd-flags")?),
            buffer: ByteSink::new(ws, "fcd-strings")?,
            pending: Vec::new(),
            threads,
            level,
        })
    }

    /// Strings pushed so far: the index the next one gets.
    pub(crate) fn len(&self) -> u64 {
        self.join.len() + self.pending.len() as u64
    }

    pub(crate) fn push(&mut self, s: &str) -> Result<()> {
        // A quad that came by no `Normalizer`.
        crate::ingest::fits(s)?;
        self.pending.push(s.to_owned());
        if self.pending.len() >= FCD_BATCH {
            // Whole blocks only: what is left starts the next batch.
            let whole = self.pending.len() / BLOCK_SIZE as usize * BLOCK_SIZE as usize;
            self.encode(whole)?;
        }
        Ok(())
    }

    /// Encodes the first `count` pending strings, a whole number of blocks or all.
    fn encode(&mut self, count: usize) -> Result<()> {
        let block = BLOCK_SIZE as usize;
        let per = (count.div_ceil(self.threads.max(1) * 4)).div_ceil(block).max(64) * block;
        let batch: Vec<&str> = self.pending[..count].iter().map(String::as_str).collect();
        let level = self.level;
        type Job<'j> = Box<dyn FnOnce() -> FcdWriter + Send + 'j>;
        let jobs: Vec<Job<'_>> = batch
            .chunks(per)
            .map(|chunk| {
                Box::new(move || {
                    let mut w = FcdWriter::with_level(level).expect("a level checked when the stream was made");
                    chunk.iter().for_each(|s| w.push(s));
                    w
                }) as Job<'_>
            })
            .collect();
        for part in par::run_all(self.threads, jobs) {
            self.join.append(part, &mut self.buffer)?;
        }
        self.pending.drain(..count);
        Ok(())
    }

    /// The group at `path`; nothing when no string was pushed.
    pub(crate) fn finish(mut self, w: &mut impl Out, path: &str) -> Result<()> {
        if self.len() == 0 {
            return Ok(());
        }
        self.encode(self.pending.len())?;
        let (offsets, flags, num_entries) = self.join.finish()?;
        let num_blocks = num_entries.div_ceil(BLOCK_SIZE as u64);
        w.group(path)?;
        w.attr(path, "blockSize", (BLOCK_SIZE as i32).into())?;
        w.attr(path, "numBlocks", (num_blocks as i64).into())?;
        w.attr(path, "numEntries", (num_entries as i64).into())?;
        w.attr(path, "compression_threshold", (COMPRESSION_THRESHOLD as i32).into())?;
        w.encoded(&format!("{path}/stringbuffer"), self.buffer.finish()?)?;
        w.encoded(&format!("{path}/offsets"), offsets.finish()?)?;
        w.attr(&format!("{path}/offsets"), "numEntries", (num_blocks as i64).into())?;
        w.encoded(&format!("{path}/compressed"), flags.finish()?)?;
        w.attr(&format!("{path}/compressed"), "width", 1i32.into())?;
        w.attr(&format!("{path}/compressed"), "numEntries", (num_entries as i64).into())
    }
}

/// A section's small dictionaries: every literal's datatype, every language
/// tag, sorted as strings, and whether any literal has a base direction.
#[derive(Default)]
pub(crate) struct Smalls {
    datatypes: HashSet<String, FastBuild>,
    languages: HashSet<String, FastBuild>,
    any_direction: bool,
}

impl Smalls {
    /// Notes a term of the section.
    pub(crate) fn note(&mut self, term: &Term) {
        if let Term::Literal(l) = term {
            if !self.datatypes.contains(l.datatype()) {
                self.datatypes.insert(l.datatype().to_owned());
            }
            if let Some(tag) = l.language().filter(|t| !self.languages.contains(*t)) {
                self.languages.insert(tag.to_owned());
            }
            self.any_direction |= l.direction().is_some();
        }
    }

    fn sorted(set: HashSet<String, FastBuild>) -> Vec<String> {
        let mut v: Vec<String> = set.into_iter().collect();
        v.sort_unstable_by(|a, b| order::utf16::cmp(a, b));
        v
    }
}

/// Where the ids of the terms inside a triple term or a sequence come from:
/// at once, or after the section (`None`), handed to [`SectionBuilder::finish`].
pub(crate) trait Resolve: Sync {
    fn triple(&self, t: &TripleTerm) -> Result<Option<[u64; 3]>>;
    fn element(&self, t: &Term) -> Result<Option<u64>>;
    /// Whether the sequence `t` is held only in `/.BG/arrays` (`-arrays-only`,
    /// SPEC §7.6e): its row stays, its elements are not stored.
    fn held_only(&self, _t: &Term) -> bool {
        false
    }
}

/// The ids of composite terms' parts, worked out after a section was built:
/// the triple terms' three ids each, the sequences' elements, and, with
/// `-seqindex`, the element index.
pub(crate) struct Composites {
    pub triple_terms: Column,
    pub elements: Column,
    pub index: Option<[Column; 3]>,
}

/// What a node of a section holds: the entry of its value store.
enum Held<'a> {
    Blank,
    Iri(&'a str),
    Integer(i64),
    Long(i64),
    Float(f32),
    Double(f64),
    String(&'a str),
    Triple(Option<[u64; 3]>),
    /// The elements' ids (when known), their number, and how many are empty slots.
    Sequence(Option<Vec<u64>>, u64, u64),
}

/// A node's entries in a section's columns.
struct Classified<'a> {
    held: Held<'a>,
    datatype_ref: u64,
    language_ref: u64,
    direction: u64,
}

/// One section of the dictionary (SPEC §7.2, §7.3), built from its terms in
/// id order, a batch at a time.
pub(crate) struct SectionBuilder {
    ws: Option<Arc<Workspace>>,
    literal_section: bool,
    sequence_index: bool,
    threads: usize,
    datatype_iris: Vec<String>,
    languages: Vec<String>,
    any_direction: bool,
    datatype_id: HashMap<String, u64, FastBuild>,
    language_id: HashMap<String, u64, FastBuild>,
    n: u64,
    offsets: Column,
    datatypes: Column,
    typed: Column,
    lang_tags: Column,
    lang_dirs: Column,
    iri: FcdStream,
    strings: FcdStream,
    integers: Column,
    longs: Column,
    floats: ByteSink,
    doubles: ByteSink,
    triple_count: u64,
    triple_terms: Column,
    sequences: u64,
    slots: u64,
    last_start: u64,
    sequence_starts: Column,
    sequence_elements: Column,
    /// `sequenceArrays` (`-arrays`), and whether it says `arraysOnly` (format v8).
    sequence_arrays: Option<(Vec<u64>, bool)>,
}

impl SectionBuilder {
    pub(crate) fn new(
        ws: Option<Arc<Workspace>>,
        literal_section: bool,
        smalls: Smalls,
        sequence_index: bool,
        threads: usize,
        level: i32,
    ) -> Result<Self> {
        let w = ws.as_deref();
        let datatype_iris = Smalls::sorted(smalls.datatypes);
        let languages = Smalls::sorted(smalls.languages);
        let datatype_id = datatype_iris.iter().enumerate().map(|(i, d)| (d.clone(), i as u64 + 1)).collect();
        let language_id = languages.iter().enumerate().map(|(i, l)| (l.clone(), i as u64 + 1)).collect();
        let mut sequence_starts = Column::new(w, "sequence-starts")?;
        sequence_starts.push(0)?;
        Ok(SectionBuilder {
            literal_section,
            sequence_index,
            threads,
            datatype_iris,
            languages,
            any_direction: smalls.any_direction,
            datatype_id,
            language_id,
            n: 0,
            offsets: Column::new(w, "offsets")?,
            datatypes: Column::new(w, "datatypes")?,
            typed: Column::new(w, "typed")?,
            lang_tags: Column::new(w, "lang-tags")?,
            lang_dirs: Column::new(w, "lang-dirs")?,
            iri: FcdStream::new(w, threads, level)?,
            strings: FcdStream::new(w, threads, level)?,
            integers: Column::new(w, "integers")?,
            longs: Column::new(w, "longs")?,
            floats: ByteSink::new(w, "floats")?,
            doubles: ByteSink::new(w, "doubles")?,
            triple_count: 0,
            triple_terms: Column::new(w, "triple-terms")?,
            sequences: 0,
            slots: 0,
            last_start: 0,
            sequence_starts,
            sequence_elements: Column::new(w, "sequence-elements")?,
            sequence_arrays: None,
            ws,
        })
    }

    /// Each sequence row's array class (`sequenceArrays`, SPEC §7.6c), and
    /// whether some sequences are held only in the arrays (`arraysOnly`, §7.6e).
    pub(crate) fn sequence_arrays(&mut self, classes: Vec<u64>, arrays_only: bool) {
        self.sequence_arrays = Some((classes, arrays_only));
    }

    /// Appends the next nodes, in id order: each one's entries worked out on
    /// every thread (a number's value is parsed), then put in their columns in order.
    pub(crate) fn push_batch(&mut self, nodes: &[&Term], resolve: &dyn Resolve) -> Result<()> {
        let (datatype_id, language_id) = (&self.datatype_id, &self.language_id);
        fn same<'a, F: Fn(&'a Term) -> Result<Classified<'a>>>(f: F) -> F {
            f
        }
        let classify = same(|term: &Term| {
            // Every column has one entry a node; a row that does not use one writes 0 (SPEC §7.2).
            let (mut datatype_ref, mut language_ref, mut direction) = (0u64, 0u64, 0u64);
            let held = match term {
                Term::Blank(_) => Held::Blank,
                Term::Iri(i) => Held::Iri(i),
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
                        Held::Integer(v)
                    } else if let Some(v) = value_typed.filter(|t| *t == "long").and_then(|_| int("long")) {
                        Held::Long(v)
                    } else if let Some(v) = value_typed.filter(|t| *t == "float").and_then(|_| order::number::parse_float(l.lexical())) {
                        Held::Float(v)
                    } else if let Some(v) = value_typed.filter(|t| *t == "double").and_then(|_| order::number::parse_double(l.lexical())) {
                        Held::Double(v)
                    } else {
                        Held::String(l.lexical())
                    }
                }
                Term::Triple(t) => Held::Triple(resolve.triple(t)?),
                Term::Sequence(_) if resolve.held_only(term) => Held::Sequence(Some(Vec::new()), 0, 0),
                Term::Sequence(elements) => {
                    // 0 is an empty slot: real ids start at 1 (SPEC §7.6b).
                    let mut ids = Some(Vec::with_capacity(elements.len()));
                    for e in elements {
                        let id = match e {
                            None => Some(0),
                            Some(t) => resolve.element(t)?,
                        };
                        match (id, &mut ids) {
                            (Some(id), Some(v)) => v.push(id),
                            _ => ids = None,
                        }
                    }
                    Held::Sequence(ids, elements.len() as u64, elements.iter().filter(|e| e.is_none()).count() as u64)
                }
            };
            Ok(Classified { held, datatype_ref, language_ref, direction })
        });
        for node in par::map(self.threads, nodes, |t| classify(t)) {
            let Classified { held, datatype_ref, language_ref, direction } = node?;
            let (data_type, offset) = match held {
                Held::Blank => (DataType::Bnode, 0),
                Held::Iri(i) => {
                    self.iri.push(i)?;
                    (if has_scheme(i) { DataType::Iri } else { DataType::RelativeIri }, self.iri.len() - 1)
                }
                Held::Integer(v) => {
                    self.integers.push(v as u64)?;
                    (DataType::Integer, self.integers.len() - 1)
                }
                Held::Long(v) => {
                    self.longs.push(v as u64)?;
                    (DataType::Long, self.longs.len() - 1)
                }
                Held::Float(v) => {
                    self.floats.write_all(&v.to_bits().to_be_bytes())?;
                    (DataType::Float, self.floats.len() / 4 - 1)
                }
                Held::Double(v) => {
                    self.doubles.write_all(&v.to_bits().to_be_bytes())?;
                    (DataType::Double, self.doubles.len() / 8 - 1)
                }
                Held::String(text) => {
                    self.strings.push(text)?;
                    (DataType::String, self.strings.len() - 1)
                }
                Held::Triple(ids) => {
                    if let Some(ids) = ids {
                        for id in ids {
                            self.triple_terms.push(id)?;
                        }
                    }
                    self.triple_count += 1;
                    (DataType::TripleTerm, self.triple_count - 1)
                }
                Held::Sequence(ids, len, empty) => {
                    if let Some(ids) = ids {
                        for id in ids {
                            self.sequence_elements.push(id)?;
                        }
                    }
                    self.slots += empty;
                    let start = self.last_start + len;
                    self.sequence_starts.push(start)?;
                    self.last_start = start;
                    self.sequences += 1;
                    (DataType::Sequence, self.sequences - 1)
                }
            };
            self.datatypes.push(data_type as u64)?;
            self.offsets.push(offset)?;
            self.typed.push(datatype_ref)?;
            self.lang_tags.push(language_ref)?;
            self.lang_dirs.push(direction)?;
            self.n += 1;
        }
        Ok(())
    }

    /// The section at `path`, its composites' parts from `composites` when
    /// they came later; nothing for a section with no node (SPEC §7.9).
    pub(crate) fn finish(mut self, w: &mut impl Out, path: &str, num_entities: u64, composites: Option<Composites>) -> Result<()> {
        if self.n == 0 {
            return Ok(());
        }
        let ws = self.ws.clone();
        let ws = ws.as_deref();
        let n = self.n;
        w.group(path)?;
        put_packed(w, ws, &format!("{path}/offsets"), &mut self.offsets, 1 + min_bits(n))?;
        put_packed(w, ws, &format!("{path}/datatypes"), &mut self.datatypes, 1 + min_bits(DataType::COUNT))?;
        self.iri.finish(w, &format!("{path}/iri"))?;
        if !self.literal_section {
            return Ok(());
        }
        put_packed(w, ws, &format!("{path}/typedLiterals"), &mut self.typed, 1 + min_bits(self.datatype_iris.len() as u64))?;
        if !self.languages.is_empty() {
            put_packed(w, ws, &format!("{path}/langTags"), &mut self.lang_tags, 1 + min_bits(self.languages.len() as u64))?;
        }
        if self.any_direction {
            put_packed(w, ws, &format!("{path}/langDirs"), &mut self.lang_dirs, 1 + min_bits(2))?;
        }
        let level = self.strings.level;
        let small = |strings: &[String]| -> Result<FcdStream> {
            let mut f = FcdStream::new(None, 1, level)?;
            strings.iter().try_for_each(|s| f.push(s))?;
            Ok(f)
        };
        small(&self.datatype_iris)?.finish(w, &format!("{path}/typedLiteralsDictionary"))?;
        small(&self.languages)?.finish(w, &format!("{path}/langs"))?;
        self.strings.finish(w, &format!("{path}/strings"))?;
        if !self.integers.is_empty() {
            // 32 bits, two's complement, when any value is negative; else as wide as the greatest needs.
            let width = if self.integers.any_negative() { 32 } else { 1 + min_bits(self.integers.max()) };
            put_packed_mapped(w, ws, &format!("{path}/integers"), &mut self.integers, width, |v| v as i64 as i32 as u32 as u64)?;
        }
        if !self.longs.is_empty() {
            let width = if self.longs.any_negative() { 64 } else { column_width(self.longs.max()) };
            put_packed(w, ws, &format!("{path}/longs"), &mut self.longs, width)?;
        }
        for (name, bytes, size) in [("floats", self.floats, 4), ("doubles", self.doubles, 8)] {
            if bytes.len() > 0 {
                let dataset = format!("{path}/{name}");
                let entries = bytes.len() / size;
                w.encoded(&dataset, bytes.finish()?)?;
                w.attr(&dataset, "numEntries", (entries as i64).into())?;
            }
        }
        let (mut triple_terms, mut elements, index) = match composites {
            Some(c) => (c.triple_terms, c.elements, c.index),
            None => (self.triple_terms, self.sequence_elements, None),
        };
        if !triple_terms.is_empty() {
            put_packed(w, ws, &format!("{path}/tripleTerms"), &mut triple_terms, column_width(num_entities + n))?;
        }
        if self.sequences > 0 {
            put_blocked(w, ws, &format!("{path}/sequenceStarts"), &mut self.sequence_starts)?;
            let has_elements = put_blocked(w, ws, &format!("{path}/sequenceElements"), &mut elements)?;
            if has_elements {
                w.attr(&format!("{path}/sequenceElements"), "numSlots", (self.slots as i64).into())?;
            }
            if let Some((classes, arrays_only)) = self.sequence_arrays.take() {
                let mut col = Column::memory();
                classes.into_iter().try_for_each(|c| col.push(c))?;
                let dataset = format!("{path}/sequenceArrays");
                put_blocked(w, ws, &dataset, &mut col)?;
                if arrays_only {
                    w.attr(&dataset, "arraysOnly", 1i64.into())?;
                }
            }
            if has_elements && self.sequence_index {
                let [mut ids, mut first, mut ordinals] = match index {
                    Some(index) => index,
                    None => {
                        let starts = self.sequence_starts.as_slice().expect("in memory when the index is not given");
                        let values = elements.as_slice().expect("in memory when the index is not given");
                        sequence_index(starts, values).map(|v| {
                            let mut c = Column::memory();
                            v.into_iter().for_each(|x| c.push(x).expect("memory"));
                            c
                        })
                    }
                };
                put_blocked(w, ws, &format!("{path}/sequenceIndexElements"), &mut ids)?;
                put_blocked(w, ws, &format!("{path}/sequenceIndexStarts"), &mut first)?;
                put_blocked(w, ws, &format!("{path}/sequenceIndexSequences"), &mut ordinals)?;
            }
        }
        Ok(())
    }
}

/// One level of an index while it is built: ids, run starts, and the
/// rank directory over them, the last streamed as it grows.
struct Level {
    ids: Column,
    bits: BitStream,
    sb: BitStream,
    bb: BitStream,
    count: u64,
    ones: u64,
    within: u64,
}

/// A bit-packed sequence of a width known beforehand, written out as it grows.
struct BitStream {
    w: BitPackedWriter,
    out: ByteSink,
}

impl BitStream {
    fn new(ws: Option<&Workspace>, width: u32, what: &str) -> Result<Self> {
        Ok(BitStream { w: BitPackedWriter::new(width), out: ByteSink::new(ws, what)? })
    }

    #[inline]
    fn push(&mut self, v: u64) -> Result<()> {
        self.w.push(v);
        if self.w.pending_bytes() >= FLUSH_BYTES {
            self.out.write_all(&self.w.take_bytes())?;
        }
        Ok(())
    }

    fn len(&self) -> u64 {
        self.w.len()
    }

    fn finish(mut self) -> Result<Encoded> {
        self.out.write_all(&self.w.finish())?;
        self.out.finish()
    }
}

impl Level {
    fn new(ws: Option<&Workspace>, sb_width: u32, bb_width: u32) -> Result<Self> {
        let mut level = Level {
            ids: Column::new(ws, "level-ids")?,
            bits: BitStream::new(ws, 1, "level-bits")?,
            sb: BitStream::new(ws, sb_width, "level-sb")?,
            bb: BitStream::new(ws, bb_width, "level-bb")?,
            count: 0,
            ones: 0,
            within: 0,
        };
        // The directory's two zero entries (SPEC §8.4).
        level.sb.push(0)?;
        level.bb.push(0)?;
        Ok(level)
    }

    #[inline]
    fn push(&mut self, id: u64, starts_run: bool) -> Result<()> {
        self.ids.push(id)?;
        self.bits.push(starts_run as u64)?;
        // The rank directory, as `RankDirectoryWriter` builds it.
        self.ones += starts_run as u64;
        self.within += starts_run as u64;
        self.count += 1;
        if self.count.is_multiple_of(BLOCK_BITS) {
            if self.count.is_multiple_of(SUPERBLOCK_BITS) {
                self.sb.push(self.ones)?;
                self.within = 0;
            }
            self.bb.push(self.within)?;
        }
        Ok(())
    }
}

/// One index (SPEC §8), built from its rows in order - each the ids in the
/// index's order, sorted, duplicates kept - and written at `group`.
pub(crate) struct IndexBuilder {
    ws: Option<Arc<Workspace>>,
    levels: [Level; 3],
    letters: [char; 3],
    num_entities: u64,
    max_ones: u64,
    last: Option<[u64; 4]>,
}

impl IndexBuilder {
    /// The directory's superblock entries are sized as the reference sizes
    /// them, by `max_ones`: the rows before deduplication and the entities.
    pub(crate) fn new(ws: Option<Arc<Workspace>>, letters: [char; 3], num_entities: u64, max_ones: u64) -> Result<Self> {
        let w = ws.as_deref();
        let (sb_width, bb_width) = (byte_rounded(min_bits(max_ones)), byte_rounded(min_bits(SUPERBLOCK_BITS)));
        let levels = [Level::new(w, sb_width, bb_width)?, Level::new(w, sb_width, bb_width)?, Level::new(w, sb_width, bb_width)?];
        Ok(IndexBuilder { ws, levels, letters, num_entities, max_ones, last: None })
    }

    /// An entity that names no graph owns one dummy row a level (SPEC §8.2).
    fn pad(&mut self, count: u64) -> Result<()> {
        for _ in 0..count {
            for level in self.levels.iter_mut() {
                level.push(0, true)?;
            }
        }
        Ok(())
    }

    /// The next row, in the index's order.
    #[inline]
    pub(crate) fn push(&mut self, k: [u64; 4]) -> Result<()> {
        let last = self.last;
        if last == Some(k) {
            return Ok(()); // a duplicate quad (SPEC §9.7)
        }
        let change0 = last.is_none_or(|l| l[0] != k[0]);
        let change1 = change0 || last.is_none_or(|l| l[1] != k[1]);
        let change2 = change1 || last.is_none_or(|l| l[2] != k[2]);
        if change0 {
            self.pad(k[0] - last.map_or(0, |l| l[0]) - 1)?;
        }
        self.levels[2].push(k[3], change2)?;
        if change2 {
            self.levels[1].push(k[2], change1)?;
        }
        if change1 {
            self.levels[0].push(k[1], change0)?;
        }
        self.last = Some(k);
        Ok(())
    }

    pub(crate) fn finish(mut self, w: &mut impl Out, group: &str) -> Result<()> {
        self.pad(self.num_entities - self.last.map_or(0, |l| l[0]))?;
        debug_assert!(self.levels.iter().all(|l| l.ones <= self.max_ones));
        let ws = self.ws.clone();
        w.group(group)?;
        for (mut level, c) in self.levels.into_iter().zip(self.letters) {
            let path = format!("{group}/B{c}");
            if level.bits.len() > 0 {
                let entries = level.bits.len();
                w.encoded(&path, level.bits.finish()?)?;
                w.attr(&path, "width", 1i32.into())?;
                w.attr(&path, "numEntries", (entries as i64).into())?;
            }
            put_blocked(w, ws.as_deref(), &format!("{group}/S{c}"), &mut level.ids)?;
            for (prefix, bits) in [("SB", level.sb), ("BB", level.bb)] {
                let path = format!("{group}/{prefix}{c}");
                let (width, entries) = (bits.w.width(), bits.len());
                w.encoded(&path, bits.finish()?)?;
                w.attr(&path, "width", (width as i32).into())?;
                w.attr(&path, "numEntries", (entries as i64).into())?;
            }
        }
        Ok(())
    }
}
