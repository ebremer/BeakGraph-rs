//! Reading the dictionary (SPEC §7): three sorted sections of terms, each a
//! set of parallel per-node columns and type-specific value stores, and the
//! ids that are ranks in them.

use std::cmp::Ordering;
use std::ops::Range;

use crate::bits::{BitPacked, Blocked, Fcd, IdSeq};
use crate::cache::Cache;
use crate::container::{Array, Group};
use crate::io::Data;
use crate::javafmt;
use crate::order::TermOrder;
use crate::order::number::Number;
use crate::term::{Direction, Literal, Term, XSD};
use crate::{Error, Result};

/// How deep triple terms and sequences may nest (SPEC §9.5).
#[doc(hidden)]
pub const MAX_NESTING: usize = 1000;

/// The elements a term may have more than its store: of sequences it holds more
/// than once. Forty, each the one before twice, would have 2^40.
const REPEATED: u64 = 1 << 22;

/// The `datatypes` column's values (SPEC §7.4). The ordinals are on-disk
/// values: appended to, never reordered.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
#[non_exhaustive]
pub enum DataType {
    /// A blank node: no payload, its label regenerated from its id.
    Bnode = 0,
    /// An IRI with a scheme, in the `iri` store.
    Iri = 1,
    /// A literal kept by lexical form, in the `strings` store.
    String = 2,
    /// An `xsd:int` kept by value.
    Integer = 6,
    /// An `xsd:long` kept by value.
    Long = 7,
    /// An `xsd:float` kept by value.
    Float = 8,
    /// An `xsd:double` kept by value.
    Double = 9,
    /// An IRI without a scheme: a relative reference, in the `iri` store.
    RelativeIri = 12,
    /// An RDF 1.2 triple term (format v5).
    TripleTerm = 13,
    /// An RDF-array sequence (format v7).
    Sequence = 14,
}

impl DataType {
    /// How many ordinals the enumeration has, the dead ones included: the
    /// `datatypes` column is `1 + MinBits(COUNT - 1)` bits wide.
    pub const COUNT: u64 = 15;

    /// The data type of an ordinal; `None` for the reserved ones and for any unknown.
    pub fn from_ordinal(ordinal: u64) -> Option<Self> {
        Some(match ordinal {
            0 => DataType::Bnode,
            1 => DataType::Iri,
            2 => DataType::String,
            6 => DataType::Integer,
            7 => DataType::Long,
            8 => DataType::Float,
            9 => DataType::Double,
            12 => DataType::RelativeIri,
            13 => DataType::TripleTerm,
            14 => DataType::Sequence,
            _ => return None,
        })
    }
}

/// The blank node label a reader gives an id: `b` and the id in 20 digits (SPEC §7.6).
#[doc(hidden)]
pub fn blank_node_label(id: u64) -> String {
    format!("b{id:020}")
}

/// The bit-packed dataset `name` of `group`, absent when the store has none.
pub(crate) fn bit_packed(group: &Group, name: &str) -> Result<Option<BitPacked>> {
    let Some(array) = group.array(name) else {
        return Ok(None);
    };
    Ok(Some(bit_packed_array(array)?))
}

fn count(array: &Array, name: &str) -> Result<u64> {
    let v = array.int_attr(name)?;
    u64::try_from(v).map_err(|_| Error::format(format!("Attribute '{name}' on '{}' is negative: {v}", array.path())))
}

pub(crate) fn bit_packed_array(array: &Array) -> Result<BitPacked> {
    BitPacked::new(array.data()?, count(array, "width")?, count(array, "numEntries")?, array.path())
}

/// The id sequence `name` of `group` in whichever form it is stored: with a
/// `blockEntries` attribute, block-structured beside its `<name>_blocks`
/// directory (format v6); without, one width for all (SPEC §5.1a).
pub(crate) fn id_seq(group: &Group, name: &str) -> Result<Option<IdSeq>> {
    let Some(array) = group.array(name) else {
        return Ok(None);
    };
    if !array.has_attr("blockEntries") {
        return Ok(Some(IdSeq::Packed(bit_packed_array(array)?)));
    }
    let directory = group.array(&format!("{name}_blocks")).ok_or_else(|| {
        Error::format(format!(
            "'{}' is block-structured but has no '{name}_blocks' directory beside it (SPECIFICATIONS.md §5.1a)",
            array.path()
        ))
    })?;
    let width = if array.has_attr("width") { Some(count(array, "width")?) } else { None };
    Ok(Some(IdSeq::Blocked(Blocked::new(
        array.data()?,
        &directory.data()?,
        count(array, "numEntries")?,
        count(array, "blockEntries")?,
        width,
        array.path(),
    )?)))
}

/// The front-coded dictionary in the child group `name` of `group`.
pub(crate) fn fcd(group: &Group, name: &str) -> Result<Option<Fcd>> {
    let Some(g) = group.group(name) else {
        return Ok(None);
    };
    let non_negative = |attr: &str| -> Result<u64> {
        let v = g.int_attr(attr)?;
        u64::try_from(v).map_err(|_| Error::format(format!("Attribute '{attr}' on '{}' is negative: {v}", g.path())))
    };
    let len = non_negative("numEntries")?;
    let block_size = non_negative("blockSize")?;
    let empty = || Data::empty();
    let buffer = g.array("stringbuffer").map(Array::data).transpose()?.unwrap_or_else(empty);
    let offsets = g.array("offsets").map(Array::data).transpose()?.unwrap_or_else(empty);
    let compressed = bit_packed(g, "compressed")?;
    if len > 0 && g.array("stringbuffer").is_none() {
        return Err(Error::format(format!("'{}' declares {len} strings and has no 'stringbuffer'", g.path())));
    }
    Ok(Some(Fcd::new(g.path(), buffer, offsets, compressed, block_size, len)?))
}

/// A raw big-endian value sequence (SPEC §5.3): its bytes, checked against `numEntries`.
fn raw_values(group: &Group, name: &str, element: u64) -> Result<Option<Data>> {
    let Some(array) = group.array(name) else {
        return Ok(None);
    };
    let data = array.data()?;
    let entries = count(array, "numEntries")?;
    if data.len() / element < entries {
        return Err(Error::format(format!(
            "'{}' declares {entries} entries of {element} bytes but holds {} bytes (truncated?)",
            array.path(),
            data.len()
        )));
    }
    Ok(Some(data))
}

/// One sorted section of the dictionary (SPEC §7.2).
#[derive(Debug)]
#[doc(hidden)]
pub struct Section {
    path: String,
    len: u64,
    datatypes: BitPacked,
    offsets: BitPacked,
    typed_literals: Option<BitPacked>,
    lang_tags: Option<BitPacked>,
    lang_dirs: Option<BitPacked>,
    iri: Option<Fcd>,
    strings: Option<Fcd>,
    integers: Option<BitPacked>,
    longs: Option<BitPacked>,
    floats: Option<Data>,
    doubles: Option<Data>,
    /// `typedLiteralsDictionary`, decoded once: the distinct datatype IRIs, sorted.
    datatype_iris: Vec<std::sync::Arc<str>>,
    /// `langs`, decoded once: the distinct language tags, sorted.
    langs: Vec<std::sync::Arc<str>>,
    triple_terms: Option<BitPacked>,
    sequence_starts: Option<IdSeq>,
    sequence_elements: Option<IdSeq>,
    /// `numSlots` of `sequenceElements`: the empty slots the sequences hold, as recorded.
    num_slots: Option<i64>,
    /// The element index (`-seqindex`, SPEC §7.6d): the distinct element ids,
    /// where each one's sequences start, and the sequences' ordinals.
    sequence_index: Option<[IdSeq; 3]>,
    /// `sequenceArrays` (`-arrays`, SPEC §7.6c): each sequence's class in `/.BG/arrays`, 0 for none.
    sequence_arrays: Option<IdSeq>,
    /// Whether the sequences of the tensor and ragged classes are held only there (`arraysOnly`, format v8).
    arrays_only: bool,
}

impl Section {
    fn open(group: &Group) -> Result<Self> {
        let path = group.path().to_owned();
        let need = |name: &str| -> Result<BitPacked> {
            bit_packed(group, name)?
                .ok_or_else(|| Error::format(format!("section '{path}' has no '{name}' column (SPECIFICATIONS.md §7.2)")))
        };
        let datatypes = need("datatypes")?;
        let offsets = need("offsets")?;
        let len = datatypes.len();
        let parallel = |name: &str, column: &Option<BitPacked>| -> Result<()> {
            match column {
                Some(c) if c.len() != len => Err(Error::format(format!(
                    "'{path}/{name}' holds {} entries where the section has {len} nodes: every column has one entry a node (SPECIFICATIONS.md §7.2)",
                    c.len()
                ))),
                _ => Ok(()),
            }
        };
        parallel("offsets", &Some(offsets.clone()))?;
        let typed_literals = bit_packed(group, "typedLiterals")?;
        let lang_tags = bit_packed(group, "langTags")?;
        let lang_dirs = bit_packed(group, "langDirs")?;
        parallel("typedLiterals", &typed_literals)?;
        parallel("langTags", &lang_tags)?;
        parallel("langDirs", &lang_dirs)?;
        let all = |f: Option<Fcd>| -> Result<Vec<std::sync::Arc<str>>> {
            match f {
                Some(f) => (0..f.len()).map(|i| f.get(i)).collect(),
                None => Ok(Vec::new()),
            }
        };
        let section = Section {
            len,
            datatypes,
            offsets,
            typed_literals,
            lang_tags,
            lang_dirs,
            iri: fcd(group, "iri")?,
            strings: fcd(group, "strings")?,
            integers: bit_packed(group, "integers")?,
            longs: bit_packed(group, "longs")?,
            floats: raw_values(group, "floats", 4)?,
            doubles: raw_values(group, "doubles", 8)?,
            datatype_iris: all(fcd(group, "typedLiteralsDictionary")?)?,
            langs: all(fcd(group, "langs")?)?,
            triple_terms: bit_packed(group, "tripleTerms")?,
            sequence_starts: id_seq(group, "sequenceStarts")?,
            sequence_elements: id_seq(group, "sequenceElements")?,
            num_slots: match group.array("sequenceElements") {
                Some(a) if a.has_attr("numSlots") => Some(a.int_attr("numSlots")?),
                _ => None,
            },
            sequence_index: match (
                id_seq(group, "sequenceIndexElements")?,
                id_seq(group, "sequenceIndexStarts")?,
                id_seq(group, "sequenceIndexSequences")?,
            ) {
                (Some(e), Some(st), Some(q)) if st.len() == e.len() + 1 => Some([e, st, q]),
                (Some(e), Some(st), Some(_)) => {
                    return Err(Error::format(format!(
                        "'{path}' has an element index of {} elements and {} starts, not one more (SPECIFICATIONS.md §7.6d)",
                        e.len(),
                        st.len()
                    )));
                }
                (None, None, None) => None,
                _ => {
                    return Err(Error::format(format!(
                        "'{path}' has some of the element index's three datasets and not the others (SPECIFICATIONS.md §7.6d)"
                    )));
                }
            },
            sequence_arrays: id_seq(group, "sequenceArrays")?,
            arrays_only: match group.array("sequenceArrays") {
                Some(a) if a.has_attr("arraysOnly") => a.int_attr("arraysOnly")? == 1,
                _ => false,
            },
            path,
        };
        section.check_bands()?;
        Ok(section)
    }

    /// The sequence suffix and the triple-term band agree with the `datatypes`
    /// column (SPEC §7.6a, §7.6b), as the reference checks them when it opens
    /// a store (`checkSequenceSuffix`, `checkTripleTermBand`): every scan is
    /// clamped to them by their counts alone, so a store that disagreed would
    /// read component ids for plain literals without a word. The rows inside
    /// are `-verify -deep`'s.
    fn check_bands(&self) -> Result<()> {
        let path = &self.path;
        crate::remote::caught(|| {
            let kind = |row: u64| self.datatypes.get(row);
            let mut end = self.len;
            match (&self.sequence_starts, &self.sequence_elements) {
                (None, Some(_)) => {
                    return Err(Error::format(format!("'{path}': sequenceElements without sequenceStarts (SPECIFICATIONS.md §7.6b)")));
                }
                (None, None) => {}
                (Some(starts), elements) => {
                    let (n, count) = (starts.len(), elements.as_ref().map_or(0, IdSeq::len));
                    let rows = n.saturating_sub(1);
                    let sequence = DataType::Sequence as u64;
                    let slots = self.num_slots.unwrap_or(0);
                    let consistent = rows >= 1
                        && rows <= self.len
                        && kind(self.len - rows) == sequence
                        && (rows == self.len || kind(self.len - rows - 1) != sequence)
                        && starts.get(0) == 0
                        && starts.get(rows) == count
                        && slots >= 0
                        && slots as u64 <= count;
                    if !consistent {
                        return Err(Error::format(format!(
                            "'{path}': the sequence stores ({n} starts, {count} elements) do not match the SEQUENCE suffix of the datatypes column"
                        )));
                    }
                    end = self.len - rows;
                }
            }
            if let Some(triples) = &self.triple_terms {
                let (n, triple) = (triples.len(), DataType::TripleTerm as u64);
                let rows = n / 3;
                let consistent = n % 3 == 0
                    && rows >= 1
                    && rows <= end
                    && kind(end - rows) == triple
                    && kind(end - 1) == triple
                    && (rows == end || kind(end - rows - 1) != triple);
                if !consistent {
                    return Err(Error::format(format!(
                        "'{path}': the tripleTerms store ({n} entries, {rows} terms) does not match the TRIPLE_TERM band of the datatypes column"
                    )));
                }
            }
            Ok(())
        })
    }

    /// How many nodes the section holds: its ids are 1 to this.
    pub fn len(&self) -> u64 {
        self.len
    }

    /// Whether the section holds no node.
    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    /// The data type of the node with section id `id`.
    pub fn data_type(&self, id: u64) -> Result<DataType> {
        crate::remote::caught(|| {
            self.check(id)?;
            let ordinal = self.datatypes.get(id - 1);
            DataType::from_ordinal(ordinal).ok_or_else(|| {
                Error::format(format!(
                    "node {id} of '{}' has DataType ordinal {ordinal}, which no version of the format writes (SPECIFICATIONS.md §7.4)",
                    self.path
                ))
            })
        })
    }

    fn check(&self, id: u64) -> Result<()> {
        if id == 0 || id > self.len {
            return Err(Error::format(format!("id {id} is not in '{}', whose ids are 1 to {}", self.path, self.len)));
        }
        Ok(())
    }

    fn corrupt(&self, id: u64, what: impl std::fmt::Display) -> Error {
        Error::format(format!("node {id} of '{}': {what}", self.path))
    }

    fn string(&self, store: &Option<Fcd>, name: &str, id: u64, offset: u64) -> Result<std::sync::Arc<str>> {
        let Some(f) = store else {
            return Err(self.corrupt(id, format!("its value is in '{name}', which the section does not have")));
        };
        if offset >= f.len() {
            return Err(self.corrupt(id, format!("offset {offset} is past the {} entries of '{name}'", f.len())));
        }
        f.get(offset)
    }

    fn packed<'a>(&self, store: &'a Option<BitPacked>, name: &str, id: u64, offset: u64) -> Result<&'a BitPacked> {
        match store {
            Some(s) if offset < s.len() => Ok(s),
            Some(s) => Err(self.corrupt(id, format!("offset {offset} is past the {} entries of '{name}'", s.len()))),
            None => Err(self.corrupt(id, format!("its value is in '{name}', which the section does not have"))),
        }
    }

    fn raw<'a>(&self, store: &'a Option<Data>, name: &str, id: u64, offset: u64, size: u64) -> Result<&'a Data> {
        match store {
            Some(d) if offset.checked_add(1).and_then(|n| n.checked_mul(size)).is_some_and(|end| end <= d.len()) => Ok(d),
            Some(d) => Err(self.corrupt(id, format!("offset {offset} is past the {} entries of '{name}'", d.len() / size))),
            None => Err(self.corrupt(id, format!("its value is in '{name}', which the section does not have"))),
        }
    }

    /// The `(first, end)` positions in `sequenceElements` of the sequence with ordinal `k`.
    fn sequence_range(&self, id: u64, k: u64) -> Result<(u64, u64)> {
        let Some(starts) = &self.sequence_starts else {
            return Err(self.corrupt(id, "a sequence in a section without 'sequenceStarts'"));
        };
        if k + 1 >= starts.len() {
            return Err(
                self.corrupt(id, format!("sequence ordinal {k} is past the {} of 'sequenceStarts'", starts.len().saturating_sub(1)))
            );
        }
        let (first, end) = (starts.get(k), starts.get(k + 1));
        let held = self.sequence_elements.as_ref().map_or(0, IdSeq::len);
        if first > end || end > held {
            return Err(self.corrupt(id, format!("its elements {first}..{end} lie outside the {held} of 'sequenceElements'")));
        }
        Ok((first, end))
    }
}

/// The dictionary of a store: its three sections (SPEC §7.1). A section a
/// store does not need is absent, and an empty store has none.
#[derive(Debug)]
pub struct Dictionary {
    /// The order the terms are in.
    order: TermOrder,
    entities: Option<Section>,
    predicates: Option<Section>,
    literals: Option<Section>,
    /// What `locate` found, by id space (entity, predicate, object): the
    /// reference's search cache.
    located: [Cache<Term, Option<u64>>; 3],
    /// What `term` made of an id, by id space.
    extracted: [Cache<u64, Term>; 3],
    /// The packed sequences of `/.BG/arrays` (SPEC §7.6c), when the store has them.
    packed: Option<crate::arrays::read::PackedSequences>,
    /// Whether a sequence a tensor or ragged class holds is read from its arrays even when its
    /// canonical elements are stored too: `-verify` reads the canonical ones, to check the arrays against.
    packed_reads: std::sync::atomic::AtomicBool,
}

/// Terms each of a dictionary's caches holds, in weight (a term weighs 1,
/// and 1 more for each 256 bytes of text). The reference keeps 65,536, in
/// caches that admit an entry by how often it is asked for; this one keeps
/// what came last, and a query that writes more terms than it holds (OKN's
/// `prokn/list_diseases`: 54,291 diseases and their labels, all object ids)
/// found none of them kept on its next run (0.45 s, 0.17 s with 1,048,576).
/// A cache fills only as terms are asked for.
const CACHED_TERMS: u64 = 1 << 20;

fn space_no(space: IdSpace) -> usize {
    match space {
        IdSpace::Entity => 0,
        IdSpace::Predicate => 1,
        IdSpace::Object => 2,
    }
}

/// The weight of a term kept in a cache: a sequence may hold thousands.
fn term_weight(t: &Term) -> u32 {
    let text = match t {
        Term::Iri(s) | Term::Blank(s) => s.len(),
        Term::Literal(l) => l.lexical().len(),
        Term::Triple(_) | Term::Sequence(_) => term_bytes(t) as usize,
    };
    crate::cache::weight_of_text(text)
}

/// What a term holds, or near it: a copy of one shares it.
fn term_bytes(t: &Term) -> u32 {
    fn bytes(t: &Term) -> usize {
        // A text, and the counts of what shares it.
        const TEXT: usize = 32;
        match t {
            Term::Iri(s) | Term::Blank(s) => s.len() + TEXT,
            Term::Literal(l) => l.lexical().len() + l.datatype().len() + 2 * TEXT,
            Term::Triple(t) => bytes(&t.subject) + bytes(&t.predicate) + bytes(&t.object),
            Term::Sequence(elements) => elements.iter().map(|e| std::mem::size_of::<Term>() + e.as_ref().map_or(0, bytes)).sum(),
        }
    }
    u32::try_from(bytes(t)).unwrap_or(u32::MAX)
}

/// The elements of a sequence and of those in it, however deep; 0 of any other term.
fn elements_of(t: &Term) -> u64 {
    let Term::Sequence(elements) = t else { return 0 };
    elements.len() as u64 + elements.iter().flatten().map(elements_of).sum::<u64>()
}

/// Which id space an id is in.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum IdSpace {
    /// Graph names, subjects and non-literal objects.
    Entity,
    /// Predicates.
    Predicate,
    /// Objects: the entities, then the literals section (SPEC §7.1).
    Object,
}

impl Dictionary {
    /// Opens the sections of the `dictionary` group of a store up to format v8.
    pub fn open(group: &Group) -> Result<Self> {
        Self::open_with(group, None, TermOrder::Fields)
    }

    /// Opens the sections of the `dictionary` group, its packed sequences in
    /// `arrays`, the store's `/.BG/arrays` group (SPEC §7.6c), when it has one,
    /// and its terms in `order`, which the store's format version says
    /// ([`TermOrder::of_version`]).
    pub fn open_with(group: &Group, arrays: Option<&Group>, order: TermOrder) -> Result<Self> {
        let section = |name: &str| group.group(name).map(Section::open).transpose();
        let mut d = Dictionary {
            order,
            entities: section("entities")?,
            predicates: section("predicates")?,
            literals: section("literals")?,
            located: std::array::from_fn(|_| Cache::new(CACHED_TERMS)),
            extracted: std::array::from_fn(|_| Cache::new(CACHED_TERMS)),
            packed: None,
            packed_reads: std::sync::atomic::AtomicBool::new(true),
        };
        if let Some(classes) = d.literals.as_ref().and_then(|s| s.sequence_arrays.clone()) {
            if classes.len() != d.num_sequences() {
                return Err(Error::format(format!(
                    "sequenceArrays holds {} entries for {} sequences (SPECIFICATIONS.md §7.6c)",
                    classes.len(),
                    d.num_sequences()
                )));
            }
            d.packed = Some(crate::arrays::read::PackedSequences::new(classes, d.first_sequence_id(), arrays)?);
        }
        Ok(d)
    }

    /// Whether the sequences of the tensor and ragged classes are held only in
    /// `/.BG/arrays` (format v8, `arraysOnly`, SPEC §7.6e): such a sequence has no
    /// stored elements, and a sequence is found by comparing terms.
    pub fn arrays_only(&self) -> bool {
        self.literals.as_ref().is_some_and(|s| s.arrays_only)
    }

    /// Whether the sequence with object id `id` is held only in `/.BG/arrays` (format v8).
    pub fn held_only_in_arrays(&self, id: u64) -> Result<bool> {
        match &self.packed {
            Some(p) if self.arrays_only() && self.is_sequence(id) => p.numeric_holds(id - self.first_sequence_id()),
            _ => Ok(false),
        }
    }

    /// The object ids of the sequences held only in `/.BG/arrays` (format v8),
    /// ascending; none in any other store. The element index has no entries
    /// for them (SPEC §7.6e), so a reader narrowing by it adds these.
    pub fn held_sequences(&self) -> Result<&[u64]> {
        match &self.packed {
            Some(p) if self.arrays_only() => crate::remote::caught(|| Ok(p.numeric_ids())),
            _ => Ok(&[]),
        }
    }

    /// Whether a leaf or inner sequence of the sequence with object id `id`,
    /// at any depth, may have a dictionary row: false only for a sequence held
    /// only in `/.BG/arrays` whose class says it shares none (`shared = 0`,
    /// SPEC §7.6e), whose leaves no term with an id is equal to.
    pub fn held_shares_dictionary(&self, id: u64) -> Result<bool> {
        match &self.packed {
            Some(p) if self.held_only_in_arrays(id)? => p.shares(id - self.first_sequence_id()),
            _ => Ok(true),
        }
    }

    /// The packed sequences, when the store has `/.BG/arrays`.
    pub(crate) fn packed(&self) -> Option<&crate::arrays::read::PackedSequences> {
        self.packed.as_ref()
    }

    /// Reads a sequence a tensor or ragged class holds from its arrays (the
    /// default), or from its canonical elements when it has them (`false`).
    pub fn set_packed_reads(&self, on: bool) {
        self.packed_reads.store(on, std::sync::atomic::Ordering::Relaxed);
        self.extracted[space_no(IdSpace::Object)].clear();
    }

    /// The canonical elements of the sequence with object id `id`, never read
    /// from `/.BG/arrays`: `None` for one held only there (v8) or no sequence.
    pub fn canonical_sequence(&self, id: u64) -> Result<Option<Term>> {
        crate::remote::caught(|| {
            if !self.is_sequence(id) || self.held_only_in_arrays(id)? {
                return Ok(None);
            }
            let section = self.literals.as_ref().expect("a sequence is a literal");
            let (first, end) = section.sequence_range(id, id - self.first_sequence_id())?;
            let mut held = end - first;
            let mut elements = Vec::with_capacity((end - first) as usize);
            for at in first..end {
                let element = self.sequence_element_at_raw(at);
                elements.push(if element == 0 { None } else { Some(self.extract_in(IdSpace::Object, element, 1, &mut held)?) });
            }
            Ok(Some(Term::Sequence(elements)))
        })
    }

    /// The order the terms are in, which their ids are ranks of (SPEC §6).
    pub fn order(&self) -> TermOrder {
        self.order
    }

    /// The `entities` section.
    pub fn entities(&self) -> Option<&Section> {
        self.entities.as_ref()
    }

    /// The `predicates` section.
    pub fn predicates(&self) -> Option<&Section> {
        self.predicates.as_ref()
    }

    /// The `literals` section.
    pub fn literals(&self) -> Option<&Section> {
        self.literals.as_ref()
    }

    /// How many entities: the greatest entity id, and the offset of the literals in the object id space.
    pub fn num_entities(&self) -> u64 {
        self.entities.as_ref().map_or(0, Section::len)
    }

    /// How many predicates.
    pub fn num_predicates(&self) -> u64 {
        self.predicates.as_ref().map_or(0, Section::len)
    }

    /// How many nodes the literals section holds: literals, triple terms and sequences.
    pub fn num_literals(&self) -> u64 {
        self.literals.as_ref().map_or(0, Section::len)
    }

    /// The greatest object id.
    pub fn num_objects(&self) -> u64 {
        self.num_entities() + self.num_literals()
    }

    /// Whether the store holds no term at all (SPEC §7.9).
    pub fn is_empty(&self) -> bool {
        self.entities.is_none() && self.predicates.is_none() && self.literals.is_none()
    }

    /// See [`crate::BeakGraph::set_cached_terms`].
    pub(crate) fn set_cached_terms(&self, terms: u64) {
        self.located.iter().for_each(|c| c.set_capacity(terms));
        self.extracted.iter().for_each(|c| c.set_capacity(terms));
    }

    /// The term with id `id` in `space` (SPEC §7.7).
    pub fn term(&self, space: IdSpace, id: u64) -> Result<Term> {
        crate::remote::caught(|| self.extract_kept(space, id))
    }

    /// The entity with id `id`: a graph name or a subject.
    pub fn entity(&self, id: u64) -> Result<Term> {
        self.term(IdSpace::Entity, id)
    }

    /// The predicate with id `id`.
    pub fn predicate(&self, id: u64) -> Result<Term> {
        self.term(IdSpace::Predicate, id)
    }

    /// The object with object-space id `id`.
    pub fn object(&self, id: u64) -> Result<Term> {
        self.term(IdSpace::Object, id)
    }

    /// [`Dictionary::term`] for a caller already within a remote read's
    /// guard (`remote::caught`): a scan, or a query's evaluation.
    pub(crate) fn term_raw(&self, space: IdSpace, id: u64) -> Result<Term> {
        self.extract_kept(space, id)
    }

    /// The term of an id, made once and kept for the next one that asks.
    fn extract_kept(&self, space: IdSpace, id: u64) -> Result<Term> {
        self.extracted[space_no(space)].get_or_try(&id, term_weight, || self.extract(space, id))
    }

    /// The id of `term` in `space`, or `None` when the store does not hold it:
    /// a binary search of the section with the term order (SPEC §6), since an
    /// id is a rank and nothing else records it. The term is looked up as it
    /// is: a caller canonicalizes a number first ([`crate::ingest::canonical_numeric`]).
    pub fn locate(&self, space: IdSpace, term: &Term) -> Result<Option<u64>> {
        let cache = &self.located[space_no(space)];
        if let Some(found) = cache.get(term) {
            return Ok(found);
        }
        let found = self.search(space, term)?;
        cache.insert(term.clone(), found, term_weight(term), term_bytes(term));
        Ok(found)
    }

    /// [`Dictionary::locate`], without its cache.
    fn search(&self, space: IdSpace, term: &Term) -> Result<Option<u64>> {
        crate::remote::caught(|| {
            // An IRI or a blank node is an entity in every position but the predicate's.
            let in_entities = !matches!(term, Term::Literal(_) | Term::Triple(_) | Term::Sequence(_));
            let (section, section_space, base) = match space {
                IdSpace::Predicate => (&self.predicates, IdSpace::Predicate, 0),
                IdSpace::Entity => (&self.entities, IdSpace::Entity, 0),
                IdSpace::Object if in_entities => (&self.entities, IdSpace::Entity, 0),
                IdSpace::Object => (&self.literals, IdSpace::Object, self.num_entities()),
            };
            if space != IdSpace::Object && !in_entities {
                return Ok(None);
            }
            // A sequence by its elements' ids, without extracting a candidate (SPEC §7.6b);
            // in a store that holds some only in its arrays, by comparing terms (SPEC §7.6e).
            if let Term::Sequence(elements) = term {
                if self.arrays_only() {
                    let (mut low, mut high) = (self.first_sequence_id(), self.num_objects());
                    while low <= high {
                        let mid = low + (high - low) / 2;
                        match self.order.compare(&self.extract_kept(IdSpace::Object, mid)?, term) {
                            std::cmp::Ordering::Equal => return Ok(Some(mid)),
                            std::cmp::Ordering::Less => low = mid + 1,
                            std::cmp::Ordering::Greater => high = mid - 1,
                        }
                    }
                    return Ok(None);
                }
                return match self.element_ids(elements)? {
                    Some(ids) => self.locate_sequence_ids(&ids),
                    None => Ok(None),
                };
            }
            let Some(section) = section else {
                return Ok(None);
            };
            let (mut low, mut high) = (1u64, section.len());
            while low <= high {
                let mid = low + (high - low) / 2;
                let candidate = self.extract_kept(section_space, base + mid)?;
                match self.order.compare(&candidate, term) {
                    std::cmp::Ordering::Equal => return Ok(Some(base + mid)),
                    std::cmp::Ordering::Less => low = mid + 1,
                    std::cmp::Ordering::Greater => high = mid - 1,
                }
            }
            Ok(None)
        })
    }

    /// Whether a literal of the store may be of the XSD type with the local
    /// name `datatype`, `float` or `double`: some are kept by value, some by a
    /// lexical form of their own, and those only the arrays have are not
    /// looked for.
    #[cfg(feature = "sparql")]
    pub(crate) fn may_hold(&self, datatype: &str) -> bool {
        self.arrays_only()
            || [&self.entities, &self.literals].into_iter().flatten().any(|s| {
                let values = if datatype == "float" { &s.floats } else { &s.doubles };
                values.as_ref().is_some_and(|v| !v.is_empty()) || s.datatype_iris.iter().any(|iri| iri.strip_prefix(XSD) == Some(datatype))
            })
    }

    /// How many RDF-array sequences the store holds (format v7, SPEC §7.6b):
    /// the last rows of the literals section, after the triple terms.
    pub fn num_sequences(&self) -> u64 {
        self.literals.as_ref().and_then(|s| s.sequence_starts.as_ref()).map_or(0, |starts| starts.len().saturating_sub(1))
    }

    /// How many triple terms the literals section holds (SPEC §7.6a): its
    /// `tripleTerms` entries over three, the band of rows just before the sequences.
    pub fn num_triple_terms(&self) -> u64 {
        self.literals.as_ref().and_then(|s| s.triple_terms.as_ref()).map_or(0, |t| t.len() / 3)
    }

    /// The empty slots the sequences hold, as `numSlots` records them; `None` where it is not recorded.
    pub fn recorded_slots(&self) -> Option<i64> {
        self.literals.as_ref().and_then(|s| s.num_slots)
    }

    /// The object id of the first sequence, ordinal 0; the others follow it
    /// to the last object id. Past the last object id when there is none.
    pub fn first_sequence_id(&self) -> u64 {
        self.num_objects() - self.num_sequences() + 1
    }

    /// Whether the object id `id` names a sequence.
    pub fn is_sequence(&self, id: u64) -> bool {
        id >= self.first_sequence_id() && id <= self.num_objects()
    }

    fn sequence_store(&self) -> Option<(&Section, &IdSeq)> {
        let section = self.literals.as_ref()?;
        Some((section, section.sequence_starts.as_ref()?))
    }

    /// The positions in `sequenceElements` of the elements of the sequence
    /// with object id `id`, `None` when `id` names no sequence.
    pub fn sequence_bounds(&self, id: u64) -> Result<Option<Range<u64>>> {
        crate::remote::caught(|| {
            if !self.is_sequence(id) {
                return Ok(None);
            }
            let section = self.literals.as_ref().expect("a sequence is a literal");
            let (first, end) = section.sequence_range(id, id - self.first_sequence_id())?;
            Ok(Some(first..end))
        })
    }

    /// The element at position `at` of `sequenceElements`: an object id, or 0
    /// for an empty slot (SPEC §7.6b).
    pub fn sequence_element_at(&self, at: u64) -> Result<u64> {
        crate::remote::caught(|| Ok(self.sequence_element_at_raw(at)))
    }

    pub(crate) fn sequence_element_at_raw(&self, at: u64) -> u64 {
        self.literals.as_ref().and_then(|s| s.sequence_elements.as_ref()).map_or(0, |e| e.get(at))
    }

    /// The element ids of the sequence with object id `id`, 0 for a slot;
    /// `None` when `id` names no sequence.
    pub fn sequence_ids(&self, id: u64) -> Result<Option<Vec<u64>>> {
        crate::remote::caught(|| Ok(self.sequence_bounds(id)?.map(|range| range.map(|at| self.sequence_element_at_raw(at)).collect())))
    }

    /// The order of the sequence with ordinal `k` against the element ids
    /// `ids`, looking at its first `ids.len()` elements only when `prefix`:
    /// element by element, a proper prefix first, a slot (0) first of all
    /// (SPEC §7.6b), which is the order of their ids.
    fn compare_sequence(&self, k: u64, ids: &[u64], prefix: bool) -> Result<Ordering> {
        let (_, starts) = self.sequence_store().expect("a sequence ordinal was given");
        let (first, end) = (starts.get(k), starts.get(k + 1));
        let len = end.saturating_sub(first);
        for (i, &id) in ids.iter().enumerate() {
            if i as u64 >= len {
                return Ok(Ordering::Less);
            }
            match self.sequence_element_at_raw(first + i as u64).cmp(&id) {
                Ordering::Equal => {}
                other => return Ok(other),
            }
        }
        Ok(if prefix || len == ids.len() as u64 { Ordering::Equal } else { Ordering::Greater })
    }

    /// The first sequence ordinal at or after which `after` holds of the
    /// comparison with `ids` (`num_sequences` when none): a binary search.
    fn first_sequence_where(&self, ids: &[u64], prefix: bool, after: impl Fn(Ordering) -> bool) -> Result<u64> {
        let (mut low, mut high) = (0, self.num_sequences());
        while low < high {
            let mid = low + (high - low) / 2;
            if after(self.compare_sequence(mid, ids, prefix)?) {
                high = mid;
            } else {
                low = mid + 1;
            }
        }
        Ok(low)
    }

    /// The object id of the sequence whose elements are the object ids `ids`
    /// (0 an empty slot), found on ids: the sequences are ordered as their id
    /// arrays are (SPEC §7.6b), so no element is extracted.
    pub fn locate_sequence_ids(&self, ids: &[u64]) -> Result<Option<u64>> {
        crate::remote::caught(|| {
            if self.num_sequences() == 0 {
                return Ok(None);
            }
            let k = self.first_sequence_where(ids, false, |o| o != Ordering::Less)?;
            Ok((k < self.num_sequences() && self.compare_sequence(k, ids, false)? == Ordering::Equal).then(|| self.first_sequence_id() + k))
        })
    }

    /// The object ids of the sequences whose first elements are `prefix`:
    /// they are contiguous (SPEC §7.6b). Every sequence for an empty prefix.
    pub fn sequences_with_prefix(&self, prefix: &[u64]) -> Result<Range<u64>> {
        crate::remote::caught(|| {
            let start = self.first_sequence_where(prefix, true, |o| o != Ordering::Less)?;
            let end = self.first_sequence_where(prefix, true, |o| o == Ordering::Greater)?;
            let first = self.first_sequence_id();
            Ok(first + start..first + end.max(start))
        })
    }

    /// The object ids of the sequences whose first elements are the terms
    /// `prefix` (`None` an empty slot), found by comparing terms (SPEC §6.1),
    /// as a store holding sequences only in its arrays must be searched
    /// (format v8, SPEC §7.6e): its held sequences have no element ids, and
    /// their leaves may have no dictionary rows. The suffix is in the order of
    /// the terms, so they are contiguous. Every sequence for an empty prefix.
    pub fn sequences_with_prefix_terms(&self, prefix: &[Option<Term>]) -> Result<Range<u64>> {
        crate::remote::caught(|| {
            let first = self.first_sequence_id();
            let end = self.num_objects() + 1;
            if prefix.is_empty() || first >= end {
                return Ok(first..end.max(first));
            }
            let order = |id: u64| -> Result<Ordering> {
                let Term::Sequence(row) = self.extract_kept(IdSpace::Object, id)? else {
                    return Err(Error::format(format!("Corrupt store: object {id} of the sequence suffix is not a sequence")));
                };
                for (e1, e2) in row.iter().zip(prefix) {
                    let c = match (e1, e2) {
                        (None, None) => Ordering::Equal,
                        (None, Some(_)) => Ordering::Less,
                        (Some(_), None) => Ordering::Greater,
                        (Some(t1), Some(t2)) => self.order.compare(t1, t2),
                    };
                    if c != Ordering::Equal {
                        return Ok(c);
                    }
                }
                Ok(if row.len() < prefix.len() { Ordering::Less } else { Ordering::Equal })
            };
            let partition = |after: &dyn Fn(Ordering) -> bool| -> Result<u64> {
                let (mut low, mut high) = (first, end);
                while low < high {
                    let mid = low + (high - low) / 2;
                    if after(order(mid)?) {
                        high = mid;
                    } else {
                        low = mid + 1;
                    }
                }
                Ok(low)
            };
            let start = partition(&|o| o != Ordering::Less)?;
            let stop = partition(&|o| o == Ordering::Greater)?;
            Ok(start..stop.max(start))
        })
    }

    /// The element ids of `elements` - each located, a nested sequence by its
    /// own elements - or `None` when the store lacks one, and so every
    /// sequence that holds it.
    pub fn element_ids(&self, elements: &[Option<Term>]) -> Result<Option<Vec<u64>>> {
        crate::remote::caught(|| {
            let mut ids = Vec::with_capacity(elements.len());
            for element in elements {
                match element {
                    None => ids.push(0),
                    Some(term) => match self.locate(IdSpace::Object, term)? {
                        Some(id) => ids.push(id),
                        None => return Ok(None),
                    },
                }
            }
            Ok(Some(ids))
        })
    }

    /// Whether the store has the element index (`-seqindex`, SPEC §7.6d).
    pub fn has_sequence_index(&self) -> bool {
        self.literals.as_ref().is_some_and(|s| s.sequence_index.is_some())
    }

    /// The ordinals of the sequences that hold the element id `element` (0, a
    /// slot), ascending, from the element index; `None` without the index.
    pub fn sequences_holding(&self, element: u64) -> Result<Option<Vec<u64>>> {
        crate::remote::caught(|| self.sequences_holding_raw(element))
    }

    pub(crate) fn sequences_holding_raw(&self, element: u64) -> Result<Option<Vec<u64>>> {
        let Some([elements, starts, sequences]) = self.literals.as_ref().and_then(|s| s.sequence_index.as_ref()) else { return Ok(None) };
        let (mut low, mut high) = (0, elements.len());
        while low < high {
            let mid = low + (high - low) / 2;
            if elements.get(mid) < element {
                low = mid + 1;
            } else {
                high = mid;
            }
        }
        if low == elements.len() || elements.get(low) != element {
            return Ok(Some(Vec::new()));
        }
        // There are as many starts as elements and one more ([`Section::open`]).
        let (first, end) = (starts.get(low), starts.get(low + 1));
        if first > end || end > sequences.len() {
            return Err(Error::format(format!(
                "Corrupt dictionary: the element index has the sequences of {element} at {first}..{end} of {} (SPECIFICATIONS.md §7.6d)",
                sequences.len()
            )));
        }
        Ok(Some((first..end).map(|i| sequences.get(i)).collect()))
    }

    /// The element index's three datasets as they are stored, for `-verify`.
    pub(crate) fn sequence_index_columns(&self) -> Option<[Vec<u64>; 3]> {
        let index = self.literals.as_ref()?.sequence_index.as_ref()?;
        Some(index.each_ref().map(|c| (0..c.len()).map(|i| c.get(i)).collect()))
    }

    /// The object-space ids of the numbers whose values lie from `low` to
    /// `high` (each included; `None` is no bound), whatever their datatypes:
    /// two binary searches of the literals, numbers being one block of them
    /// ordered by exact value. NaN is the greatest number, after `+INF`.
    pub fn numbers_within(&self, low: Option<&Number>, high: Option<&Number>) -> Result<Range<u64>> {
        crate::remote::caught(|| {
            let Some(literals) = &self.literals else {
                return Ok(0..0);
            };
            let base = self.num_entities();
            // The first literal row (1-based) for which `after` holds, `len + 1` when none.
            let first = |after: &dyn Fn(Ordering) -> bool, bound: &Number| -> Result<u64> {
                let (mut low, mut high) = (1u64, literals.len() + 1);
                while low < high {
                    let mid = low + (high - low) / 2;
                    if after(crate::order::against_number(&self.extract(IdSpace::Object, base + mid)?, bound)) {
                        high = mid;
                    } else {
                        low = mid + 1;
                    }
                }
                Ok(low)
            };
            let start = first(&|o| o != Ordering::Less, low.unwrap_or(&Number::NegInf))?;
            let end = match high {
                Some(high) => first(&|o| o == Ordering::Greater, high)?,
                // Past NaN, the greatest: the end of the numbers.
                None => first(&|o| o == Ordering::Greater, &Number::NaN)?,
            };
            Ok(base + start..base + end.max(start))
        })
    }

    /// The ids of the subject (an entity), predicate and object (object
    /// space) of the triple term with object-space id `id`, read from
    /// `tripleTerms` without extracting a term; `None` when the node is not a
    /// triple term (SPEC §7.6a).
    pub fn triple_term_ids(&self, id: u64) -> Result<Option<[u64; 3]>> {
        crate::remote::caught(|| {
            if id <= self.num_entities() {
                return Ok(None);
            }
            let (section, local) = self.section(IdSpace::Object, id)?;
            if section.data_type(local)? != DataType::TripleTerm {
                return Ok(None);
            }
            let offset = section.offsets.get(local - 1);
            let store =
                section.triple_terms.as_ref().ok_or_else(|| section.corrupt(local, "a triple term in a section without 'tripleTerms'"))?;
            let at = offset
                .checked_mul(3)
                .filter(|at| at + 2 < store.len())
                .ok_or_else(|| section.corrupt(local, format!("triple term {offset} is past the {} of 'tripleTerms'", store.len() / 3)))?;
            Ok(Some([store.get(at), store.get(at + 1), store.get(at + 2)]))
        })
    }

    fn section(&self, space: IdSpace, id: u64) -> Result<(&Section, u64)> {
        let (section, name, local) = match space {
            IdSpace::Entity => (&self.entities, "entities", id),
            IdSpace::Predicate => (&self.predicates, "predicates", id),
            IdSpace::Object if id <= self.num_entities() => (&self.entities, "entities", id),
            IdSpace::Object => (&self.literals, "literals", id - self.num_entities()),
        };
        let section = section
            .as_ref()
            .ok_or_else(|| Error::format(format!("id {id} names a node of the '{name}' section, which the store does not have")))?;
        section.check(local)?;
        Ok((section, local))
    }

    fn extract(&self, space: IdSpace, id: u64) -> Result<Term> {
        self.extract_in(space, id, 0, &mut 0)
    }

    /// The most elements a term may have, those of the sequences in it counted
    /// as often as they are in it: as many as the store has, and [`REPEATED`] more.
    fn most_elements(&self) -> u64 {
        let elements = self.literals.as_ref().and_then(|s| s.sequence_elements.as_ref()).map_or(0, IdSeq::len);
        let packed = self.packed.as_ref().map_or(0, crate::arrays::read::PackedSequences::values);
        elements.saturating_add(packed).saturating_add(REPEATED)
    }

    /// Counts `more` elements of the term that `id` is, or is in, into `held`.
    fn hold(&self, section: &Section, id: u64, more: u64, held: &mut u64) -> Result<()> {
        *held = held.saturating_add(more);
        // Few terms have as many as any store allows: the store is asked for its own only then.
        if *held > REPEATED && *held > self.most_elements() {
            return Err(section.corrupt(id, format!("a term of more than {} elements, its sequences written out", self.most_elements())));
        }
        Ok(())
    }

    /// The term of `id`, `depth` levels down in one that has `held` elements so far.
    fn extract_in(&self, space: IdSpace, id: u64, depth: usize, held: &mut u64) -> Result<Term> {
        let (section, id) = self.section(space, id)?;
        if depth > MAX_NESTING {
            return Err(section.corrupt(id, format!("terms nested deeper than {MAX_NESTING} levels (SPECIFICATIONS.md §9.5)")));
        }
        let row = id - 1;
        let offset = section.offsets.get(row);
        let typed = |lexical: String, datatype: &str| Term::Literal(Literal::typed(lexical, format!("{XSD}{datatype}")));
        Ok(match section.data_type(id)? {
            DataType::Bnode => Term::Blank(blank_node_label(id).into()),
            DataType::Iri | DataType::RelativeIri => Term::Iri(section.string(&section.iri, "iri", id, offset)?),
            DataType::Integer => {
                let v = section.packed(&section.integers, "integers", id, offset)?.get_signed(offset);
                // Read as Java reads it: the low 32 bits, as an int.
                typed((v as i32).to_string(), "int")
            }
            DataType::Long => {
                let v = section.packed(&section.longs, "longs", id, offset)?.get_signed(offset);
                typed(v.to_string(), "long")
            }
            DataType::Float => {
                let d = section.raw(&section.floats, "floats", id, offset, 4)?;
                typed(javafmt::xsd_float(f32::from_bits((d.u64_be(offset * 4) >> 32) as u32)), "float")
            }
            DataType::Double => {
                let d = section.raw(&section.doubles, "doubles", id, offset, 8)?;
                typed(javafmt::xsd_double(f64::from_bits(d.u64_be(offset * 8))), "double")
            }
            DataType::String => {
                let lexical = section.string(&section.strings, "strings", id, offset)?;
                let tag = section.lang_tags.as_ref().map_or(0, |c| c.get(row));
                if tag > 0 {
                    let language = section
                        .langs
                        .get(tag as usize - 1)
                        .ok_or_else(|| section.corrupt(id, format!("language tag {tag} is past the {} of 'langs'", section.langs.len())))?;
                    let direction = match section.lang_dirs.as_ref().map_or(0, |c| c.get(row)) {
                        0 => None,
                        1 => Some(Direction::Ltr),
                        2 => Some(Direction::Rtl),
                        other => {
                            return Err(section
                                .corrupt(id, format!("base direction {other}; it is 0, 1 (ltr) or 2 (rtl) (SPECIFICATIONS.md §7.5.3)")));
                        }
                    };
                    Term::Literal(Literal::lang(lexical, language.clone(), direction))
                } else {
                    let datatype = section.typed_literals.as_ref().map_or(0, |c| c.get(row));
                    let iri = (datatype > 0)
                        .then(|| section.datatype_iris.get(datatype as usize - 1))
                        .flatten()
                        .ok_or_else(|| section.corrupt(id, format!("a literal without a language tag whose datatype id is {datatype}, of {} datatypes (SPECIFICATIONS.md §7.7)", section.datatype_iris.len())))?;
                    Term::Literal(Literal::typed(lexical, iri.clone()))
                }
            }
            DataType::TripleTerm => {
                let store =
                    section.triple_terms.as_ref().ok_or_else(|| section.corrupt(id, "a triple term in a section without 'tripleTerms'"))?;
                let at = offset
                    .checked_mul(3)
                    .filter(|at| at + 2 < store.len())
                    .ok_or_else(|| section.corrupt(id, format!("triple term {offset} is past the {} of 'tripleTerms'", store.len() / 3)))?;
                Term::triple(
                    self.extract_in(IdSpace::Entity, store.get(at), depth + 1, held)?,
                    self.extract_in(IdSpace::Predicate, store.get(at + 1), depth + 1, held)?,
                    self.extract_in(IdSpace::Object, store.get(at + 2), depth + 1, held)?,
                )
            }
            DataType::Sequence => {
                if let Some(packed) = &self.packed {
                    let held_only = section.arrays_only;
                    if held_only || self.packed_reads.load(std::sync::atomic::Ordering::Relaxed) {
                        let (first, end) = section.sequence_range(id, offset)?;
                        // A row held only in the arrays has an empty range; one with elements may be read either way.
                        if (!held_only || first == end)
                            && let Some(t) = packed.sequence(offset)?
                        {
                            if depth > 0 {
                                self.hold(section, id, elements_of(&t), held)?;
                            }
                            return Ok(t);
                        }
                    }
                }
                let (first, end) = section.sequence_range(id, offset)?;
                self.hold(section, id, end - first, held)?;
                let mut elements = Vec::with_capacity((end - first) as usize);
                for at in first..end {
                    let element = section.sequence_elements.as_ref().expect("a non-empty range was checked against it").get(at);
                    // 0 is an empty slot: real ids start at 1 (SPEC §7.6b).
                    elements.push(if element == 0 { None } else { Some(self.extract_in(IdSpace::Object, element, depth + 1, held)?) });
                }
                Term::Sequence(elements)
            }
        })
    }
}
