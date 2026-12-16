//! Native arrays: `/.BG/arrays` (SPEC §7.6c, §7.6e; the reference's
//! `SequenceArrays`), a store's numeric sequences, and its sequences that mix
//! types by position, laid out a second time as typed arrays that array tools
//! read with no knowledge of RDF.
//!
//! The classification depends on the store's set of sequences alone, never
//! on the input's order or the engine:
//!
//! - only top-level sequences (objects of a quad) are classified;
//! - a sequence packs as numbers when every leaf is a literal of one packable
//!   datatype, or a slot, a slot only where a leaf belongs; the levels below
//!   the outermost are rectangular; and it has at least `min_leaves` leaves;
//! - its key is (leaf datatype, inner shape): an outer length shared by at
//!   least `min_rows` sequences of a key is a tensor class of its own, and the
//!   key's other rows share one ragged class;
//! - a sequence no tensor or ragged class takes may be a record (module `record`):
//!   a class `rec_<n>` per signature at least `min_rows` sequences share.
//!
//! Classes are numbered 1, 2, …: the tensor and ragged classes in name order,
//! then `rec_1`, `rec_2`, …; `sequenceArrays` gives each sequence row its
//! class, 0 when unpacked. With `-arrays-only` (format v8) the sequences of the
//! tensor and ragged classes are held only there.

pub(crate) mod read;
pub(crate) mod record;

use std::collections::{BTreeMap, HashMap};

use crate::container::{AttrValue, ElementType, Group, StoreWriter, TypedSpec, TypedValues};
use crate::order::number;
use crate::term::{Literal, Term, XSD};
use crate::{Error, Result};

use record::{Column, RVal, RecRow};

/// The elements one append hands a typed array, at most (a piece holds at least one row).
pub const PIECE_ELEMENTS: u64 = 1 << 20;

/// The name of the group of the arrays, in `.BG`.
pub const ARRAYS: &str = "arrays";

/// What a record class's `xsd:dateTime` column counts since 1970-01-01T00:00:00
/// (`-arrays-time-unit`), one unit a store.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum TimeUnit {
    /// Seconds.
    S,
    /// Milliseconds.
    Ms,
    /// Microseconds, the default.
    #[default]
    Us,
    /// Nanoseconds.
    Ns,
}

impl TimeUnit {
    /// The unit `-arrays-time-unit` names: `s`, `ms`, `us` or `ns`.
    pub fn of(flag: &str) -> Option<TimeUnit> {
        Some(match flag {
            "s" => TimeUnit::S,
            "ms" => TimeUnit::Ms,
            "us" => TimeUnit::Us,
            "ns" => TimeUnit::Ns,
            _ => return None,
        })
    }

    /// Its CF name.
    pub fn cf(self) -> &'static str {
        match self {
            TimeUnit::S => "seconds",
            TimeUnit::Ms => "milliseconds",
            TimeUnit::Us => "microseconds",
            TimeUnit::Ns => "nanoseconds",
        }
    }

    /// The fractional digits of a second it holds.
    pub fn digits(self) -> u32 {
        match self {
            TimeUnit::S => 0,
            TimeUnit::Ms => 3,
            TimeUnit::Us => 6,
            TimeUnit::Ns => 9,
        }
    }

    /// Units a second.
    pub fn per_second(self) -> i64 {
        10i64.pow(self.digits())
    }

    /// A dateTime column's CF `units`.
    pub fn units(self) -> String {
        format!("{} since 1970-01-01T00:00:00", self.cf())
    }

    /// The unit a dateTime column's `units` names.
    pub fn of_units(units: &str) -> Option<TimeUnit> {
        [TimeUnit::S, TimeUnit::Ms, TimeUnit::Us, TimeUnit::Ns].into_iter().find(|u| u.units() == units)
    }
}

/// `-arrays` and its settings (the reference's `SequenceArrays.Options`).
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct ArrayOptions {
    /// Rows an outer length (a record signature) needs for a class of its own (`-arrays-min-rows`, 16).
    pub min_rows: u64,
    /// Leaves a sequence needs to pack (`-arrays-min`, 2).
    pub min_leaves: u64,
    /// Chunked and compressed, or raw (`-arrays-compress`).
    pub compress: bool,
    /// The unit of the dateTime columns (`-arrays-time-unit`).
    pub time_unit: TimeUnit,
    /// The sequences of the tensor and ragged classes held only there (`-arrays-only`, format v8).
    pub only: bool,
}

impl Default for ArrayOptions {
    fn default() -> Self {
        ArrayOptions { min_rows: 16, min_leaves: 2, compress: false, time_unit: TimeUnit::Us, only: false }
    }
}

impl ArrayOptions {
    /// Checks the settings: `-arrays-min-rows` and `-arrays-min` at least 1.
    pub fn check(&self) -> Result<()> {
        if self.min_rows < 1 || self.min_leaves < 1 {
            return Err(Error::invalid("-arrays-min-rows and -arrays-min must be at least 1"));
        }
        Ok(())
    }
}

/// A packable leaf datatype: its array type, its name in class names, and the XSD datatype it rebuilds.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub(crate) enum Leaf {
    Double,
    Float,
    Integer,
    Long,
    Int,
    Boolean,
}

impl Leaf {
    const ALL: [Leaf; 6] = [Leaf::Double, Leaf::Float, Leaf::Integer, Leaf::Long, Leaf::Int, Leaf::Boolean];

    pub(crate) fn element_type(self) -> ElementType {
        match self {
            Leaf::Double => ElementType::F64,
            Leaf::Float => ElementType::F32,
            Leaf::Integer | Leaf::Long => ElementType::I64,
            Leaf::Int => ElementType::I32,
            Leaf::Boolean => ElementType::Bool,
        }
    }

    pub(crate) fn tag(self) -> &'static str {
        match self {
            Leaf::Double => "f64",
            Leaf::Float => "f32",
            Leaf::Integer => "i64",
            Leaf::Long => "long",
            Leaf::Int => "i32",
            Leaf::Boolean => "bool",
        }
    }

    fn local(self) -> &'static str {
        match self {
            Leaf::Double => "double",
            Leaf::Float => "float",
            Leaf::Integer => "integer",
            Leaf::Long => "long",
            Leaf::Int => "int",
            Leaf::Boolean => "boolean",
        }
    }

    pub(crate) fn datatype(self) -> String {
        format!("{XSD}{}", self.local())
    }

    pub(crate) fn of(datatype: &str) -> Option<Leaf> {
        let local = datatype.strip_prefix(XSD)?;
        Leaf::ALL.into_iter().find(|l| l.local() == local)
    }

    pub(crate) fn of_tag(tag: &str) -> Option<Leaf> {
        Leaf::ALL.into_iter().find(|l| l.tag() == tag)
    }

    /// The term a packed value rebuilds: the term the dictionary holds, since
    /// only a leaf whose value rebuilds it packs.
    pub(crate) fn term(self, v: Num) -> Term {
        let lexical = match v {
            Num::F64(x) => crate::javafmt::xsd_double(x),
            Num::F32(x) => crate::javafmt::xsd_float(x),
            Num::I64(x) => x.to_string(),
            Num::Bool(b) => b.to_string(),
        };
        Term::Literal(Literal::typed(lexical, self.datatype()))
    }
}

/// A packed numeric leaf: an `xsd:int` is held as the 64-bit value Java holds it as.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum Num {
    F64(f64),
    F32(f32),
    I64(i64),
    Bool(bool),
}

/// Whether `s` is a canonical `xsd:integer` lexical form, `-?(0|[1-9][0-9]*)`.
fn canonical_integer(s: &str) -> bool {
    let digits = s.strip_prefix('-').unwrap_or(s);
    !digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit()) && (digits == "0" || !digits.starts_with('0'))
}

/// The value a packable literal leaf packs to; `None` when it does not pack losslessly.
pub(crate) fn packed_value(l: &Literal, leaf: Leaf) -> Option<Num> {
    let lex = l.lexical();
    let fits = |name: &str| number::parse_integer_of(name, lex).and_then(|v| i64::try_from(v).ok());
    match leaf {
        Leaf::Double => number::parse_double(lex).map(Num::F64),
        Leaf::Float => number::parse_float(lex).map(Num::F32),
        Leaf::Long => fits("long").map(Num::I64),
        Leaf::Int => fits("int").map(Num::I64),
        Leaf::Integer => canonical_integer(lex).then(|| lex.parse().ok()).flatten().map(Num::I64),
        Leaf::Boolean => match lex {
            "true" => Some(Num::Bool(true)),
            "false" => Some(Num::Bool(false)),
            _ => None,
        },
    }
}

/// One sequence that packs as numbers: its object id, leaf, outer length,
/// inner shape, and leaves, row-major, `None` at a slot.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct NumRow {
    pub object_id: u64,
    pub leaf: Leaf,
    pub length: usize,
    pub inner: Vec<u64>,
    pub leaves: Vec<Option<Num>>,
}

/// The rectangular shape of an element (empty for a leaf or a slot); `None` when a level is ragged.
fn shape_of(e: Option<&Term>) -> Option<Vec<u64>> {
    match e {
        Some(Term::Sequence(elements)) => seq_shape(elements),
        _ => Some(Vec::new()),
    }
}

/// The rectangular shape of a sequence; `None` when a level below the outermost is ragged.
fn seq_shape(elements: &[Option<Term>]) -> Option<Vec<u64>> {
    let mut inner: Option<Vec<u64>> = None;
    for x in elements {
        let s = shape_of(x.as_ref())?;
        match &inner {
            None => inner = Some(s),
            Some(i) if *i != s => return None,
            _ => {}
        }
    }
    let mut out = vec![elements.len() as u64];
    out.extend(inner.unwrap_or_default());
    Some(out)
}

fn flatten(e: Option<&Term>, leaves: &mut Vec<Option<Num>>, leaf: &mut Option<Leaf>) -> bool {
    match e {
        None => {
            leaves.push(None);
            true
        }
        Some(Term::Sequence(elements)) => elements.iter().all(|x| flatten(x.as_ref(), leaves, leaf)),
        Some(Term::Literal(l)) => {
            let Some(this) = Leaf::of(l.datatype()) else { return false };
            if leaf.is_some_and(|known| known != this) {
                return false;
            }
            let Some(v) = packed_value(l, this) else { return false };
            *leaf = Some(this);
            leaves.push(Some(v));
            true
        }
        Some(_) => false,
    }
}

/// A sequence as a numeric row; `None` when it does not pack: a ragged level,
/// a slot where a row belongs, leaves of more than one datatype, an unpackable
/// leaf, no typed leaf, or fewer than `min_leaves` leaves.
pub(crate) fn probe(object_id: u64, seq: &[Option<Term>], min_leaves: u64) -> Option<NumRow> {
    let shape = seq_shape(seq)?;
    let count = shape.iter().try_fold(1u64, |n, &d| n.checked_mul(d))?;
    if count < min_leaves || count > i32::MAX as u64 - 8 {
        return None;
    }
    let mut leaves = Vec::with_capacity(count as usize);
    let mut leaf = None;
    if !seq.iter().all(|x| flatten(x.as_ref(), &mut leaves, &mut leaf)) {
        return None;
    }
    Some(NumRow { object_id, leaf: leaf?, length: shape[0] as usize, inner: shape[1..].to_vec(), leaves })
}

/// Whether a quad's object `seq` packs into a tensor or ragged class at
/// `min_leaves`: what `-arrays-only` stores only there.
pub(crate) fn packs_as_numbers(seq: &[Option<Term>], min_leaves: u64) -> bool {
    probe(0, seq, min_leaves).is_some()
}

/// A row as a class holds it: numeric, or a record's.
#[derive(Clone, Debug)]
pub(crate) enum AnyRow {
    Num(NumRow),
    Rec(RecRow),
}

impl AnyRow {
    fn object_id(&self) -> u64 {
        match self {
            AnyRow::Num(r) => r.object_id,
            AnyRow::Rec(r) => r.object_id,
        }
    }

    fn shift_object_id(&mut self, by: u64) {
        match self {
            AnyRow::Num(r) => r.object_id += by,
            AnyRow::Rec(r) => r.object_id += by,
        }
    }
}

/// A top-level sequence as the row it packs as: numeric when a tensor or
/// ragged class can take it, else a record row, else `None`.
pub(crate) fn probe_any(object_id: u64, seq: &[Option<Term>], options: &ArrayOptions) -> Option<AnyRow> {
    probe(object_id, seq, options.min_leaves)
        .map(AnyRow::Num)
        .or_else(|| record::probe(object_id, seq, options.time_unit, options.min_leaves).map(AnyRow::Rec))
}

/// What a class is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ClassKind {
    Tensor,
    Ragged,
    Record,
}

/// One class as it is written.
#[derive(Clone, Debug)]
pub(crate) struct ClassDef {
    pub name: String,
    pub kind: ClassKind,
    pub leaf: Option<Leaf>,
    pub length: usize,
    pub inner: Vec<u64>,
    pub signature: String,
    pub list: bool,
    pub columns: Vec<Column>,
    pub rows: u64,
    pub items: u64,
    pub slot: bool,
    pub column_slot: Vec<bool>,
    /// Each `lang` column's tags in code order.
    pub tags: Vec<Option<Vec<String>>>,
}

/// What a bucket's rows share.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
enum BucketKey {
    Num(Leaf, Vec<u64>, usize),
    Rec(String),
}

/// One bucket: what its rows share and what they hold.
struct Bucket {
    key: BucketKey,
    list: bool,
    columns: Vec<Column>,
    width: usize,
    rows: u64,
    items: u64,
    slot: bool,
    column_slot: Vec<bool>,
    tags: Vec<Option<std::collections::BTreeSet<String>>>,
}

/// At most this many language tags in one `lang` column: its codes are uint16.
const MAX_LANGS: usize = 1 << 16;

/// The one classification every engine runs: rows fall into buckets, which
/// count their rows, items, slots and tags; [`Classifier::decide`] then makes
/// the classes from the counts alone.
#[derive(Default)]
pub(crate) struct Classifier {
    by_key: HashMap<BucketKey, usize>,
    buckets: Vec<Bucket>,
}

impl Classifier {
    /// The bucket of a row, counted.
    pub(crate) fn add(&mut self, row: &AnyRow) -> usize {
        let key = match row {
            AnyRow::Num(r) => BucketKey::Num(r.leaf, r.inner.clone(), r.length),
            AnyRow::Rec(r) => BucketKey::Rec(r.signature.clone()),
        };
        let id = *self.by_key.entry(key.clone()).or_insert_with(|| {
            let (list, columns) = match row {
                AnyRow::Num(_) => (false, Vec::new()),
                AnyRow::Rec(r) => (r.list, record::columns(&r.item)),
            };
            let width = record::item_width(&columns);
            let tags = columns.iter().map(|c| (c.leaf.kind == record::Kind::Lang).then(Default::default)).collect();
            self.buckets.push(Bucket {
                key,
                list,
                column_slot: vec![false; columns.len()],
                columns,
                width,
                rows: 0,
                items: 0,
                slot: false,
                tags,
            });
            self.buckets.len() - 1
        });
        let b = &mut self.buckets[id];
        b.rows += 1;
        match row {
            AnyRow::Num(r) => {
                b.items += r.length as u64;
                b.slot |= r.leaves.iter().any(Option::is_none);
            }
            AnyRow::Rec(r) => {
                b.items += r.items as u64;
                for (ci, col) in b.columns.iter().enumerate() {
                    for j in 0..r.items {
                        for w in 0..col.width {
                            match &r.leaves[j * b.width + col.offset + w] {
                                None => b.column_slot[ci] = true,
                                Some(RVal::Lang(_, tag)) => {
                                    if let Some(tags) = &mut b.tags[ci] {
                                        if tags.len() <= MAX_LANGS {
                                            tags.insert(tag.clone());
                                        }
                                    }
                                }
                                Some(_) => {}
                            }
                        }
                    }
                }
            }
        }
        id
    }

    /// The classes, in class-number order, and each bucket's class number (0: none).
    pub(crate) fn decide(&self, min_rows: u64) -> (Vec<ClassDef>, Vec<u64>) {
        let utf16 = |a: &String, b: &String| a.encode_utf16().cmp(b.encode_utf16());
        let mut numeric: BTreeMap<(Leaf, Vec<u64>), Vec<usize>> = BTreeMap::new();
        let mut signatures: Vec<(String, usize)> = Vec::new();
        for (i, b) in self.buckets.iter().enumerate() {
            match &b.key {
                BucketKey::Num(leaf, inner, _) => numeric.entry((*leaf, inner.clone())).or_default().push(i),
                BucketKey::Rec(s) => signatures.push((s.clone(), i)),
            }
        }
        let dims = |length: Option<usize>, inner: &[u64]| {
            length.map(|l| l as u64).into_iter().chain(inner.iter().copied()).map(|d| d.to_string()).collect::<Vec<_>>().join("x")
        };
        let mut named: Vec<(ClassDef, Vec<usize>)> = Vec::new();
        for ((leaf, inner), mut ids) in numeric {
            let length = |i: usize| match &self.buckets[i].key {
                BucketKey::Num(_, _, l) => *l,
                _ => unreachable!("numeric"),
            };
            ids.sort_by_key(|&i| length(i));
            let mut ragged = Vec::new();
            for i in ids {
                let b = &self.buckets[i];
                if b.rows >= min_rows {
                    let def = ClassDef {
                        name: format!("{}_{}", leaf.tag(), dims(Some(length(i)), &inner)),
                        kind: ClassKind::Tensor,
                        leaf: Some(leaf),
                        length: length(i),
                        inner: inner.clone(),
                        signature: String::new(),
                        list: false,
                        columns: Vec::new(),
                        rows: b.rows,
                        items: b.items,
                        slot: b.slot,
                        column_slot: Vec::new(),
                        tags: Vec::new(),
                    };
                    named.push((def, vec![i]));
                } else {
                    ragged.push(i);
                }
            }
            if !ragged.is_empty() {
                let name = if inner.is_empty() { format!("{}_r", leaf.tag()) } else { format!("{}_r_{}", leaf.tag(), dims(None, &inner)) };
                let def = ClassDef {
                    name,
                    kind: ClassKind::Ragged,
                    leaf: Some(leaf),
                    length: 0,
                    inner: inner.clone(),
                    signature: String::new(),
                    list: false,
                    columns: Vec::new(),
                    rows: ragged.iter().map(|&i| self.buckets[i].rows).sum(),
                    items: ragged.iter().map(|&i| self.buckets[i].items).sum(),
                    slot: ragged.iter().any(|&i| self.buckets[i].slot),
                    column_slot: Vec::new(),
                    tags: Vec::new(),
                };
                named.push((def, ragged));
            }
        }
        named.sort_by(|a, b| utf16(&a.0.name, &b.0.name));
        signatures.sort_by(|a, b| utf16(&a.0, &b.0));
        let mut records = 0;
        for (signature, i) in signatures {
            let b = &self.buckets[i];
            if b.rows < min_rows || b.tags.iter().flatten().any(|t| t.len() > MAX_LANGS) {
                continue; // too few rows, or more tags than uint16 codes: canonical only
            }
            records += 1;
            let tags = b
                .tags
                .iter()
                .map(|t| {
                    t.as_ref().map(|t| {
                        let mut v: Vec<String> = t.iter().cloned().collect();
                        v.sort_by(utf16);
                        v
                    })
                })
                .collect();
            let def = ClassDef {
                name: format!("rec_{records}"),
                kind: ClassKind::Record,
                leaf: None,
                length: 0,
                inner: Vec::new(),
                signature,
                list: b.list,
                columns: b.columns.clone(),
                rows: b.rows,
                items: b.items,
                slot: false,
                column_slot: b.column_slot.clone(),
                tags,
            };
            named.push((def, vec![i]));
        }
        let mut class_of_bucket = vec![0u64; self.buckets.len()];
        for (c, (_, ids)) in named.iter().enumerate() {
            for &i in ids {
                class_of_bucket[i] = c as u64 + 1;
            }
        }
        (named.into_iter().map(|(d, _)| d).collect(), class_of_bucket)
    }
}

/// The classification of a sequence suffix met one sequence at a time, in id
/// order, as an engine that streams its sequences meets them: each row is
/// probed as it comes, and the classes are decided at the end, when the
/// object id of the first sequence is known.
pub(crate) struct ArraysBuilder<'o> {
    options: &'o ArrayOptions,
    count: usize,
    /// The rows that pack, by sequence ordinal, each with whether it is held
    /// back (see [`ArraysBuilder::push`]).
    rows: Vec<(AnyRow, bool)>,
}

impl<'o> ArraysBuilder<'o> {
    /// An empty classification.
    pub(crate) fn new(options: &'o ArrayOptions) -> Self {
        ArraysBuilder { options, count: 0, rows: Vec::new() }
    }

    /// The next sequence of the suffix: its elements, whether it is a quad's
    /// object (top-level), and whether it is held back - a top-level one that
    /// `-arrays-only` would hold only in the arrays but a canonically stored
    /// sequence holds, which no class takes when some sequence is held there
    /// (SPEC §7.6e).
    pub(crate) fn push(&mut self, top: bool, held_back: bool, seq: &[Option<Term>]) {
        let k = self.count as u64;
        self.count += 1;
        if top {
            if let Some(row) = probe_any(k, seq, self.options) {
                self.rows.push((row, held_back));
            }
        }
    }

    /// How many sequences were met.
    pub(crate) fn len(&self) -> usize {
        self.count
    }

    /// The arrays of a suffix whose first sequence has the object id
    /// `first_object_id`, the held-back rows left out when `drop_held_back`.
    pub(crate) fn finish(self, first_object_id: u64, drop_held_back: bool) -> SequenceArrays {
        let mut classifier = Classifier::default();
        let rows: Vec<(usize, AnyRow)> = self
            .rows
            .into_iter()
            .filter(|(_, held_back)| !(drop_held_back && *held_back))
            .map(|(mut row, _)| {
                row.shift_object_id(first_object_id);
                (classifier.add(&row), row)
            })
            .collect();
        let (classes, class_of_bucket) = classifier.decide(self.options.min_rows);
        let mut rows_of_class = vec![Vec::new(); classes.len()];
        let mut class_of_sequence = vec![0u64; self.count];
        for (bucket, row) in rows {
            let c = class_of_bucket[bucket];
            if c > 0 {
                class_of_sequence[(row.object_id() - first_object_id) as usize] = c;
                rows_of_class[c as usize - 1].push(row);
            }
        }
        SequenceArrays { classes, rows_of_class, class_of_sequence, unit: self.options.time_unit, shared: None }
    }
}

/// The arrays of a store's sequences: the classes, their rows in id order,
/// and each sequence row's class (`sequenceArrays`).
pub struct SequenceArrays {
    pub(crate) classes: Vec<ClassDef>,
    rows_of_class: Vec<Vec<AnyRow>>,
    class_of_sequence: Vec<u64>,
    unit: TimeUnit,
    /// `-arrays-only`: per class, whether a leaf or inner sequence of a row has a dictionary row.
    shared: Option<Vec<bool>>,
}

impl SequenceArrays {
    /// Classifies a store's sequence suffix, in id order: each sequence's
    /// elements and whether it is a top-level sequence (the object of a quad
    /// that no canonically stored sequence holds back). Sequence `k` has the
    /// object id `first_object_id + k`.
    pub(crate) fn classify<'a>(
        sequences: impl Iterator<Item = (bool, &'a [Option<Term>])>,
        first_object_id: u64,
        options: &ArrayOptions,
    ) -> SequenceArrays {
        let mut builder = ArraysBuilder::new(options);
        for (top, seq) in sequences {
            builder.push(top, false, seq);
        }
        builder.finish(first_object_id, false)
    }

    /// The arrays of an open store's sequences, as a writer with `options`
    /// classifies them (format v7: every sequence that is a quad's object is
    /// top-level).
    pub fn of_store(bg: &crate::store::BeakGraph, options: &ArrayOptions) -> Result<SequenceArrays> {
        options.check()?;
        let d = bg.dictionary();
        let (first, n) = (d.first_sequence_id(), d.num_sequences());
        let mut objects = std::collections::HashSet::new();
        for id in bg.object_ids() {
            let id = id?;
            if id >= first {
                objects.insert(id);
            }
        }
        let terms = (first..first + n).map(|id| d.object(id)).collect::<Result<Vec<Term>>>()?;
        let sequences = terms.iter().enumerate().map(|(k, t)| {
            let elements: &[Option<Term>] = match t {
                Term::Sequence(e) => e,
                _ => &[],
            };
            (objects.contains(&(first + k as u64)), elements)
        });
        Ok(Self::classify(sequences, first, options))
    }

    /// Writes the arrays alone into a new store at `dest`, in the container its
    /// name says: `.BG` holding `arrays` and nothing else.
    pub fn write_alone(&self, dest: &std::path::Path, compress: bool) -> Result<()> {
        let mut w = StoreWriter::create(dest)?;
        w.group(".BG")?;
        self.write(&mut w, ".BG", compress)?;
        w.commit()
    }

    /// Whether any sequence packed: without one, a store has neither `/.BG/arrays` nor `sequenceArrays`.
    pub fn is_empty(&self) -> bool {
        self.classes.is_empty()
    }

    /// Each sequence row's class number, 0 when it did not pack.
    pub fn classes(&self) -> &[u64] {
        &self.class_of_sequence
    }

    /// Whether the tensor or ragged class of sequence `k` holds it.
    pub(crate) fn numeric_class_holds(&self, k: usize) -> bool {
        match self.class_of_sequence.get(k) {
            Some(&c) if c > 0 => self.classes[c as usize - 1].kind != ClassKind::Record,
            _ => false,
        }
    }

    /// `-arrays-only` (format v8): marks each tensor and ragged class one of
    /// whose rows has a leaf or inner sequence with a dictionary row
    /// (`shares`, by the row's object id).
    pub(crate) fn mark_shared(&mut self, shares: impl Fn(u64) -> bool) {
        let shared = self
            .classes
            .iter()
            .zip(&self.rows_of_class)
            .map(|(c, rows)| c.kind != ClassKind::Record && rows.iter().any(|r| shares(r.object_id())))
            .collect();
        self.shared = Some(shared);
    }

    /// Writes `.BG/arrays` under `bg`: a group per class, in class-number order.
    pub(crate) fn write(&self, w: &mut StoreWriter, bg: &str, compress: bool) -> Result<()> {
        if self.is_empty() {
            return Ok(());
        }
        let arrays = format!("{bg}/{ARRAYS}");
        w.group(&arrays)?;
        for (c, class) in self.classes.iter().enumerate() {
            let shared = self.shared.as_ref().map(|s| s[c]);
            write_class(w, &format!("{arrays}/{}", class.name), class, &self.rows_of_class[c], compress, self.unit, shared)?;
        }
        Ok(())
    }
}

/// `"768"`, `"2x3"`: a row's dimensions; `None` leaves the outer one out.
fn dims_text(length: Option<usize>, inner: &[u64]) -> String {
    length.map(|l| l as u64).into_iter().chain(inner.iter().copied()).map(|d| d.to_string()).collect::<Vec<_>>().join("x")
}

/// `first`, then `d1`, `d2`, …: the dimension names of an array of `rank`.
fn dim_names(first: &str, rank: usize) -> Vec<String> {
    std::iter::once(first.to_owned()).chain((1..rank).map(|i| format!("d{i}"))).collect()
}

/// The dimension names a writer gives the array `name` of `group`, a class of
/// `/.BG/arrays`: for a container that keeps none (HDF5), what a copy into Zarr writes.
pub fn dimension_names(group: &Group, name: &str, rank: usize) -> Option<Vec<String>> {
    if !group.path().starts_with("/.BG/arrays/") {
        return None;
    }
    let first = match (name, group.str_attr("kind")?) {
        ("starts", _) => "bound",
        ("seq", _) => "seq",
        (_, "tensor") => "seq",
        (_, "ragged") => "item",
        (_, "record") if group.str_attr("signature").is_some_and(|s| s.starts_with("list(")) => "item",
        (_, "record") => "seq",
        _ => return None,
    };
    Some(dim_names(first, rank))
}

/// Writes one array of a class in one pass over its rows, a piece of
/// elements at a time, each piece a fresh array (so an element no row fills,
/// a slot, is 0, false or `""`), as the reference's writers pass them.
#[allow(clippy::too_many_arguments)]
fn pass(
    w: &mut StoreWriter,
    path: &str,
    ty: ElementType,
    shape: Vec<u64>,
    dims: Vec<String>,
    attrs: Vec<(String, AttrValue)>,
    compress: bool,
    rows: &[AnyRow],
    elements: &dyn Fn(usize, &AnyRow) -> usize,
    fill: &mut dyn FnMut(usize, &AnyRow, &mut TypedValues, usize),
) -> Result<()> {
    let capacity = PIECE_ELEMENTS.min(shape.iter().product::<u64>().max(1)) as usize;
    let mut tw = w.typed_array(path, TypedSpec { ty, shape, dims: Some(dims), attrs, compress })?;
    let (mut piece, mut size, mut used): (Option<TypedValues>, usize, usize) = (None, 0, 0);
    for (i, row) in rows.iter().enumerate() {
        let n = elements(i, row);
        if piece.is_some() && used + n > size {
            let p = piece.take().expect("a piece");
            tw.append(&if used == size { p } else { p.slice(0, used) })?;
        }
        if piece.is_none() {
            size = capacity.max(n);
            piece = Some(TypedValues::zeros(ty, size));
            used = 0;
        }
        fill(i, row, piece.as_mut().expect("a piece"), used);
        used += n;
    }
    if let Some(p) = piece {
        tw.append(&if used == size { p } else { p.slice(0, used) })?;
    }
    tw.finish()
}

/// Puts a numeric leaf's value at `at` of `piece`.
fn set_num(piece: &mut TypedValues, at: usize, v: Num) {
    match (piece, v) {
        (TypedValues::F64(p), Num::F64(x)) => p[at] = x,
        (TypedValues::F32(p), Num::F32(x)) => p[at] = x,
        (TypedValues::I64(p), Num::I64(x)) => p[at] = x,
        (TypedValues::I32(p), Num::I64(x)) => p[at] = x as i32,
        (TypedValues::Bool(p), Num::Bool(x)) => p[at] = x,
        _ => unreachable!("a leaf of the class's type"),
    }
}

/// `starts`, int64 `[rows + 1]`: 0, then where each row's items end.
fn starts(w: &mut StoreWriter, path: &str, rows: &[AnyRow], compress: bool, items: &dyn Fn(&AnyRow) -> usize) -> Result<()> {
    let mut end = 0i64;
    pass(
        w,
        path,
        ElementType::I64,
        vec![rows.len() as u64 + 1],
        vec!["bound".into()],
        Vec::new(),
        compress,
        rows,
        &|i, _| if i == 0 { 2 } else { 1 },
        &mut |i, row, piece, mut at| {
            let TypedValues::I64(p) = piece else { unreachable!("int64") };
            if i == 0 {
                p[at] = 0;
                at += 1;
            }
            end += items(row) as i64;
            p[at] = end;
        },
    )
}

/// `seq`, int64 `[rows]`: each row's sequence object id.
fn seq(w: &mut StoreWriter, path: &str, rows: &[AnyRow], compress: bool) -> Result<()> {
    pass(
        w,
        path,
        ElementType::I64,
        vec![rows.len() as u64],
        vec!["seq".into()],
        Vec::new(),
        compress,
        rows,
        &|_, _| 1,
        &mut |_, row, piece, at| {
            let TypedValues::I64(p) = piece else { unreachable!("int64") };
            p[at] = row.object_id() as i64;
        },
    )
}

fn num_leaves(row: &AnyRow) -> &[Option<Num>] {
    match row {
        AnyRow::Num(r) => &r.leaves,
        AnyRow::Rec(_) => unreachable!("a numeric row"),
    }
}

fn rec_row(row: &AnyRow) -> &RecRow {
    match row {
        AnyRow::Rec(r) => r,
        AnyRow::Num(_) => unreachable!("a record row"),
    }
}

/// Writes the class `c` at `path` from its rows, an array at a time.
fn write_class(
    w: &mut StoreWriter,
    path: &str,
    c: &ClassDef,
    rows: &[AnyRow],
    compress: bool,
    unit: TimeUnit,
    shared: Option<bool>,
) -> Result<()> {
    w.group(path)?;
    if c.kind == ClassKind::Record {
        return write_record_class(w, path, c, rows, compress, unit);
    }
    let tensor = c.kind == ClassKind::Tensor;
    let leaf = c.leaf.expect("a numeric class");
    w.attr(path, "kind", if tensor { "tensor" } else { "ragged" })?;
    w.attr(path, "datatype", leaf.datatype().as_str())?;
    w.attr(path, "shape", if tensor { dims_text(Some(c.length), &c.inner) } else { dims_text(None, &c.inner) }.as_str())?;
    if let Some(s) = shared {
        w.attr(path, "shared", s as i64)?;
    }
    let (shape, dims) = if tensor {
        let shape: Vec<u64> = [c.rows, c.length as u64].into_iter().chain(c.inner.iter().copied()).collect();
        let dims = dim_names("seq", shape.len());
        (shape, dims)
    } else {
        let shape: Vec<u64> = std::iter::once(c.items).chain(c.inner.iter().copied()).collect();
        let dims = dim_names("item", shape.len());
        (shape, dims)
    };
    let leaves = num_leaves;
    let ty = leaf.element_type();
    pass(
        w,
        &format!("{path}/values"),
        ty,
        shape.clone(),
        dims.clone(),
        Vec::new(),
        compress,
        rows,
        &|_, r| leaves(r).len(),
        &mut |_, r, piece, at| {
            for (i, v) in leaves(r).iter().enumerate() {
                if let Some(v) = v {
                    set_num(piece, at + i, *v);
                }
            }
        },
    )?;
    if !tensor {
        starts(w, &format!("{path}/starts"), rows, compress, &|r| match r {
            AnyRow::Num(r) => r.length,
            AnyRow::Rec(_) => unreachable!("a numeric row"),
        })?;
    }
    if c.slot {
        pass(
            w,
            &format!("{path}/mask"),
            ElementType::Bool,
            shape,
            dims,
            Vec::new(),
            compress,
            rows,
            &|_, r| leaves(r).len(),
            &mut |_, r, piece, at| {
                let TypedValues::Bool(p) = piece else { unreachable!("bool") };
                for (i, v) in leaves(r).iter().enumerate() {
                    p[at + i] = v.is_none();
                }
            },
        )?;
    }
    seq(w, &format!("{path}/seq"), rows, compress)
}

/// A record column's attributes: its leaf's spelling, its datatype, and CF metadata for dates.
fn column_attrs(col: &Column, unit: TimeUnit, tags: Option<&Vec<String>>) -> Vec<(String, AttrValue)> {
    use record::Kind;
    let mut a: Vec<(String, AttrValue)> = vec![("kind".into(), AttrValue::Str(col.leaf.spelling()))];
    if let Some(d) = col.leaf.datatype() {
        a.push(("datatype".into(), AttrValue::Str(d)));
    }
    match col.leaf.kind {
        Kind::DateTime => {
            a.push(("units".into(), AttrValue::Str(unit.units())));
            a.push(("calendar".into(), AttrValue::Str("proleptic_gregorian".into())));
            if !col.leaf.zone.is_empty() {
                a.push(("timezone".into(), AttrValue::Str(col.leaf.zone.clone())));
            }
        }
        Kind::Date => {
            a.push(("units".into(), AttrValue::Str("days since 1970-01-01".into())));
            a.push(("calendar".into(), AttrValue::Str("proleptic_gregorian".into())));
        }
        Kind::Lang => a.push(("langs".into(), AttrValue::Str(tags.map(|t| t.join(" ")).unwrap_or_default()))),
        _ => {}
    }
    a
}

/// Writes a record class: `starts` (a list class), then per column its
/// values, its `_lang` codes and its `_mask`, then `seq`.
fn write_record_class(w: &mut StoreWriter, path: &str, c: &ClassDef, rows: &[AnyRow], compress: bool, unit: TimeUnit) -> Result<()> {
    w.attr(path, "kind", "record")?;
    w.attr(path, "signature", c.signature.as_str())?;
    let rec = rec_row;
    if c.list {
        starts(w, &format!("{path}/starts"), rows, compress, &|r| rec(r).items)?;
    }
    let width = record::item_width(&c.columns);
    let length = if c.list { c.items } else { c.rows };
    for (ci, col) in c.columns.iter().enumerate() {
        let shape: Vec<u64> = std::iter::once(length).chain(col.dims.iter().copied()).collect();
        let dims = dim_names(if c.list { "item" } else { "seq" }, shape.len());
        let ty = col.leaf.column_type();
        let tags = c.tags[ci].as_ref();
        let count = |_: usize, r: &AnyRow| rec(r).items * col.width;
        // The leaves of one row in this column, item by item.
        let each = |r: &AnyRow, f: &mut dyn FnMut(usize, &Option<RVal>)| {
            let r = rec(r);
            let mut k = 0;
            for j in 0..r.items {
                for wi in 0..col.width {
                    f(k, &r.leaves[j * width + col.offset + wi]);
                    k += 1;
                }
            }
        };
        let attrs = column_attrs(col, unit, tags);
        pass(
            w,
            &format!("{path}/{}", col.name),
            ty,
            shape.clone(),
            dims.clone(),
            attrs,
            compress,
            rows,
            &count,
            &mut |_, r, piece, at| {
                each(r, &mut |k, v| match (v, &mut *piece) {
                    (None, _) => {}
                    (Some(RVal::Num(n)), p) => set_num(p, at + k, *n),
                    (Some(RVal::Str(s)), TypedValues::Str(p)) => p[at + k] = s.clone(),
                    (Some(RVal::Lang(lex, _)), TypedValues::Str(p)) => p[at + k] = lex.clone(),
                    (Some(RVal::Count(n)), TypedValues::I64(p)) => p[at + k] = *n,
                    (Some(RVal::Count(n)), TypedValues::I32(p)) => p[at + k] = *n as i32,
                    _ => unreachable!("a leaf of the column's type"),
                });
            },
        )?;
        if let Some(tags) = tags {
            pass(
                w,
                &format!("{path}/{}_lang", col.name),
                ElementType::U16,
                shape.clone(),
                dims.clone(),
                Vec::new(),
                compress,
                rows,
                &count,
                &mut |_, r, piece, at| {
                    let TypedValues::U16(p) = piece else { unreachable!("uint16") };
                    each(r, &mut |k, v| {
                        if let Some(RVal::Lang(_, tag)) = v {
                            p[at + k] = tags.binary_search_by(|t| t.encode_utf16().cmp(tag.encode_utf16())).unwrap_or(0) as u16;
                        }
                    });
                },
            )?;
        }
        if c.column_slot[ci] {
            pass(
                w,
                &format!("{path}/{}_mask", col.name),
                ElementType::Bool,
                shape,
                dims,
                Vec::new(),
                compress,
                rows,
                &count,
                &mut |_, r, piece, at| {
                    let TypedValues::Bool(p) = piece else { unreachable!("bool") };
                    each(r, &mut |k, v| {
                        if v.is_none() {
                            p[at + k] = true;
                        }
                    });
                },
            )?;
        }
    }
    seq(w, &format!("{path}/seq"), rows, compress)
}

/// The class numbers of the groups of `/.BG/arrays`, by name: the tensor and
/// ragged classes in name order, then `rec_<n>` by number.
pub(crate) fn class_order(names: impl Iterator<Item = String>) -> Vec<String> {
    let rec = |n: &str| -> Option<u64> {
        let d = n.strip_prefix("rec_")?;
        (!d.is_empty() && d.len() <= 10 && !d.starts_with('0') && d.bytes().all(|b| b.is_ascii_digit())).then(|| d.parse().ok()).flatten()
    };
    let mut out: Vec<String> = names.collect();
    out.sort_by(|a, b| match (rec(a), rec(b)) {
        (Some(x), Some(y)) => x.cmp(&y),
        (Some(_), None) => std::cmp::Ordering::Greater,
        (None, Some(_)) => std::cmp::Ordering::Less,
        (None, None) => a.encode_utf16().cmp(b.encode_utf16()),
    });
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn int(v: i64) -> Option<Term> {
        Some(Term::Literal(Literal::typed(v.to_string(), format!("{XSD}integer"))))
    }

    #[test]
    fn numeric_sequences_pack_as_the_reference_packs_them() {
        let row = |e: Vec<Option<Term>>| probe(9, &e, 2);
        let r = row(vec![int(1), None, int(3)]).unwrap();
        assert_eq!((r.leaf, r.length, r.inner.clone()), (Leaf::Integer, 3, vec![]));
        assert_eq!(r.leaves[1], None);
        let m = row(vec![Some(Term::Sequence(vec![int(1), int(2)])), Some(Term::Sequence(vec![int(3), int(4)]))]).unwrap();
        assert_eq!((m.length, m.inner), (2, vec![2]));
        assert!(row(vec![int(5)]).is_none(), "one leaf");
        assert!(row(vec![Some(Term::Sequence(vec![int(1), int(2)])), None]).is_none(), "a slot where a row belongs");
        assert!(row(vec![Some(Term::Sequence(vec![int(1), int(2)])), Some(Term::Sequence(vec![int(3)]))]).is_none(), "ragged");
        assert!(row(vec![None, None]).is_none(), "no typed leaf");
        let lexical = Some(Term::Literal(Literal::typed("05", format!("{XSD}integer"))));
        assert!(row(vec![lexical, int(6)]).is_none(), "not canonical");
        assert!(row(vec![]).is_none());
    }

    #[test]
    fn classes_are_numbered_as_the_reference_numbers_them() {
        assert_eq!(
            class_order(["rec_10", "i64_7", "rec_2", "f64_r_2", "bool_r"].into_iter().map(String::from)),
            ["bool_r", "f64_r_2", "i64_7", "rec_2", "rec_10"]
        );
    }
}
