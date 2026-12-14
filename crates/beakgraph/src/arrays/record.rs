//! Record classes (SPEC §7.6c, "Record classes"; the reference's
//! `RecordArrays`): sequences that mix types by position, laid out as one
//! typed column per leaf position, as a table holds them.
//!
//! A sequence's signature is its type structure, a function of the sequence
//! alone: `leaf | leaf "[" dims "]" | "(" sig ("," sig)* ")" | "list(" sig ")"`.
//! At the outermost level elements that unify make `list(T)`; any other
//! sequence, and every inner one, is the tuple of its elements' signatures,
//! but a tuple of one numeric leaf (or blocks of one) is a block, one N-D column.

use super::{Leaf, Num, TimeUnit, packed_value};
use crate::term::{RDF_LANG_STRING, Term, XSD};

/// What a column holds.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum Kind {
    Number,
    Str,
    Lang,
    Iri,
    DateTime,
    Date,
}

/// A record leaf: its kind, the numeric leaf of a number, the zone of a
/// dateTime (`""` for none, `"Z"`, or an offset such as `"+05:00"`).
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) struct RLeaf {
    pub kind: Kind,
    pub numeric: Option<Leaf>,
    pub zone: String,
}

impl RLeaf {
    pub(crate) fn number(leaf: Leaf) -> RLeaf {
        RLeaf { kind: Kind::Number, numeric: Some(leaf), zone: String::new() }
    }

    fn of(kind: Kind) -> RLeaf {
        RLeaf { kind, numeric: None, zone: String::new() }
    }

    fn date_time(zone: &str) -> RLeaf {
        RLeaf { kind: Kind::DateTime, numeric: None, zone: zone.to_owned() }
    }

    /// Its spelling in signatures.
    pub(crate) fn spelling(&self) -> String {
        match self.kind {
            Kind::Number => self.numeric.expect("a numeric leaf").tag().to_owned(),
            Kind::Str => "str".into(),
            Kind::Lang => "lang".into(),
            Kind::Iri => "iri".into(),
            Kind::Date => "date".into(),
            Kind::DateTime => format!("dt{}", self.zone),
        }
    }

    /// The leaf a spelling names.
    pub(crate) fn of_spelling(s: &str) -> Option<RLeaf> {
        Some(match s {
            "str" => RLeaf::of(Kind::Str),
            "lang" => RLeaf::of(Kind::Lang),
            "iri" => RLeaf::of(Kind::Iri),
            "date" => RLeaf::of(Kind::Date),
            "dt" => RLeaf::date_time(""),
            "dtZ" => RLeaf::date_time("Z"),
            _ => match s.strip_prefix("dt").filter(|z| offset_seconds(z).is_some()) {
                Some(z) => RLeaf::date_time(z),
                None => RLeaf::number(Leaf::of_tag(s)?),
            },
        })
    }

    /// The column's element type.
    pub(crate) fn column_type(&self) -> crate::container::ElementType {
        use crate::container::ElementType;
        match self.kind {
            Kind::Number => self.numeric.expect("numeric").element_type(),
            Kind::Str | Kind::Lang | Kind::Iri => ElementType::Str,
            Kind::DateTime => ElementType::I64,
            Kind::Date => ElementType::I32,
        }
    }

    /// The datatype IRI of the column's literals; `None` for IRIs.
    pub(crate) fn datatype(&self) -> Option<String> {
        Some(match self.kind {
            Kind::Number => self.numeric.expect("numeric").datatype(),
            Kind::Str => format!("{XSD}string"),
            Kind::Lang => RDF_LANG_STRING.to_owned(),
            Kind::Iri => return None,
            Kind::DateTime => format!("{XSD}dateTime"),
            Kind::Date => format!("{XSD}date"),
        })
    }
}

/// A signature: a leaf, a numeric block, a tuple, or (while unifying) a slot.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) enum Sig {
    Scalar(RLeaf),
    Block(Leaf, Vec<u64>),
    Tuple(Vec<Sig>),
    Slot,
}

/// A record leaf's value: a number as a numeric class packs it, a string,
/// a lexical form and its tag, or a count (a dateTime's units, a date's days).
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum RVal {
    Num(Num),
    Str(String),
    Lang(String, String),
    Count(i64),
}

/// One sequence as a record row: its signature, whether it is a list, its
/// item signature, its items, and its leaves, item-major, `None` at a slot.
#[derive(Clone, Debug)]
pub(crate) struct RecRow {
    pub object_id: u64,
    pub signature: String,
    pub list: bool,
    pub item: Sig,
    pub items: usize,
    pub leaves: Vec<Option<RVal>>,
}

/// A string a column can hold: no U+0000, which h5py ends a string at (Rust
/// strings hold no unpaired surrogate).
fn safe(s: &str) -> bool {
    !s.contains('\0')
}

/// The leaf `t` packs as, with its value; `None` when it does not.
fn typed(t: &Term, unit: TimeUnit) -> Option<(RLeaf, RVal)> {
    let l = match t {
        Term::Iri(iri) => return safe(iri).then(|| (RLeaf::of(Kind::Iri), RVal::Str(iri.to_string()))),
        Term::Literal(l) => l,
        _ => return None,
    };
    if l.direction().is_some() {
        return None; // rdf:dirLangString, unpacked
    }
    let datatype = l.datatype();
    if let Some(leaf) = Leaf::of(datatype) {
        return packed_value(l, leaf).map(|v| (RLeaf::number(leaf), RVal::Num(v)));
    }
    let lex = l.lexical();
    match datatype.strip_prefix(XSD) {
        Some("string") => safe(lex).then(|| (RLeaf::of(Kind::Str), RVal::Str(lex.to_owned()))),
        Some("dateTime") => date_time(lex, unit).map(|(zone, count)| (RLeaf::date_time(&zone), RVal::Count(count))),
        Some("date") => date(lex).map(|days| (RLeaf::of(Kind::Date), RVal::Count(days))),
        _ if datatype == RDF_LANG_STRING => {
            let tag = l.language().unwrap_or("");
            (safe(lex) && safe(tag) && !tag.is_empty()).then(|| (RLeaf::of(Kind::Lang), RVal::Lang(lex.to_owned(), tag.to_owned())))
        }
        _ => None,
    }
}

/// The seconds of a nonzero offset `+hh:mm`/`-hh:mm` within ±14:00 (`+00:00` is spelled `Z`).
pub(crate) fn offset_seconds(zone: &str) -> Option<i64> {
    let b = zone.as_bytes();
    if b.len() != 6 || !(b[0] == b'+' || b[0] == b'-') || b[3] != b':' {
        return None;
    }
    let digits = |s: &[u8]| -> Option<i64> { s.iter().all(u8::is_ascii_digit).then(|| ((s[0] - b'0') * 10 + (s[1] - b'0')) as i64) };
    let (h, m) = (digits(&b[1..3])?, digits(&b[4..6])?);
    if h > 14 || m > 59 || (h == 14 && m > 0) || (h == 0 && m == 0) {
        return None;
    }
    Some((h * 3600 + m * 60) * if b[0] == b'-' { -1 } else { 1 })
}

fn zone_offset(zone: &str) -> i64 {
    if zone.is_empty() || zone == "Z" { 0 } else { offset_seconds(zone).expect("a checked zone") }
}

/// Days since 1970-01-01 of a proleptic Gregorian date (Hinnant's algorithm).
pub(crate) fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = (m + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// The date of a day count since 1970-01-01.
pub(crate) fn civil_from_days(z: i64) -> (i64, i64, i64) {
    let z = z + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    (yoe + era * 400 + if m <= 2 { 1 } else { 0 }, m, d)
}

fn valid_date(y: i64, m: i64, d: i64) -> bool {
    let leap = (y % 4 == 0 && y % 100 != 0) || y % 400 == 0;
    let days = [31, if leap { 29 } else { 28 }, 31, 30, 31, 30, 31, 31, 30, 31, 30, 31];
    (1..=12).contains(&m) && d >= 1 && d <= days[(m - 1) as usize]
}

/// `n` ASCII digits at `s[at..]`, as a number.
fn num(s: &[u8], at: usize, n: usize) -> Option<i64> {
    let part = s.get(at..at + n)?;
    part.iter().all(u8::is_ascii_digit).then(|| part.iter().fold(0i64, |v, &c| v * 10 + (c - b'0') as i64))
}

/// An `xsd:dateTime` as a count of `unit` since 1970-01-01T00:00:00 (the local
/// time with no zone, else the UTC instant) and its zone, when the count
/// rebuilds the lexical form exactly and its fraction fits the unit.
pub(crate) fn date_time(lex: &str, unit: TimeUnit) -> Option<(String, i64)> {
    let s = lex.as_bytes();
    if s.len() < 19 || s[4] != b'-' || s[7] != b'-' || s[10] != b'T' || s[13] != b':' || s[16] != b':' {
        return None;
    }
    let (y, mo, d, h, mi, se) = (num(s, 0, 4)?, num(s, 5, 2)?, num(s, 8, 2)?, num(s, 11, 2)?, num(s, 14, 2)?, num(s, 17, 2)?);
    let mut at = 19;
    let mut fraction = "";
    if s.get(at) == Some(&b'.') {
        let end = s[at + 1..].iter().position(|c| !c.is_ascii_digit()).map_or(s.len(), |p| at + 1 + p);
        if end == at + 1 {
            return None;
        }
        fraction = &lex[at + 1..end];
        at = end;
    }
    let zone = &lex[at..];
    if !(zone.is_empty() || zone == "Z" || offset_seconds(zone).is_some()) {
        return None;
    }
    if fraction.len() > unit.digits() as usize || y < 1 || !valid_date(y, mo, d) || h > 23 || mi > 59 || se > 59 {
        return None;
    }
    let sub: i64 = if fraction.is_empty() { 0 } else { format!("{fraction:0<width$}", width = unit.digits() as usize).parse().ok()? };
    let seconds = days_from_civil(y, mo, d) * 86_400 + h * 3600 + mi * 60 + se - zone_offset(zone);
    let count = seconds.checked_mul(unit.per_second())?.checked_add(sub)?;
    (format_date_time(count, zone, unit) == lex).then(|| (zone.to_owned(), count))
}

/// The canonical lexical form of `count` units since the epoch, in `zone`.
pub(crate) fn format_date_time(count: i64, zone: &str, unit: TimeUnit) -> String {
    let seconds = count.div_euclid(unit.per_second());
    let sub = count.rem_euclid(unit.per_second());
    let local = seconds + zone_offset(zone);
    let (days, rest) = (local.div_euclid(86_400), local.rem_euclid(86_400));
    let (y, m, d) = civil_from_days(days);
    let mut out = format!("{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}", rest / 3600, rest % 3600 / 60, rest % 60);
    if sub != 0 {
        let digits = format!("{sub:0width$}", width = unit.digits() as usize);
        out.push('.');
        out.push_str(digits.trim_end_matches('0'));
    }
    out.push_str(zone);
    out
}

/// An `xsd:date` with no timezone as days since 1970-01-01, when canonical (years 0001-9999).
pub(crate) fn date(lex: &str) -> Option<i64> {
    let s = lex.as_bytes();
    if s.len() != 10 || s[4] != b'-' || s[7] != b'-' {
        return None;
    }
    let (y, m, d) = (num(s, 0, 4)?, num(s, 5, 2)?, num(s, 8, 2)?);
    (y >= 1 && valid_date(y, m, d)).then(|| days_from_civil(y, m, d))
}

/// The canonical lexical form of a day count.
#[cfg(test)]
pub(crate) fn format_date(days: i64) -> String {
    let (y, m, d) = civil_from_days(days);
    format!("{y:04}-{m:02}-{d:02}")
}

/// `seq` as a record row; `None` when it has no record signature: an empty
/// sequence anywhere, an unpackable leaf, a slot no position types, or fewer
/// than `min_leaves` leaves.
pub(crate) fn probe(object_id: u64, seq: &[Option<Term>], unit: TimeUnit, min_leaves: u64) -> Option<RecRow> {
    if seq.is_empty() {
        return None;
    }
    let mut leaves = Vec::new();
    let mut parts = Vec::with_capacity(seq.len());
    for e in seq {
        parts.push(sig_of(e.as_ref(), unit, &mut leaves)?);
    }
    if (leaves.len() as u64) < min_leaves {
        return None;
    }
    let mut item = Some(parts[0].clone());
    for p in &parts[1..] {
        item = item.and_then(|i| unify(&i, p));
    }
    if let Some(item) = item.map(blockify) {
        if is_typed(&item) {
            return Some(RecRow { object_id, signature: format!("list({})", spell(&item)), list: true, item, items: seq.len(), leaves });
        }
    }
    let tuple = Sig::Tuple(parts.into_iter().map(blockify).collect());
    is_typed(&tuple).then(|| RecRow { object_id, signature: spell(&tuple), list: false, item: tuple, items: 1, leaves })
}

fn sig_of(e: Option<&Term>, unit: TimeUnit, leaves: &mut Vec<Option<RVal>>) -> Option<Sig> {
    match e {
        None => {
            leaves.push(None);
            Some(Sig::Slot)
        }
        Some(Term::Sequence(elements)) => {
            if elements.is_empty() {
                return None;
            }
            let parts = elements.iter().map(|x| sig_of(x.as_ref(), unit, leaves)).collect::<Option<Vec<_>>>()?;
            Some(Sig::Tuple(parts))
        }
        Some(t) => {
            let (leaf, value) = typed(t, unit)?;
            leaves.push(Some(value));
            Some(Sig::Scalar(leaf))
        }
    }
}

/// The signature both items have, a slot taking the other's leaf; `None` when they differ.
fn unify(a: &Sig, b: &Sig) -> Option<Sig> {
    match (a, b) {
        (Sig::Slot, Sig::Slot | Sig::Scalar(_)) => Some(b.clone()),
        (Sig::Slot, _) => None,
        (Sig::Scalar(_), Sig::Slot) => Some(a.clone()),
        (_, Sig::Slot) => None,
        (Sig::Tuple(x), Sig::Tuple(y)) => {
            if x.len() != y.len() {
                return None;
            }
            x.iter().zip(y).map(|(p, q)| unify(p, q)).collect::<Option<Vec<_>>>().map(Sig::Tuple)
        }
        _ => (a == b).then(|| a.clone()),
    }
}

/// `s` with every tuple that is a rectangular block of one numeric leaf as a
/// block, bottom-up; a slot at a leaf of a block takes the block's type.
pub(crate) fn blockify(s: Sig) -> Sig {
    let Sig::Tuple(parts) = s else { return s };
    let parts: Vec<Sig> = parts.into_iter().map(blockify).collect();
    let (mut leaf, mut inner): (Option<Leaf>, Option<&Vec<u64>>) = (None, None);
    let (mut scalar, mut slot, mut block) = (false, false, false);
    for p in &parts {
        let l = match p {
            Sig::Slot => {
                slot = true;
                continue;
            }
            Sig::Scalar(x) if x.kind == Kind::Number => {
                scalar = true;
                x.numeric.expect("numeric")
            }
            Sig::Block(l, dims) if inner.is_none_or(|i| i == dims) => {
                block = true;
                inner = Some(dims);
                *l
            }
            _ => return Sig::Tuple(parts),
        };
        if leaf.is_some_and(|x| x != l) {
            return Sig::Tuple(parts);
        }
        leaf = Some(l);
    }
    if scalar && !block {
        return Sig::Block(leaf.expect("a leaf"), vec![parts.len() as u64]);
    }
    if block && !scalar && !slot {
        let mut dims = vec![parts.len() as u64];
        dims.extend_from_slice(inner.expect("dims"));
        return Sig::Block(leaf.expect("a leaf"), dims);
    }
    Sig::Tuple(parts)
}

fn is_typed(s: &Sig) -> bool {
    match s {
        Sig::Slot => false,
        Sig::Tuple(p) => p.iter().all(is_typed),
        Sig::Scalar(_) | Sig::Block(..) => true,
    }
}

/// The spelling of a signature, without spaces.
pub(crate) fn spell(s: &Sig) -> String {
    match s {
        Sig::Scalar(l) => l.spelling(),
        Sig::Block(l, dims) => format!("{}[{}]", l.tag(), dims.iter().map(u64::to_string).collect::<Vec<_>>().join("x")),
        Sig::Tuple(p) => format!("({})", p.iter().map(spell).collect::<Vec<_>>().join(",")),
        Sig::Slot => "_".into(),
    }
}

/// The signature a spelling names: whether it is `list(…)`, and its item (or tuple).
pub(crate) fn parse(s: &str) -> Result<(bool, Sig), String> {
    let list = s.starts_with("list(");
    let mut at = if list { 5 } else { 0 };
    let sig = parse_sig(s.as_bytes(), &mut at)?;
    if list {
        expect(s.as_bytes(), &mut at, b')')?;
    }
    if at != s.len() {
        return Err(format!("unexpected text at {at}"));
    }
    if !list && !matches!(sig, Sig::Tuple(_)) {
        return Err("a record signature is a tuple or list(...)".into());
    }
    Ok((list, sig))
}

fn expect(s: &[u8], at: &mut usize, c: u8) -> Result<(), String> {
    if s.get(*at) != Some(&c) {
        return Err(format!("'{}' expected at {at}", c as char));
    }
    *at += 1;
    Ok(())
}

fn parse_sig(s: &[u8], at: &mut usize) -> Result<Sig, String> {
    if s.get(*at) == Some(&b'(') {
        *at += 1;
        let mut parts = Vec::new();
        loop {
            parts.push(parse_sig(s, at)?);
            if s.get(*at) == Some(&b',') {
                *at += 1;
                continue;
            }
            expect(s, at, b')')?;
            return Ok(Sig::Tuple(parts));
        }
    }
    let start = *at;
    while *at < s.len() && !b"(),[]".contains(&s[*at]) {
        *at += 1;
    }
    let token = std::str::from_utf8(&s[start..*at]).map_err(|_| "not UTF-8".to_owned())?;
    if s.get(*at) == Some(&b'[') {
        let leaf = Leaf::of_tag(token).ok_or_else(|| format!("'{token}[' at {start} is no numeric block"))?;
        let close = s[*at..].iter().position(|&c| c == b']').map(|p| *at + p).ok_or_else(|| format!("no ']' after {start}"))?;
        let mut dims = Vec::new();
        for d in std::str::from_utf8(&s[*at + 1..close]).unwrap_or("").split('x') {
            let ok = !d.is_empty() && d.len() <= 9 && !d.starts_with('0') && d.bytes().all(|c| c.is_ascii_digit());
            if !ok {
                return Err(format!("dimension '{d}' at {at}"));
            }
            dims.push(d.parse().expect("digits"));
        }
        *at = close + 1;
        return Ok(Sig::Block(leaf, dims));
    }
    RLeaf::of_spelling(token).map(Sig::Scalar).ok_or_else(|| format!("'{token}' at {start} is no leaf"))
}

/// A column: its name (`f3_1`), leaf, offset and width within an item, and block dims (empty for a scalar).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Column {
    pub name: String,
    pub leaf: RLeaf,
    pub offset: usize,
    pub width: usize,
    pub dims: Vec<u64>,
}

/// The columns of an item signature, in leaf order.
pub(crate) fn columns(item: &Sig) -> Vec<Column> {
    fn walk(s: &Sig, path: &mut Vec<usize>, out: &mut Vec<Column>, at: &mut usize) {
        let name = || {
            let mut n = "f".to_owned();
            n.push_str(&path.iter().map(usize::to_string).collect::<Vec<_>>().join("_"));
            n
        };
        match s {
            Sig::Scalar(l) => {
                out.push(Column { name: name(), leaf: l.clone(), offset: *at, width: 1, dims: Vec::new() });
                *at += 1;
            }
            Sig::Block(l, dims) => {
                let width = dims.iter().product::<u64>() as usize;
                out.push(Column { name: name(), leaf: RLeaf::number(*l), offset: *at, width, dims: dims.clone() });
                *at += width;
            }
            Sig::Tuple(parts) => {
                for (i, p) in parts.iter().enumerate() {
                    path.push(i + 1);
                    walk(p, path, out, at);
                    path.pop();
                }
            }
            Sig::Slot => unreachable!("an untyped position"),
        }
    }
    let mut out = Vec::new();
    walk(item, &mut Vec::new(), &mut out, &mut 0);
    out
}

/// The leaves of one item: the columns' widths summed.
pub(crate) fn item_width(columns: &[Column]) -> usize {
    columns.iter().map(|c| c.width).sum()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::term::Literal;

    fn lit(lex: &str, dt: &str) -> Option<Term> {
        Some(Term::Literal(Literal::typed(lex, format!("{XSD}{dt}"))))
    }

    #[test]
    fn signatures_are_spelled_as_the_reference_spells_them() {
        let unit = TimeUnit::Us;
        let s = |e: Vec<Option<Term>>| probe(1, &e, unit, 1).map(|r| r.signature);
        assert_eq!(s(vec![lit("a", "string"), lit("1", "integer")]).as_deref(), Some("(str,i64)"));
        assert_eq!(s(vec![lit("a", "string"), lit("b", "string")]).as_deref(), Some("list(str)"));
        assert_eq!(s(vec![lit("a", "string"), None]).as_deref(), Some("list(str)"));
        assert_eq!(s(vec![None, None]), None);
        let inner = Some(Term::Sequence(vec![lit("1", "double"), lit("2", "double"), lit("3", "double")]));
        assert_eq!(s(vec![lit("x", "string"), inner.clone()]).as_deref(), Some("(str,f64[3])"));
        let fhir = |code: &str| {
            Some(Term::Sequence(vec![
                lit(code, "string"),
                lit("n", "string"),
                Some(Term::Sequence(vec![lit("7", "integer"), lit("mg", "string")])),
            ]))
        };
        assert_eq!(s(vec![fhir("a"), fhir("b")]).as_deref(), Some("list((str,str,(i64,str)))"));
        assert_eq!(s(vec![Some(Term::Sequence(vec![]))]), None);
    }

    #[test]
    fn date_times_pack_only_when_they_rebuild() {
        let us = TimeUnit::Us;
        assert_eq!(date_time("1970-01-01T00:00:00", us), Some((String::new(), 0)));
        assert_eq!(date_time("1970-01-01T00:00:01.5Z", us), Some(("Z".into(), 1_500_000)));
        assert_eq!(date_time("1970-01-01T05:00:00+05:00", us), Some(("+05:00".into(), 0)));
        assert_eq!(date_time("1970-01-01T00:00:01.50Z", us), None, "a trailing zero");
        assert_eq!(date_time("1970-01-01T00:00:00+00:00", us), None, "Z is the canonical zero");
        assert_eq!(date_time("1970-01-01T00:00:00.1234567Z", us), None, "finer than the unit");
        assert_eq!(date_time("2020-02-30T00:00:00", us), None);
        assert_eq!(date_time("0000-01-01T00:00:00", us), None);
        assert_eq!(date("2020-02-29"), Some(days_from_civil(2020, 2, 29)));
        assert_eq!(format_date(date("0001-01-01").unwrap()), "0001-01-01");
        for days in [-719_162i64, -1, 0, 1, 18_000, 2_932_896] {
            let (y, m, d) = civil_from_days(days);
            assert_eq!(days_from_civil(y, m, d), days);
        }
    }

    #[test]
    fn signatures_parse_back() {
        for s in ["(str,i64)", "list(str)", "(str,f64[768])", "list((str,str,(i64,str)))", "(dtZ,dt+05:00,date,i64[2x3])"] {
            let (list, sig) = parse(s).unwrap();
            assert_eq!(if list { format!("list({})", spell(&sig)) } else { spell(&sig) }, s);
        }
        assert!(parse("i64").is_err());
    }
}
