//! Reading `/.BG/arrays` (SPEC §7.6c, §7.6e; the reference's
//! `PackedSequences` and the `-verify -deep` checks of `SequenceArrays` and
//! `RecordArrays`).
//!
//! A sequence that a tensor or ragged class holds reads its elements from the
//! class's `values` and `mask`: the terms are those the dictionary gives,
//! since a leaf packs only when its value rebuilds it. In a format-8 store
//! (`-arrays-only`) that is the only copy of the sequence. A record class is
//! read from its canonical elements. A class's arrays are opened on the first
//! read of one of its sequences.

use std::sync::OnceLock;

use super::record::{self, Kind, RVal};
use super::{Leaf, Num, TimeUnit, class_order, probe};
use crate::bits::IdSeq;
use crate::container::{ElementType, Group, TypedArray, TypedValues};
use crate::term::Term;
use crate::{Error, Result};

/// One tensor or ragged class, opened: its leaf, inner shape and arrays.
pub(crate) struct PackedClass {
    name: String,
    tensor: bool,
    leaf: Leaf,
    inner: Vec<u64>,
    per: u64,
    values: TypedArray,
    mask: Option<TypedArray>,
    starts: Option<TypedArray>,
    /// Each row's sequence object id, ascending.
    seq: Vec<i64>,
    /// Whether a leaf or inner sequence of a row may have a dictionary row
    /// (`shared`, SPEC §7.6e): true where the attribute is absent.
    shared: bool,
}

impl PackedClass {
    fn open(name: &str, g: &Group) -> Result<Option<PackedClass>> {
        let corrupt = |what: &str| Error::format(format!("Corrupt store: /.BG/arrays/{name} {what}"));
        let kind = g.str_attr("kind").unwrap_or("");
        if kind == "record" {
            return Ok(None);
        }
        let tensor = kind == "tensor";
        if !tensor && kind != "ragged" {
            return Err(corrupt(&format!("has kind '{kind}'")));
        }
        let leaf = g.str_attr("datatype").and_then(Leaf::of).ok_or_else(|| corrupt("has a datatype no class packs"))?;
        let typed = |n: &str| g.array(n).map(|a| a.typed().cloned()).transpose();
        let values = typed("values")?.ok_or_else(|| corrupt("lacks values"))?;
        let seq = typed("seq")?.ok_or_else(|| corrupt("lacks seq"))?;
        let starts = if tensor { None } else { Some(typed("starts")?.ok_or_else(|| corrupt("lacks starts"))?) };
        if values.element_type() != leaf.element_type() {
            return Err(corrupt(&format!("holds {:?} values for {}", values.element_type(), leaf.datatype())));
        }
        let skip = if tensor { 2 } else { 1 };
        if values.shape().len() < skip {
            return Err(corrupt("has values of too few dimensions"));
        }
        let inner = values.shape()[skip..].to_vec();
        // Every sequence a class holds has a leaf, so that no dimension is 0.
        let per = inner.iter().try_fold(1u64, |n, &d| n.checked_mul(d)).filter(|&per| per > 0);
        let per = per.filter(|_| !tensor || values.shape()[1] > 0).ok_or_else(|| corrupt("has values of a dimension of 0"))?;
        if seq.element_type() != ElementType::I64 {
            return Err(corrupt("has a seq that is not int64"));
        }
        if tensor && values.rows_len() != seq.rows_len() {
            return Err(corrupt(&format!("has {} rows of values and {} of seq", values.rows_len(), seq.rows_len())));
        }
        if let Some(starts) = &starts
            && (starts.element_type() != ElementType::I64 || starts.shape().len() != 1 || starts.rows_len() != seq.rows_len() + 1)
        {
            return Err(corrupt("has starts that are not int64, or not rows + 1 long"));
        }
        let mask = typed("mask")?;
        if mask.as_ref().is_some_and(|m| m.element_type() != ElementType::Bool || m.shape() != values.shape()) {
            return Err(corrupt("has a mask that is not bool, or not of the shape of its values"));
        }
        let TypedValues::I64(seq) = seq.values()? else { return Err(corrupt("has a seq that is not int64")) };
        Ok(Some(PackedClass {
            name: name.to_owned(),
            tensor,
            leaf,
            per,
            inner,
            values,
            mask,
            starts,
            seq,
            shared: !g.has_attr("shared") || g.int_attr("shared")? != 0,
        }))
    }

    /// The row of the sequence with object id `id`.
    fn row_of(&self, id: u64) -> Result<usize> {
        self.seq.binary_search(&(id as i64)).map_err(|_| {
            Error::format(format!(
                "Corrupt store: sequenceArrays puts sequence {id} in /.BG/arrays/{}, whose seq does not hold it",
                self.name
            ))
        })
    }

    /// The first item of row `r` and its outer length.
    fn extent(&self, r: usize) -> Result<(u64, u64)> {
        if self.tensor {
            return Ok((r as u64, self.values.shape()[1]));
        }
        let TypedValues::I64(s) = self.starts.as_ref().expect("ragged").rows(r as u64, 2)? else { unreachable!("int64") };
        if s[0] < 0 || s[1] < s[0] {
            return Err(Error::format(format!("Corrupt store: /.BG/arrays/{} starts descends at row {r}", self.name)));
        }
        Ok((s[0] as u64, (s[1] - s[0]) as u64))
    }

    /// The sequence with object id `id`, read from the class.
    fn sequence(&self, id: u64) -> Result<Term> {
        let r = self.row_of(id)?;
        let (first, length) = self.extent(r)?;
        let (from, count) = if self.tensor { (first, 1) } else { (first, length) };
        let values = self.values.rows(from, count)?;
        let mask = match &self.mask {
            Some(m) => match m.rows(from, count)? {
                TypedValues::Bool(b) => Some(b),
                _ => return Err(Error::format(format!("Corrupt store: /.BG/arrays/{}/mask is not bool", self.name))),
            },
            None => None,
        };
        if values.len() as u64 != length * self.per {
            return Err(Error::format(format!(
                "Corrupt store: /.BG/arrays/{} row {r} holds {} values for sequence {id} of {length} elements",
                self.name,
                values.len()
            )));
        }
        let leaf = |i: usize| -> Option<Term> {
            if mask.as_ref().is_some_and(|m| m[i]) {
                return None;
            }
            let v = match &values {
                TypedValues::F64(v) => Num::F64(v[i]),
                TypedValues::F32(v) => Num::F32(v[i]),
                TypedValues::I64(v) => Num::I64(v[i]),
                TypedValues::I32(v) => Num::I64(v[i] as i64),
                TypedValues::Bool(v) => Num::Bool(v[i]),
                _ => unreachable!("a numeric class"),
            };
            Some(self.leaf.term(v))
        };
        let mut shape = vec![length];
        shape.extend_from_slice(&self.inner);
        Ok(nest(&shape, &mut 0, &leaf))
    }
}

/// The nested sequence of `shape` whose leaves, row-major, `leaf` gives.
fn nest(shape: &[u64], at: &mut usize, leaf: &dyn Fn(usize) -> Option<Term>) -> Term {
    let mut elements = Vec::with_capacity(shape[0] as usize);
    for _ in 0..shape[0] {
        if shape.len() == 1 {
            elements.push(leaf(*at));
            *at += 1;
        } else {
            elements.push(Some(nest(&shape[1..], at, leaf)));
        }
    }
    Term::Sequence(elements)
}

/// The packed sequences of a store: `sequenceArrays`, and the classes of `/.BG/arrays`.
pub(crate) struct PackedSequences {
    class_of: IdSeq,
    first: u64,
    names: Vec<String>,
    groups: Vec<Group>,
    opened: Vec<OnceLock<std::result::Result<Option<PackedClass>, String>>>,
    /// The object ids of the sequences a tensor or ragged class holds, ascending, once asked for.
    numeric: OnceLock<Vec<u64>>,
}

impl std::fmt::Debug for PackedSequences {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "PackedSequences{:?}", self.names)
    }
}

impl PackedSequences {
    /// The packed sequences of a store whose literals section has `sequenceArrays`
    /// (`class_of`), its first sequence the object id `first`.
    pub(crate) fn new(class_of: IdSeq, first: u64, arrays: Option<&Group>) -> Result<PackedSequences> {
        let arrays =
            arrays.ok_or_else(|| Error::format("Corrupt store: the literals section has sequenceArrays but there is no /.BG/arrays"))?;
        let names = class_order(arrays.groups().map(|(n, _)| n.to_owned()));
        let groups: Vec<Group> = names.iter().map(|n| arrays.group(n).expect("listed").clone()).collect();
        let opened = names.iter().map(|_| OnceLock::new()).collect();
        Ok(PackedSequences { class_of, first, names, groups, opened, numeric: OnceLock::new() })
    }

    /// The values its classes have, and their masks' slots, as they say.
    pub(crate) fn values(&self) -> u64 {
        let of = |g: &Group| {
            g.array("values").and_then(|a| a.typed_array()).map_or(0, |v| v.shape().iter().fold(1, |n: u64, &d| n.saturating_mul(d)))
        };
        self.groups.iter().map(of).fold(0, u64::saturating_add)
    }

    /// The class number of sequence ordinal `k`, 0 when it did not pack.
    pub(crate) fn class_number(&self, k: u64) -> u64 {
        if k < self.class_of.len() { self.class_of.get(k) } else { 0 }
    }

    /// The tensor or ragged class numbered `c`, opened; `None` for a record class.
    pub(crate) fn class(&self, c: u64) -> Result<Option<&PackedClass>> {
        if c == 0 || c as usize > self.names.len() {
            return Err(Error::format(format!("Corrupt store: sequenceArrays names class {c} of {}", self.names.len())));
        }
        let i = c as usize - 1;
        self.opened[i]
            .get_or_init(|| crate::memory::uncounted(|| PackedClass::open(&self.names[i], &self.groups[i]).map_err(|e| e.to_string())))
            .as_ref()
            .map(Option::as_ref)
            .map_err(|e| Error::format(e.clone()))
    }

    /// Sequence ordinal `k` read from its tensor or ragged class; `None` when no such class holds it.
    pub(crate) fn sequence(&self, k: u64) -> Result<Option<Term>> {
        let c = self.class_number(k);
        if c == 0 {
            return Ok(None);
        }
        match self.class(c)? {
            Some(class) => class.sequence(self.first + k).map(Some),
            None => Ok(None),
        }
    }

    /// Whether a tensor or ragged class holds sequence ordinal `k`.
    pub(crate) fn numeric_holds(&self, k: u64) -> Result<bool> {
        let c = self.class_number(k);
        Ok(c != 0 && self.class(c)?.is_some())
    }

    /// Whether the class holding sequence ordinal `k` shares values with the
    /// dictionary (`shared`, SPEC §7.6e): true for a sequence no tensor or
    /// ragged class holds, and for a class without the attribute.
    pub(crate) fn shares(&self, k: u64) -> Result<bool> {
        let c = self.class_number(k);
        Ok(c == 0 || self.class(c)?.is_none_or(|class| class.shared))
    }

    /// The object ids of the sequences a tensor or ragged class holds,
    /// ascending: from `sequenceArrays` and each class's `kind`, read once.
    pub(crate) fn numeric_ids(&self) -> &[u64] {
        let read = || {
            let numeric: Vec<bool> = self.groups.iter().map(|g| g.str_attr("kind").is_some_and(|k| k != "record")).collect();
            (0..self.class_of.len())
                .filter(|&k| {
                    let c = self.class_of.get(k);
                    c != 0 && numeric.get(c as usize - 1).copied().unwrap_or(false)
                })
                .map(|k| self.first + k)
                .collect()
        };
        self.numeric.get_or_init(|| crate::memory::uncounted(read))
    }
}

/// `-verify -deep` of the class `name` in `g`: every row re-derived from the
/// canonical elements of the sequence its `seq` names and compared value by
/// value (bit by bit for floats), slots against the mask. `None` when it
/// holds, else what does not. `canonical` gives a sequence's canonical
/// elements by object id, `None` for one held only in the arrays (v8);
/// `is_sequence` says whether an object id names a sequence.
pub(crate) fn verify_class(
    name: &str,
    g: &Group,
    is_sequence: &dyn Fn(u64) -> bool,
    canonical: &dyn Fn(u64) -> Result<Option<Term>>,
) -> Result<Option<String>> {
    let kind = g.str_attr("kind").unwrap_or("");
    if kind == "record" {
        let numbered =
            name.strip_prefix("rec_").is_some_and(|d| !d.is_empty() && !d.starts_with('0') && d.bytes().all(|b| b.is_ascii_digit()));
        if !numbered {
            return Ok(Some(format!("a record class named '{name}' (expected rec_<n>)")));
        }
        return verify_record(g, is_sequence, canonical);
    }
    let tensor = kind == "tensor";
    if !tensor && kind != "ragged" {
        return Ok(Some(format!("kind '{kind}' (expected tensor or ragged)")));
    }
    let Some(leaf) = g.str_attr("datatype").and_then(Leaf::of) else {
        return Ok(Some(format!("datatype '{}' packs into no array type", g.str_attr("datatype").unwrap_or(""))));
    };
    let typed = |n: &str| g.array(n).and_then(|a| a.typed_array());
    let (Some(values), Some(seq)) = (typed("values"), typed("seq")) else {
        return Ok(Some(format!("values or seq missing, or values not {:?}", leaf.element_type())));
    };
    if values.element_type() != leaf.element_type() || seq.element_type() != ElementType::I64 {
        return Ok(Some(format!("values or seq missing, or values not {:?}", leaf.element_type())));
    }
    let all = values.values()?;
    let mask = match typed("mask").map(TypedArray::values).transpose()? {
        Some(TypedValues::Bool(m)) => Some(m),
        Some(_) => return Ok(Some("a mask that is not bool".into())),
        None => None,
    };
    let TypedValues::I64(seq) = seq.values()? else { unreachable!("int64") };
    let starts = match (tensor, typed("starts")) {
        (true, _) => None,
        (false, Some(s)) => match s.values()? {
            TypedValues::I64(v) if v.len() == seq.len() + 1 => Some(v),
            _ => return Ok(Some("starts not int64, or not rows + 1 long".into())),
        },
        (false, None) => return Ok(Some("a ragged class without starts".into())),
    };
    let shape = values.shape();
    let skip = if tensor { 2 } else { 1 };
    if shape.len() < skip || shape[1..].contains(&0) {
        return Ok(Some(format!("values of the shape {shape:?}")));
    }
    if mask.as_ref().is_some_and(|m| m.len() != all.len()) {
        return Ok(Some("a mask that is not of the shape of its values".into()));
    }
    if starts.as_ref().is_some_and(|s| s[0] != 0 || s.windows(2).any(|w| w[1] < w[0])) {
        return Ok(Some("starts that are not from 0, or that descend".into()));
    }
    let per: u64 = shape[skip..].iter().product();
    let mut at = 0u64;
    for (r, &id) in seq.iter().enumerate() {
        if r > 0 && id <= seq[r - 1] {
            return Ok(Some(format!("seq is not ascending at row {r}")));
        }
        let id = id as u64;
        if !is_sequence(id) {
            return Ok(Some(format!("row {r} names object {id}, which is no sequence")));
        }
        let length = if tensor { shape[1] } else { (starts.as_ref().expect("ragged")[r + 1] - starts.as_ref().expect("ragged")[r]) as u64 };
        let Some(term) = canonical(id)? else {
            // Held only in the arrays (v8): nothing to compare the row with.
            at += length * per;
            continue;
        };
        let Term::Sequence(elements) = &term else { return Ok(Some(format!("row {r} names object {id}, which is no sequence"))) };
        let row = match probe(id, elements, 1) {
            Some(row) if row.leaf == leaf => row,
            _ => return Ok(Some(format!("row {r} (sequence {id}) does not pack as {}", leaf.datatype()))),
        };
        if row.length as u64 != length || row.leaves.len() as u64 != length * per {
            return Ok(Some(format!("row {r} (sequence {id}) has {} elements where the class holds {length}", row.length)));
        }
        for expected in &row.leaves {
            let i = at as usize;
            let slot = mask.as_ref().is_some_and(|m| m.get(i).copied().unwrap_or(false));
            let same = match expected {
                None => slot,
                Some(v) => !slot && same_value(&all, i, *v),
            };
            if !same {
                return Ok(Some(format!("row {r} (sequence {id}) differs at value {at}")));
            }
            at += 1;
        }
    }
    let held = all.len() as u64;
    Ok((at != held).then(|| format!("values hold {held} elements; the rows {at}")))
}

/// Whether element `i` of `values` is `v`, floats bit for bit.
fn same_value(values: &TypedValues, i: usize, v: Num) -> bool {
    match (values, v) {
        (TypedValues::F64(a), Num::F64(x)) => a.get(i).is_some_and(|y| y.to_bits() == x.to_bits()),
        (TypedValues::F32(a), Num::F32(x)) => a.get(i).is_some_and(|y| y.to_bits() == x.to_bits()),
        (TypedValues::I64(a), Num::I64(x)) => a.get(i) == Some(&x),
        (TypedValues::I32(a), Num::I64(x)) => a.get(i).is_some_and(|&y| y as i64 == x),
        (TypedValues::Bool(a), Num::Bool(x)) => a.get(i) == Some(&x),
        _ => false,
    }
}

/// `-verify -deep` of a record class: every row re-derived from its canonical
/// elements, its signature the class's, and each leaf the column's value there.
fn verify_record(g: &Group, is_sequence: &dyn Fn(u64) -> bool, canonical: &dyn Fn(u64) -> Result<Option<Term>>) -> Result<Option<String>> {
    let Some(signature) = g.str_attr("signature") else { return Ok(Some("a record class without a signature".into())) };
    let (list, item) = match record::parse(signature) {
        Ok(p) => p,
        Err(e) => return Ok(Some(format!("signature '{signature}' does not parse: {e}"))),
    };
    let columns = record::columns(&item);
    let width = record::item_width(&columns);
    let typed = |n: &str| g.array(n).and_then(|a| a.typed_array());
    let Some(TypedValues::I64(seq)) = typed("seq").filter(|s| s.element_type() == ElementType::I64).map(TypedArray::values).transpose()?
    else {
        return Ok(Some("seq missing, or not int64".into()));
    };
    let starts = if list {
        match typed("starts").map(TypedArray::values).transpose()? {
            Some(TypedValues::I64(s)) if s.len() == seq.len() + 1 && s[0] == 0 => Some(s),
            _ => return Ok(Some("starts missing, not int64, not rows + 1 long, or not from 0".into())),
        }
    } else {
        None
    };
    let mut unit: Option<TimeUnit> = None;
    let mut cols = Vec::new();
    for col in &columns {
        let array = g.array(&col.name);
        let values = match array.and_then(|a| a.typed_array()) {
            Some(t) if t.element_type() == col.leaf.column_type() => t.values()?,
            _ => return Ok(Some(format!("column {} missing, or not {:?}", col.name, col.leaf.column_type()))),
        };
        let array = array.expect("found");
        if array.str_attr("kind") != Some(col.leaf.spelling().as_str()) {
            return Ok(Some(format!(
                "column {} has kind '{}', not '{}'",
                col.name,
                array.str_attr("kind").unwrap_or(""),
                col.leaf.spelling()
            )));
        }
        if col.leaf.kind == Kind::DateTime {
            let u = array.str_attr("units").and_then(TimeUnit::of_units);
            if u.is_none() || (unit.is_some() && unit != u) {
                return Ok(Some(format!("column {} has units '{}'", col.name, array.str_attr("units").unwrap_or(""))));
            }
            unit = u;
        }
        let mask = match typed(&format!("{}_mask", col.name)).map(TypedArray::values).transpose()? {
            Some(TypedValues::Bool(m)) => Some(m),
            _ => None,
        };
        let langs = if col.leaf.kind == Kind::Lang {
            let codes = match typed(&format!("{}_lang", col.name)).map(TypedArray::values).transpose()? {
                Some(TypedValues::U16(c)) => c,
                _ => return Ok(Some(format!("column {} lacks its _lang codes or langs", col.name))),
            };
            let Some(tags) = array.str_attr("langs") else {
                return Ok(Some(format!("column {} lacks its _lang codes or langs", col.name)));
            };
            Some((codes, tags.split(' ').map(str::to_owned).collect::<Vec<_>>()))
        } else {
            None
        };
        cols.push((values, mask, langs));
    }
    let unit = unit.unwrap_or_default();
    let mut item_at = 0u64;
    for (r, &id) in seq.iter().enumerate() {
        if r > 0 && id <= seq[r - 1] {
            return Ok(Some(format!("seq is not ascending at row {r}")));
        }
        let id = id as u64;
        if !is_sequence(id) {
            return Ok(Some(format!("row {r} names object {id}, which is no sequence")));
        }
        let Some(Term::Sequence(elements)) = canonical(id)? else {
            return Ok(Some(format!("row {r} (sequence {id}) has no canonical elements")));
        };
        let row = match record::probe(id, &elements, unit, 1) {
            Some(row) if row.signature == signature => row,
            _ => return Ok(Some(format!("row {r} (sequence {id}) does not have the signature {signature}"))),
        };
        if let Some(s) = &starts {
            let held = s[r + 1].wrapping_sub(s[r]) as usize;
            if held != row.items {
                return Ok(Some(format!("row {r} (sequence {id}) has {} items where the class holds {held}", row.items)));
            }
        }
        for j in 0..row.items {
            for (ci, col) in columns.iter().enumerate() {
                let (values, mask, langs) = &cols[ci];
                for wi in 0..col.width {
                    let at = ((item_at + j as u64) * col.width as u64 + wi as u64) as usize;
                    if at >= values.len() {
                        return Ok(Some(format!("column {} holds {} values; the rows more", col.name, values.len())));
                    }
                    let expected = &row.leaves[j * width + col.offset + wi];
                    let slot = mask.as_ref().is_some_and(|m| m.get(at).copied().unwrap_or(false));
                    let same = match expected {
                        None => slot,
                        Some(v) => !slot && same_record_value(values, langs.as_ref(), at, v),
                    };
                    if !same {
                        return Ok(Some(format!("row {r} (sequence {id}) differs at {}[{at}]", col.name)));
                    }
                }
            }
        }
        item_at += row.items as u64;
    }
    if let Some(s) = &starts
        && s[seq.len()] as u64 != item_at
    {
        return Ok(Some(format!("starts ends at {}; the rows hold {item_at} items", s[seq.len()])));
    }
    for (ci, col) in columns.iter().enumerate() {
        let n = cols[ci].0.len() as u64;
        if n != item_at * col.width as u64 {
            return Ok(Some(format!("column {} holds {n} values; the rows {}", col.name, item_at * col.width as u64)));
        }
    }
    Ok(None)
}

fn same_record_value(values: &TypedValues, langs: Option<&(Vec<u16>, Vec<String>)>, at: usize, v: &RVal) -> bool {
    match (values, v) {
        (_, RVal::Num(n)) => same_value(values, at, *n),
        (TypedValues::Str(s), RVal::Str(x)) => s[at] == *x,
        (TypedValues::Str(s), RVal::Lang(lex, tag)) => {
            s[at] == *lex && langs.is_some_and(|(codes, tags)| codes.get(at).and_then(|&c| tags.get(c as usize)).is_some_and(|t| t == tag))
        }
        (TypedValues::I64(a), RVal::Count(n)) => a[at] == *n,
        (TypedValues::I32(a), RVal::Count(n)) => a[at] as i64 == *n,
        _ => false,
    }
}
