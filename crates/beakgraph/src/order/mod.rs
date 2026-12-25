//! The total order on RDF terms (SPEC §6): the heart of the format.
//!
//! A term's id is its rank in this order, and nothing else records it: a
//! reader finds a term by binary search with the same comparison the writer
//! sorted with. The order is the reference's - Jena's value spaces and their
//! fixed ranks, exact numeric values, the JDK's calendar arithmetic, strings
//! by UTF-16 code unit - reproduced here so that the two implementations
//! assign the same ids.
//!
//! One thing of it is no order on every set of terms: dates and times in
//! several timezones can stand in a circle. A store that holds such ones is in
//! an order that compares them otherwise, and is format v9 ([`TermOrder`]).

pub mod number;
pub mod temporal;
pub mod utf16;
pub(crate) mod zones;

use std::cmp::Ordering;

use crate::term::{DEFAULT_GRAPH, DEFAULT_GRAPH_NODE, Direction, Literal, Term, XSD, XSD_STRING};
use number::Number;
use temporal::{Calendar, CalendarKind, Duration};

/// Which order a store's terms are in. The two differ in how they compare two
/// `xsd:dateTime`, `time`, `gDay`, `gMonth` or `gMonthDay` literals (SPEC §6.2,
/// rule 3), and in nothing else.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum TermOrder {
    /// The order of every format version up to 8, the reference's: values of
    /// one timezone by their fields, values of two at UTC, where a value that
    /// has no date wraps around. Three literals can stand in a circle
    /// (`"01:00:00+02:00"`, `"23:00:00+02:00"`, `"22:00:00Z"`), and no store of
    /// such a version can hold those three and find each of them again.
    #[default]
    Fields,
    /// The order of format v9: by their points on the timeline, an order on
    /// every set of literals. A store is in it only if it holds such a circle.
    Timeline,
}

/// The datatype of a composite list literal (SPARQL-CDT).
pub const CDT_LIST: &str = "http://w3id.org/awslabs/neptune/SPARQL-CDTs/List";
/// The datatype of a composite map literal (SPARQL-CDT).
pub const CDT_MAP: &str = "http://w3id.org/awslabs/neptune/SPARQL-CDTs/Map";

/// What a literal's place in the order depends on, beyond its text: its value
/// space and its value there. Worked out once a literal, with [`value_of`].
#[derive(Clone, Debug)]
pub enum Value {
    /// `xsd:string` (and `xsd:normalizedString`): ordered by lexical form.
    String,
    /// A language-tagged literal, with a base direction or without.
    Lang,
    /// A well-formed literal of an XSD numeric datatype.
    Number(Number),
    /// A well-formed `xsd:boolean`.
    Boolean(bool),
    /// A well-formed `xsd:dateTime`, `dateTimeStamp` or `g*` value: one space.
    Instant(CalendarKind, Calendar),
    /// A well-formed `xsd:date`.
    Date(Calendar),
    /// A well-formed `xsd:time`.
    Time(Calendar),
    /// A well-formed `xsd:duration`, `yearMonthDuration` or `dayTimeDuration`.
    Duration(Duration),
    /// A `cdt:List`, well-formed or not: composites are never parsed.
    CdtList,
    /// A `cdt:Map`.
    CdtMap,
    /// Everything else: unknown datatypes, and ill-formed literals of known ones.
    Unknown,
}

impl Value {
    /// The fixed rank of the value space against the others (SPEC §6.2, rule 5).
    fn rank(&self) -> u32 {
        match self {
            Value::String => 50,
            Value::Lang => 55,
            Value::Number(_) => 110,
            Value::Boolean(_) => 120,
            Value::Instant(..) => 130,
            Value::Date(_) => 131,
            Value::Time(_) => 135,
            Value::Duration(_) => 160,
            Value::CdtList => 300,
            Value::CdtMap => 301,
            Value::Unknown => 6000,
        }
    }

    /// The timezone-sensitive value space the value is in, 0 for none.
    fn temporal_group(&self) -> u8 {
        match self {
            Value::Instant(..) => 1,
            Value::Date(_) => 2,
            Value::Time(_) => 3,
            Value::Duration(_) => 9,
            _ => 0,
        }
    }
}

/// A lexical form as Java's `String.trim` leaves it: without the characters
/// up to U+0020 at either end.
fn java_trim(s: &str) -> &str {
    s.trim_matches(|c: char| c <= ' ')
}

/// The value space and value of a literal, as the reference classifies it.
pub fn value_of(literal: &Literal) -> Value {
    if literal.language().is_some() {
        return Value::Lang;
    }
    typed_value_of(literal.datatype(), literal.lexical())
}

/// [`value_of`] for a literal without a language tag, by its datatype and lexical form.
pub fn typed_value_of(datatype: &str, lexical: &str) -> Value {
    let Some(xsd) = datatype.strip_prefix(XSD) else {
        return match datatype {
            CDT_LIST => Value::CdtList,
            CDT_MAP => Value::CdtMap,
            _ => Value::Unknown,
        };
    };
    let calendar = |kind: CalendarKind, stamped: bool| -> Option<Calendar> {
        let trimmed = java_trim(lexical);
        let c = match trimmed.strip_suffix('Z').filter(|_| kind == CalendarKind::GMonth) {
            // Jena reads a gMonth that ends in Z without the Z, and then sets UTC:
            // its calendar class does not take "--MMZ" itself.
            Some(without) => Calendar::parse(without)?.at_utc(),
            None => Calendar::parse(trimmed)?,
        };
        (c.valued() && c.kind() == Some(kind) && (!stamped || c.has_timezone())).then_some(c)
    };
    let instant = |kind: CalendarKind, stamped: bool| calendar(kind, stamped).map(|c| Value::Instant(kind, c));
    let duration =
        |accept: fn(&Duration) -> bool| Duration::parse(java_trim(lexical)).filter(|d| d.valued() && accept(d)).map(Value::Duration);
    let value = match xsd {
        "string" | "normalizedString" => Some(Value::String),
        "decimal" => number::parse_decimal(lexical).map(|(unscaled, scale)| Value::Number(Number::Dec { unscaled, scale })),
        "double" => number::parse_double(lexical).map(|v| Value::Number(Number::from_f64(v))),
        "float" => number::parse_float(lexical).map(|v| Value::Number(Number::from_f64(v as f64))),
        "boolean" => number::parse_boolean(lexical).map(Value::Boolean),
        "dateTime" => instant(CalendarKind::DateTime, false),
        "dateTimeStamp" => instant(CalendarKind::DateTime, true),
        "gYear" => instant(CalendarKind::GYear, false),
        "gYearMonth" => instant(CalendarKind::GYearMonth, false),
        "gMonth" => instant(CalendarKind::GMonth, false),
        "gMonthDay" => instant(CalendarKind::GMonthDay, false),
        "gDay" => instant(CalendarKind::GDay, false),
        "date" => calendar(CalendarKind::Date, false).map(Value::Date),
        "time" => calendar(CalendarKind::Time, false).map(Value::Time),
        "duration" => duration(|_| true),
        "dayTimeDuration" => duration(|d| !d.has_year_month),
        "yearMonthDuration" => duration(|d| !d.has_day_time),
        integer if number::is_integer_type(integer) => number::parse_integer_of(integer, lexical).map(|v| Value::Number(Number::Int(v))),
        _ => None,
    };
    value.unwrap_or(Value::Unknown)
}

fn direction_rank(d: Option<Direction>) -> u8 {
    match d {
        None => 0,
        Some(Direction::Ltr) => 1,
        Some(Direction::Rtl) => 2,
    }
}

/// Two literals "by syntax", as Jena 6.2.0's `NodeCmp.compareRDFTerms` ordered
/// them: simple strings, then language-tagged ones without a direction, then
/// the rest by lexical form and datatype. May answer `Equal` for two distinct
/// literals with base directions; [`exact_terms`] breaks that tie.
fn by_syntax(a: &Literal, b: &Literal) -> Ordering {
    if a == b {
        return Ordering::Equal;
    }
    let simple = |l: &Literal| l.language().is_none() && l.datatype() == XSD_STRING;
    match (simple(a), simple(b)) {
        (true, true) => return utf16::cmp(a.lexical(), b.lexical()),
        (true, false) => return Ordering::Less,
        (false, true) => return Ordering::Greater,
        (false, false) => {}
    }
    let tag = |l: &'_ Literal| -> Option<String> { l.language().filter(|_| l.direction().is_none()).map(str::to_owned) };
    match (tag(a), tag(b)) {
        (Some(x), Some(y)) => {
            return utf16::cmp_ignore_case(&x, &y).then_with(|| utf16::cmp(a.lexical(), b.lexical())).then_with(|| utf16::cmp(&x, &y));
        }
        (Some(_), None) => return Ordering::Less,
        (None, Some(_)) => return Ordering::Greater,
        (None, None) => {}
    }
    utf16::cmp(a.lexical(), b.lexical()).then_with(|| utf16::cmp(a.datatype(), b.datatype()))
}

/// The final tie-break on the exact term (SPEC §6.3): lexical form, datatype,
/// language tag, base direction.
fn exact_terms(a: &Literal, b: &Literal) -> Ordering {
    by_syntax(a, b).then_with(|| {
        if a == b {
            return Ordering::Equal;
        }
        utf16::cmp(a.language().unwrap_or(""), b.language().unwrap_or(""))
            .then_with(|| direction_rank(a.direction()).cmp(&direction_rank(b.direction())))
    })
}

/// Jena's `NodeValue.compareAlways`, as the format froze it: by value-space
/// rank across spaces, by value within one, `Equal` for value-equal terms.
fn compare_always(a: &Literal, va: &Value, b: &Literal, vb: &Value) -> Ordering {
    if a == b {
        return Ordering::Equal;
    }
    // Unknown is last, and ordered by term.
    match (matches!(va, Value::Unknown), matches!(vb, Value::Unknown)) {
        (true, true) => return by_syntax(a, b),
        (false, true) => return Ordering::Less,
        (true, false) => return Ordering::Greater,
        (false, false) => {}
    }
    let by_space = va.rank().cmp(&vb.rank());
    if by_space != Ordering::Equal {
        return by_space;
    }
    match (va, vb) {
        (Value::String, Value::String) => utf16::cmp(a.lexical(), b.lexical()).then_with(|| by_syntax(a, b)),
        (Value::Boolean(x), Value::Boolean(y)) => x.cmp(y).then_with(|| by_syntax(a, b)),
        _ => by_syntax(a, b),
    }
}

impl TermOrder {
    /// The order a store of this format version is in (SPEC §4.1).
    pub fn of_version(format_version: u32) -> TermOrder {
        if format_version >= crate::store::TIMELINE_FORMAT_VERSION { TermOrder::Timeline } else { TermOrder::Fields }
    }

    /// Two literals whose values are already worked out (SPEC §6.2).
    pub fn compare_valued(self, a: &Literal, va: &Value, b: &Literal, vb: &Value) -> Ordering {
        compare_valued(self, a, va, b, vb)
    }

    /// Two literals (SPEC §6.2). Works their values out; a sort should keep each
    /// literal's [`value_of`] and call [`TermOrder::compare_valued`].
    pub fn compare_literals(self, a: &Literal, b: &Literal) -> Ordering {
        compare_valued(self, a, &value_of(a), b, &value_of(b))
    }

    /// The total order on terms (SPEC §6.1). `Equal` only for the same term.
    pub fn compare(self, a: &Term, b: &Term) -> Ordering {
        compare(self, a, b)
    }
}

/// See [`TermOrder::compare_valued`].
fn compare_valued(order: TermOrder, a: &Literal, va: &Value, b: &Literal, vb: &Value) -> Ordering {
    // Rule 1: composites by datatype, then lexical form; never by value.
    let composite = |v: &Value| matches!(v, Value::CdtList | Value::CdtMap);
    if composite(va) && composite(vb) {
        return utf16::cmp(a.datatype(), b.datatype()).then_with(|| utf16::cmp(a.lexical(), b.lexical()));
    }
    // Rule 2: language-tagged pairs by (tag, lexical form, direction).
    if let (Some(x), Some(y)) = (a.language(), b.language()) {
        return utf16::cmp(x, y)
            .then_with(|| utf16::cmp(a.lexical(), b.lexical()))
            .then_with(|| direction_rank(a.direction()).cmp(&direction_rank(b.direction())));
    }
    // Rule 3: the timezone-sensitive spaces, each with a total order of its own.
    let tie = |decided: Option<Ordering>| match decided {
        Some(Ordering::Less) => Ordering::Less,
        Some(Ordering::Greater) => Ordering::Greater,
        // Equal instants, and what the calendar cannot decide: by term.
        _ => by_syntax(a, b),
    };
    if va.temporal_group() != 0 && va.temporal_group() == vb.temporal_group() {
        // A gYear, a gYearMonth and a date do not go round in a circle: they are compared one way in both orders.
        let timeline = |kind: CalendarKind| {
            order == TermOrder::Timeline && !matches!(kind, CalendarKind::GYear | CalendarKind::GYearMonth | CalendarKind::Date)
        };
        let placed = |kind, c1: &Calendar, c2: &Calendar| tie(if timeline(kind) { c1.timeline_cmp(c2) } else { c1.total_cmp(c2) });
        return match (va, vb) {
            (Value::Duration(x), Value::Duration(y)) => x.total_cmp(y).then_with(|| by_syntax(a, b)),
            (Value::Instant(k1, c1), Value::Instant(k2, c2)) => k1.cmp(k2).then_with(|| placed(*k1, c1, c2)),
            (Value::Date(c1), Value::Date(c2)) => placed(CalendarKind::Date, c1, c2),
            (Value::Time(c1), Value::Time(c2)) => placed(CalendarKind::Time, c1, c2),
            _ => unreachable!("one temporal group is one kind of value"),
        };
    }
    // Rule 4: numbers by exact value, whatever their datatypes.
    if let (Value::Number(x), Value::Number(y)) = (va, vb) {
        return x.exact_cmp(y).then_with(|| exact_terms(a, b));
    }
    // Rule 5, and the tie-break of §6.3.
    compare_always(a, va, b, vb).then_with(|| exact_terms(a, b))
}

/// Where `term` lies against the numbers of value `value` in the order:
/// `Less` before them, `Equal` a number of that value, `Greater` after.
/// Numbers are one block of the literals, by exact value (SPEC §6.2 rule 4),
/// so the numbers from one value to another are one range of ids: what a
/// range filter reads.
pub fn against_number(term: &Term, value: &Number) -> Ordering {
    match term {
        Term::Literal(l) => match value_of(l) {
            Value::Number(n) => n.exact_cmp(value),
            other => other.rank().cmp(&Value::Number(Number::NaN).rank()),
        },
        Term::Triple(_) | Term::Sequence(_) => Ordering::Greater,
        Term::Iri(_) | Term::Blank(_) => Ordering::Less,
    }
}

fn is_sentinel(t: &Term) -> bool {
    matches!(t, Term::Iri(i) if &**i == DEFAULT_GRAPH || &**i == DEFAULT_GRAPH_NODE)
}

fn macro_kind(t: &Term) -> u8 {
    match t {
        Term::Blank(_) => 1,
        Term::Iri(_) => 2,
        Term::Literal(_) => 3,
        Term::Triple(_) => 4,
        Term::Sequence(_) => 5,
    }
}

/// See [`TermOrder::compare`].
fn compare(order: TermOrder, a: &Term, b: &Term) -> Ordering {
    // The default-graph sentinels rank before every other term.
    match (is_sentinel(a), is_sentinel(b)) {
        (true, true) => return utf16::cmp(a.as_iri().expect("an IRI"), b.as_iri().expect("an IRI")),
        (true, false) => return Ordering::Less,
        (false, true) => return Ordering::Greater,
        (false, false) => {}
    }
    match (a, b) {
        (Term::Blank(x), Term::Blank(y)) => utf16::cmp(x, y),
        (Term::Iri(x), Term::Iri(y)) => utf16::cmp(x, y),
        (Term::Literal(x), Term::Literal(y)) => order.compare_literals(x, y),
        // Structurally, through this whole order: a triple term by its
        // components, a sequence element by element.
        (Term::Triple(x), Term::Triple(y)) => {
            let part = |a, b| compare(order, a, b);
            part(&x.subject, &y.subject).then_with(|| part(&x.predicate, &y.predicate)).then_with(|| part(&x.object, &y.object))
        }
        (Term::Sequence(x), Term::Sequence(y)) => {
            for (e1, e2) in x.iter().zip(y) {
                let c = match (e1, e2) {
                    // An empty slot ranks below every term.
                    (None, None) => Ordering::Equal,
                    (None, Some(_)) => Ordering::Less,
                    (Some(_), None) => Ordering::Greater,
                    (Some(t1), Some(t2)) => compare(order, t1, t2),
                };
                if c != Ordering::Equal {
                    return c;
                }
            }
            // A proper prefix comes first.
            x.len().cmp(&y.len())
        }
        _ => macro_kind(a).cmp(&macro_kind(b)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::term::RDF;
    use Ordering::*;

    /// The two orders, one after the other: what a test asks of one it asks of both.
    const BOTH: [TermOrder; 2] = [TermOrder::Fields, TermOrder::Timeline];

    fn lit(lexical: &str, datatype: &str) -> Term {
        Term::Literal(Literal::typed(lexical, format!("{XSD}{datatype}")))
    }

    fn lang(lexical: &str, tag: &str, d: Option<Direction>) -> Term {
        Term::Literal(Literal::lang(lexical, tag, d))
    }

    /// Asserts that `chain` is strictly ascending, every pair of it compared both ways.
    fn ascending(chain: &[Term]) {
        for (i, a) in chain.iter().enumerate() {
            for (j, b) in chain.iter().enumerate() {
                for order in BOTH {
                    assert_eq!(order.compare(a, b), i.cmp(&j), "{a} vs {b}, {order:?}");
                }
            }
        }
    }

    #[test]
    fn macro_kinds_and_sentinels() {
        ascending(&[
            Term::iri(DEFAULT_GRAPH),
            Term::iri(DEFAULT_GRAPH_NODE),
            Term::blank("b10"),
            Term::blank("b2"),
            Term::iri(""),
            Term::iri("http://ex/g1"),
            Term::iri("sib.png"),
            Term::iri("urn:a"),
            Term::Literal(Literal::simple("")),
            lit("zzz", "unknownThing"),
            Term::triple(Term::blank("b"), Term::iri("http://ex/p"), Term::iri("http://ex/o")),
            Term::triple(Term::iri("http://ex/s"), Term::iri("http://ex/p"), Term::iri("http://ex/o")),
            Term::triple(Term::iri("http://ex/s"), Term::iri("http://ex/p"), Term::Literal(Literal::simple("o"))),
            Term::Sequence(vec![]),
            Term::Sequence(vec![None]),
            Term::Sequence(vec![None, Some(Term::iri("http://ex/a"))]),
            Term::Sequence(vec![Some(Term::iri("http://ex/a"))]),
            Term::Sequence(vec![Some(Term::iri("http://ex/a")), None]),
            Term::Sequence(vec![Some(Term::Sequence(vec![]))]),
        ]);
    }

    #[test]
    fn appendix_a_literals() {
        // SPEC A.2: L1 to L18 in id order.
        ascending(&[
            Term::Literal(Literal::simple("in-bnode-graph")),
            Term::Literal(Literal::simple("plain")),
            Term::Literal(Literal::simple("typed")),
            lang("hello", "en", None),
            lang("hello", "en", Some(Direction::Ltr)),
            lang("hello", "en", Some(Direction::Rtl)),
            lang("hello", "en-US", None),
            lit("-7", "int"),
            lit("1.5", "double"),
            lit("2.5", "float"),
            lit("3.14", "decimal"),
            lit("42", "int"),
            lit("9000000000", "long"),
            lit("12345678901234567890123", "integer"),
            lit("true", "boolean"),
            lit("2024-01-02T03:04:05Z", "dateTime"),
            Term::Literal(Literal::typed("[1, 2, 3]", CDT_LIST)),
            Term::Literal(Literal::typed("{\"k\": 5}", CDT_MAP)),
        ]);
    }

    #[test]
    fn value_spaces_rank_as_the_specification_lists_them() {
        ascending(&[
            Term::Literal(Literal::simple("zzz")),
            lang("aaa", "en", None),
            lit("999", "integer"),
            lit("false", "boolean"),
            lit("---02", "gDay"),
            lit("--01", "gMonth"),
            lit("--01-02", "gMonthDay"),
            lit("2021", "gYear"),
            lit("2020-12Z", "gYearMonth"),
            lit("1999-01-01T00:00:00Z", "dateTime"),
            lit("1990-01-01", "date"),
            lit("00:00:00", "time"),
            lit("-P1D", "duration"),
            Term::Literal(Literal::typed("[]", CDT_LIST)),
            Term::Literal(Literal::typed("{}", CDT_MAP)),
            lit("0", "hexBinary"),
            lit("not a number", "int"),
        ]);
    }

    #[test]
    fn value_equal_terms_are_adjacent_and_distinct() {
        // By value, then lexical form, then datatype.
        ascending(&[
            lit("0.5", "decimal"),
            lit(" 1 ", "integer"),
            lit("+1", "integer"),
            lit("01", "integer"),
            lit("1", "byte"),
            lit("1", "decimal"),
            lit("1", "int"),
            lit("1", "integer"),
            lit("1.0", "decimal"),
            lit("1.0", "double"),
            lit("1.0", "float"),
            lit("1.00", "decimal"),
            lit("1E0", "double"),
            lit("1.5", "decimal"),
        ]);
        ascending(&[lit("0", "boolean"), lit("false", "boolean"), lit("1", "boolean"), lit("true", "boolean"), lit("TRUE", "boolean")]);
        ascending(&[lit("P1D", "duration"), lit("PT24H", "dayTimeDuration"), lit("PT24H", "duration"), lit("P1M", "duration")]);
    }

    #[test]
    fn language_tags_and_directions() {
        ascending(&[
            lang("apfel", "de-Latn-DE", None),
            lang("zebra", "en", None),
            lang("zebra", "en", Some(Direction::Ltr)),
            lang("zebra", "en", Some(Direction::Rtl)),
            lang("zebra", "en-GB", None),
            lang("zebra", "fr", None),
        ]);
        // A language-tagged literal against other spaces ranks as its space does, direction or not.
        for l in [lang("x", "en", None), lang("x", "en", Some(Direction::Ltr))] {
            assert_eq!(TermOrder::Fields.compare(&Term::Literal(Literal::simple("zzz")), &l), Less);
            assert_eq!(TermOrder::Fields.compare(&l, &lit("0", "integer")), Less);
        }
    }

    #[test]
    fn composites_are_ordered_by_text() {
        ascending(&[
            Term::Literal(Literal::typed("[1, 2]", CDT_LIST)),
            Term::Literal(Literal::typed("[1,2]", CDT_LIST)),
            Term::Literal(Literal::typed("[10]", CDT_LIST)),
            Term::Literal(Literal::typed("[5", CDT_LIST)),
            Term::Literal(Literal::typed("[9]", CDT_LIST)),
            Term::Literal(Literal::typed("{\"a\": 1}", CDT_MAP)),
        ]);
    }

    #[test]
    fn ill_formed_and_unknown_literals_come_last_by_lexical_form_then_datatype() {
        ascending(&[
            lit("5", "integer"),
            lit("-1", "unsignedInt"),
            lit("0", "positiveInteger"),
            lit("2147483648", "int"),
            lit("300", "byte"),
            lit("abc", "int"),
            lit("http://ex/x", "anyURI"),
            lit("tok", "token"),
            Term::Literal(Literal::typed("u", "http://ex/unknownType")),
            Term::Literal(Literal::typed("u", "relType")),
            Term::Literal(Literal::typed("x", format!("{RDF}XMLLiteral"))),
        ]);
    }

    #[test]
    fn the_order_is_antisymmetric_and_transitive_on_a_stress_set() {
        let mut terms = vec![
            lit("1", "int"),
            lit("1", "integer"),
            lit("1.0", "double"),
            lit("1.0", "float"),
            lit("1.00", "decimal"),
            lit("0.1", "decimal"),
            lit("0.1", "double"),
            lit("0.1", "float"),
            lit("NaN", "double"),
            lit("NaN", "float"),
            lit("INF", "float"),
            lit("-INF", "double"),
            lit("-0.0", "double"),
            lit("0", "integer"),
            lit("0.0", "decimal"),
            lit("1e400", "double"),
            lit("x", "double"),
            lit("2020-01-02T00:00:00", "dateTime"),
            lit("2020-01-02T08:00:00+14:00", "dateTime"),
            lit("2020-01-01T20:00:00Z", "dateTime"),
            lit("2020Z", "gYear"),
            lit("2020", "gYear"),
            lit("2020+05:00", "gYear"),
            lit("2020-12-31T20:00:00Z", "dateTime"),
            lit("2021", "gYear"),
            lit("2020-12Z", "gYearMonth"),
            lit("2020-12-31T23:59:59Z", "dateTime"),
            lit("2024-01-02", "date"),
            lit("2024-01-02Z", "date"),
            lit("2024-01-02+02:00", "date"),
            lit("03:04:05", "time"),
            lit("03:04:05Z", "time"),
            lit("23:00:00-02:00", "time"),
            lit("P1D", "duration"),
            lit("PT24H", "duration"),
            lit("P1M", "duration"),
            lit("P1M35D", "duration"),
            lit("P2M1D", "duration"),
            lit("P400D", "duration"),
            lit("P1Y", "duration"),
            lit("P1Y", "yearMonthDuration"),
            lit("P1D", "yearMonthDuration"),
            lit("2024-01-02", "dateTime"),
            lit("true", "boolean"),
            lit("1", "boolean"),
            lit("yes", "boolean"),
            Term::Literal(Literal::simple("1")),
            Term::Literal(Literal::simple("a😀")),
            Term::Literal(Literal::simple("a\u{e000}")),
            lit("a", "normalizedString"),
            lit("a", "token"),
            Term::Literal(Literal::simple("a")),
            lang("a", "en", None),
            lang("a", "EN", None),
            lang("a", "en", Some(Direction::Ltr)),
            lang("a", "en", Some(Direction::Rtl)),
            lang("a", "en-GB", None),
            lang("b", "en", Some(Direction::Ltr)),
            Term::Literal(Literal::typed("[9]", CDT_LIST)),
            Term::Literal(Literal::typed("[10]", CDT_LIST)),
            Term::Literal(Literal::typed("[5", CDT_LIST)),
            Term::Literal(Literal::typed("{}", CDT_MAP)),
            Term::iri("http://ex/a"),
            Term::blank("b1"),
            Term::iri(DEFAULT_GRAPH),
        ];
        let inner = Term::triple(Term::iri("http://ex/a"), Term::iri("http://ex/b"), lang("lit", "en", Some(Direction::Rtl)));
        terms.push(Term::triple(Term::iri("http://ex/a"), Term::iri("http://ex/b"), lang("lit", "en", Some(Direction::Ltr))));
        terms.push(Term::triple(Term::iri("http://ex/a"), Term::iri("http://ex/b"), inner.clone()));
        terms.push(inner);
        terms.push(Term::Sequence(vec![Some(lit("1", "int")), None]));
        terms.push(Term::Sequence(vec![Some(lit("1", "integer"))]));
        for order in BOTH {
            is_total(order, &terms);
        }
    }

    /// Asserts that `order` is a total order on `terms`.
    fn is_total(order: TermOrder, terms: &[Term]) {
        let compare = |a: &Term, b: &Term| order.compare(a, b);
        for a in terms {
            assert_eq!(compare(a, a), Equal, "{a}");
            for b in terms {
                let ab = compare(a, b);
                assert_eq!(ab, compare(b, a).reverse(), "{a} vs {b}");
                assert_eq!(ab == Equal, a == b, "only the same term compares equal: {a} vs {b}");
                for c in terms {
                    if ab == Less && compare(b, c) == Less {
                        assert_eq!(compare(a, c), Less, "{a} < {b} < {c}");
                    }
                }
            }
        }
        // And so a sort does not depend on the order it is given.
        let mut sorted = terms.to_vec();
        sorted.sort_by(compare);
        let mut reversed: Vec<Term> = terms.iter().rev().cloned().collect();
        reversed.sort_by(compare);
        assert_eq!(sorted, reversed);
    }
}
