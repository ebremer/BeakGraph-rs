//! Dates, times and durations compared as Jena compares them, where
//! `spareval` compares them as `oxsdatatypes` does.
//!
//! Jena reads them with its copy of Xerces' classes ([`crate::order::temporal`])
//! and compares two of one value space by XML Schema's partial order
//! (`XSDFuncOp.compareDateTime` with `StrictDateTimeFO` off): a date with a
//! timezone at its UTC date, a value with a timezone against one without
//! indeterminate within fourteen hours. Date-times and the `g*` types are one
//! space, but `<` and the sort's value comparison take only two of one
//! datatype; equality takes any two of the space, and a field one has and
//! the other lacks is indeterminate. Durations are compared by the fields
//! they set - two day-time durations by length, two year-month ones by
//! months, two that set both at XML Schema's four test points - and two of
//! different kinds are equal only when both are zero
//! (`XSDDuration.durationCompare`). An indeterminate comparison is an error
//! to `=` and `<`, and to the sort a reason to compare syntax.
//!
//! [`query`] rewrites each comparison that may meet two such values,
//! `a op b`, into `IF(TEMPORAL(a, b), op'(a, b), a op b)`: the two operands are
//! read twice, and the comparison is `spareval`'s for any other pair. Jena
//! reads a value by the fields its lexical form sets (`P0Y` is a year-month
//! duration, `PT0S` a day-time one), and `spareval` hands a function the
//! canonical form of a value it parsed, so the functions take each operand as
//! written: a constant passed under a datatype `spareval` does not parse
//! ([`AS`]), a variable's term found among those expressions were given last
//! ([`Recent`]), in the order they were given. Where each operand is a cast to one
//! of the types or a constant of one, `op'(a, b)` is all, and reads each once.
//! A value given is recorded once
//! a stored term with the term `spareval` hands a function for it and its
//! value as Jena reads it, so that a call finds it by the term and compares
//! without reading it again.

use std::cmp::Ordering;
use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex};

use oxrdf as ox;
use spareval::QueryEvaluator;
use spargebra::Query;
use spargebra::algebra::{Expression, Function};
use spargebra::term::{Literal, NamedNode};

use super::walk;
use crate::order::temporal::{Calendar, CalendarKind, Duration, Relation};
use crate::order::{Value, typed_value_of};

/// Whether both arguments are dates, times or durations Jena reads. The other functions here begin with it.
const TEMPORAL: &str = "urn:x-beakgraph:temporal";
/// Whether the first argument is one and so is one of the others (`IN`).
const TEMPORAL_IN: &str = "urn:x-beakgraph:temporal-in";
const EQUAL: &str = "urn:x-beakgraph:temporal-equal";
const LESS: &str = "urn:x-beakgraph:temporal-less";
const LESS_OR_EQUAL: &str = "urn:x-beakgraph:temporal-less-or-equal";
const GREATER: &str = "urn:x-beakgraph:temporal-greater";
const GREATER_OR_EQUAL: &str = "urn:x-beakgraph:temporal-greater-or-equal";
const IN: &str = "urn:x-beakgraph:temporal-in-list";
/// The prefix of the datatype a constant operand is passed under, the
/// datatype it was written with after it.
const AS: &str = "urn:x-beakgraph:as:";

/// How many of the dates, times and durations given last are kept.
const RECENT: usize = 8;

/// A date, time or duration given to an expression: the term `spareval`
/// hands a function for it, the term as stored, and its value as Jena reads it.
pub(super) struct Recorded {
    given: ox::Term,
    stored: ox::Term,
    value: Option<Temporal>,
}

/// The dates, times and durations expressions were given last, the latest last.
pub(super) type Recent = Arc<Mutex<VecDeque<Arc<Recorded>>>>;

/// What [`record`] keeps of `stored`, given to an expression as `value`: none
/// if it is not a date, time or duration.
pub(super) fn recorded(value: &spareval::ExpressionTerm, stored: &ox::Literal) -> Option<Arc<Recorded>> {
    let local = stored.datatype().as_str().strip_prefix("http://www.w3.org/2001/XMLSchema#").unwrap_or("");
    if !matches!(local.as_bytes().first(), Some(b'd' | b't' | b'g')) || local == "decimal" || local == "double" || local == "token" {
        return None;
    }
    let stored: ox::Term = stored.clone().into();
    Some(Arc::new(Recorded { given: value.clone().into(), value: Temporal::of(&stored), stored }))
}

/// Keeps `recorded` among the values given last.
pub(super) fn record(recent: &Recent, recorded: Arc<Recorded>) {
    if let Ok(mut recent) = recent.lock() {
        if recent.len() == RECENT {
            recent.pop_front();
        }
        recent.push_back(recorded);
    }
}

/// An operand of a call as written, and its value as Jena reads it.
enum Operand {
    Recorded(Arc<Recorded>),
    Read(ox::Term, Option<Arc<Temporal>>),
}

impl Operand {
    fn term(&self) -> &ox::Term {
        match self {
            Operand::Recorded(r) => &r.stored,
            Operand::Read(t, _) => t,
        }
    }

    fn value(&self) -> Option<&Temporal> {
        match self {
            Operand::Recorded(r) => r.value.as_ref(),
            Operand::Read(_, v) => v.as_deref(),
        }
    }
}

/// The values of the terms a call reads that were not given as recorded -
/// constants, mostly, read again each row otherwise.
type Read = Arc<Mutex<HashMap<ox::Term, Option<Arc<Temporal>>>>>;

/// The terms [`Read`] keeps at most.
const READ: usize = 4096;

/// The operands of a call as written: each found among the values given
/// last, the last operand latest, or a constant passed under [`AS`]; as given
/// otherwise.
fn as_written(args: &[ox::Term], recent: &Recent, read: &Read) -> Vec<Operand> {
    let mut out: Vec<Option<Operand>> = args.iter().map(|_| None).collect();
    if let Ok(recent) = recent.lock() {
        let mut end = recent.len();
        for (i, arg) in args.iter().enumerate().rev() {
            if matches!(arg, ox::Term::Literal(l) if l.datatype().as_str().starts_with(AS)) {
                continue;
            }
            if let Some(k) = (0..end).rev().find(|&k| recent[k].given == *arg) {
                out[i] = Some(Operand::Recorded(Arc::clone(&recent[k])));
                end = k;
            }
        }
    }
    args.iter()
        .zip(out)
        .map(|(arg, found)| {
            found.unwrap_or_else(|| {
                let term = match arg {
                    ox::Term::Literal(l) => match l.datatype().as_str().strip_prefix(AS) {
                        Some(datatype) => ox::Literal::new_typed_literal(l.value(), ox::NamedNode::new_unchecked(datatype)).into(),
                        None => arg.clone(),
                    },
                    _ => arg.clone(),
                };
                let mut read = read.lock().unwrap_or_else(|e| e.into_inner());
                let value = match read.get(&term) {
                    Some(v) => v.clone(),
                    None => {
                        let v = Temporal::of(&term).map(Arc::new);
                        if read.len() >= READ {
                            read.clear();
                        }
                        read.insert(term.clone(), v.clone());
                        v
                    }
                };
                Operand::Read(term, value)
            })
        })
        .collect()
}

/// `e` as an operand of the functions: a typed constant under [`AS`].
fn operand(e: &Expression) -> Expression {
    match e {
        Expression::Literal(l) if l.language().is_none() && l.datatype().as_str() != "http://www.w3.org/2001/XMLSchema#string" => {
            Expression::Literal(Literal::new_typed_literal(l.value(), NamedNode::new_unchecked(format!("{AS}{}", l.datatype().as_str()))))
        }
        other => other.clone(),
    }
}

/// Jena's value spaces of the temporal values.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Space {
    DateTime,
    Date,
    Time,
}

/// A date, time or duration as Jena reads it.
pub(super) enum Temporal {
    Calendar { space: Space, datatype: Box<str>, value: Calendar },
    Duration(Duration),
}

impl Temporal {
    /// The value of `t`, if it is a well-formed literal of one of the types.
    pub(super) fn of(t: &ox::Term) -> Option<Temporal> {
        let ox::Term::Literal(l) = t else { return None };
        if l.language().is_some() {
            return None;
        }
        let datatype = l.datatype().as_str();
        let calendar =
            |space, kind, value: Calendar| Temporal::Calendar { space, datatype: datatype.into(), value: value.for_comparison(kind) };
        Some(match typed_value_of(datatype, l.value()) {
            Value::Instant(kind, c) => calendar(Space::DateTime, kind, c),
            Value::Date(c) => calendar(Space::Date, CalendarKind::Date, c),
            Value::Time(c) => calendar(Space::Time, CalendarKind::Time, c),
            Value::Duration(d) => Temporal::Duration(d),
            _ => return None,
        })
    }

    /// `NVCompare.compareByValue`: the order of two values, `None` where Jena
    /// finds them not comparable - an error to `<`, a tie to the sort.
    pub(super) fn compare(&self, other: &Temporal) -> Option<Ordering> {
        match (self, other) {
            (Temporal::Calendar { space: s1, datatype: d1, value: a }, Temporal::Calendar { space: s2, datatype: d2, value: b }) => {
                (s1 == s2 && d1 == d2).then(|| a.xsd_cmp(b)).flatten()
            }
            (Temporal::Duration(a), Temporal::Duration(b)) => match a.jena_cmp(b) {
                Relation::Less => Some(Ordering::Less),
                Relation::Greater => Some(Ordering::Greater),
                // Two zeros, one of days and one of months: equal, but Jena
                // makes it indeterminate (`compareByValue$`).
                Relation::Equal if a.class() != b.class() => None,
                Relation::Equal => Some(Ordering::Equal),
                Relation::Indeterminate | Relation::Unequal => None,
            },
            _ => None,
        }
    }

    /// `NVCompare.sameValueAs`: `None` where Jena raises an error.
    pub(super) fn same_value(&self, other: &Temporal) -> Option<bool> {
        match (self, other) {
            (Temporal::Calendar { space: s1, value: a, .. }, Temporal::Calendar { space: s2, value: b, .. }) => {
                if s1 != s2 {
                    return Some(false);
                }
                a.xsd_cmp(b).map(|o| o == Ordering::Equal)
            }
            (Temporal::Duration(a), Temporal::Duration(b)) => match a.jena_cmp(b) {
                Relation::Indeterminate => None,
                relation => Some(relation == Relation::Equal),
            },
            // Spaces known to be apart.
            _ => Some(false),
        }
    }
}

/// `sameValueAs` of a temporal value and any term: a literal of a datatype
/// Jena does not know (or not in its lexical space) is an error, any other
/// term of another space unequal.
fn same_value_as_term(a: &Temporal, at: &ox::Term, b: &Operand) -> Option<bool> {
    if at == b.term() {
        return Some(true);
    }
    if let Some(b) = b.value() {
        return a.same_value(b);
    }
    match b.term() {
        ox::Term::Literal(l) if l.language().is_none() => {
            let known = !matches!(typed_value_of(l.datatype().as_str(), l.value()), Value::Unknown);
            known.then_some(false)
        }
        _ => Some(false),
    }
}

/// Rewrites the comparisons of `query` (see the module's documentation);
/// says whether it rewrote one. An error where they are so many within one
/// another that it would not end.
pub(super) fn query(query: &mut Query) -> crate::Result<bool> {
    let mut any = false;
    let mut copies = walk::Copies::of_a_query();
    let mut refused = false;
    walk::patterns(walk::pattern_of(query), &mut |p| {
        walk::own_expressions(p, &mut |e| walk::expressions(e, &mut |e| refused |= !refused && !rewrite(e, &mut any, &mut copies)))
    });
    if refused { Err(walk::Copies::refused()) } else { Ok(any) }
}

/// Whether `e` is no date, time or duration Jena reads, whatever its
/// variables are - another constant, a comparison, what a function gives that
/// gives none: it cannot meet a pair of them.
fn never_temporal(e: &Expression) -> bool {
    match e {
        Expression::NamedNode(_) => true,
        Expression::Literal(l) => {
            let t: ox::Term = l.clone().into();
            Temporal::of(&t).is_none()
        }
        Expression::Or(..)
        | Expression::And(..)
        | Expression::Equal(..)
        | Expression::SameTerm(..)
        | Expression::Greater(..)
        | Expression::GreaterOrEqual(..)
        | Expression::Less(..)
        | Expression::LessOrEqual(..)
        | Expression::In(..)
        | Expression::Not(_)
        | Expression::Exists(_)
        | Expression::Bound(_) => true,
        // A comparison rewritten is one of these, of comparisons.
        Expression::If(_, then, otherwise) => never_temporal(then) && never_temporal(otherwise),
        Expression::Coalesce(list) => list.iter().all(never_temporal),
        Expression::FunctionCall(Function::Custom(f), args) => {
            let name = f.as_str();
            name.starts_with(TEMPORAL)
                || super::seq::gives_plain(name)
                || super::stored::gives_plain(name)
                || super::stored::gives_field(name)
                || super::wide::gives_plain(name)
                || (super::numeric::computes_of_two(name) && args.first().is_none_or(never_temporal))
        }
        Expression::FunctionCall(f, _) => walk::gives_plain(f),
        _ => false,
    }
}

/// Whether `e` gives a date, a time or a duration, or is an error: such a
/// constant, or a cast to one of their types.
fn always_temporal(e: &Expression) -> bool {
    match e {
        Expression::Literal(l) => Temporal::of(&l.clone().into()).is_some(),
        e => super::stored::casts_to_temporal(e),
    }
}

fn call(name: &str, args: Vec<Expression>) -> Expression {
    Expression::FunctionCall(Function::Custom(NamedNode::new_unchecked(name)), args)
}

/// Rewrites `e`, if it is a comparison; says whether there was room to.
fn rewrite(e: &mut Expression, any: &mut bool, copies: &mut walk::Copies) -> bool {
    let (name, a, b) = match e {
        Expression::Equal(a, b) => (EQUAL, a, b),
        Expression::Less(a, b) => (LESS, a, b),
        Expression::LessOrEqual(a, b) => (LESS_OR_EQUAL, a, b),
        Expression::Greater(a, b) => (GREATER, a, b),
        Expression::GreaterOrEqual(a, b) => (GREATER_OR_EQUAL, a, b),
        Expression::In(a, list) => {
            if never_temporal(a) || list.iter().all(never_temporal) {
                return true;
            }
            if !copies.take(a) || !list.iter_mut().all(|e| copies.take(e)) {
                return false;
            }
            let mut args = vec![operand(a)];
            args.extend(list.iter().map(operand));
            let original = std::mem::replace(e, Expression::Literal(Literal::from(false)));
            *e = Expression::If(Box::new(call(TEMPORAL_IN, args.clone())), Box::new(call(IN, args)), Box::new(original));
            *any = true;
            return true;
        }
        _ => return true,
    };
    if never_temporal(a) || never_temporal(b) || impure(a) || impure(b) {
        return true;
    }
    if !copies.take(a) || !copies.take(b) {
        return false;
    }
    let args = vec![operand(a), operand(b)];
    if always_temporal(a) && always_temporal(b) {
        *e = call(name, args);
        *any = true;
        return true;
    }
    let original = std::mem::replace(e, Expression::Literal(Literal::from(false)));
    *e = Expression::If(Box::new(call(TEMPORAL, args.clone())), Box::new(call(name, args)), Box::new(original));
    *any = true;
    true
}

/// Whether evaluating `e` twice could give two values, or cost much.
fn impure(e: &mut Expression) -> bool {
    let mut found = matches!(e, Expression::Exists(_))
        || matches!(e, Expression::FunctionCall(Function::Rand | Function::Uuid | Function::StrUuid | Function::BNode, _));
    walk::children(e, &mut |c| found |= impure(c));
    found
}

/// Registers the functions [`query`] calls, reading variables' terms from `recent`.
pub(super) fn with_functions(evaluator: QueryEvaluator, recent: &Recent) -> QueryEvaluator {
    fn boolean(b: bool) -> Option<ox::Term> {
        Some(ox::Term::from(ox::Literal::from(b)))
    }
    fn both(args: &[Operand]) -> Option<(&Temporal, &Temporal, bool)> {
        match args {
            [a, b] => Some((a.value()?, b.value()?, a.term() == b.term())),
            _ => None,
        }
    }
    fn order(args: &[Operand], accept: fn(Ordering) -> bool) -> Option<ox::Term> {
        let (a, b, same) = both(args)?;
        let order = if same { Some(Ordering::Equal) } else { a.compare(b) };
        boolean(accept(order?))
    }
    let read = Read::default();
    let mut evaluator = evaluator;
    type Accept = fn(Ordering) -> bool;
    let comparisons: [(&str, Accept); 4] =
        [(LESS, Ordering::is_lt), (LESS_OR_EQUAL, Ordering::is_le), (GREATER, Ordering::is_gt), (GREATER_OR_EQUAL, Ordering::is_ge)];
    for (name, accept) in comparisons {
        let (recent, read) = (Arc::clone(recent), Arc::clone(&read));
        evaluator =
            evaluator.with_custom_function(NamedNode::new_unchecked(name), move |args| order(&as_written(args, &recent, &read), accept));
    }
    let (r1, r2, r3, r4) = (Arc::clone(recent), Arc::clone(recent), Arc::clone(recent), Arc::clone(recent));
    let (d1, d2, d3, d4) = (Arc::clone(&read), Arc::clone(&read), Arc::clone(&read), read);
    evaluator
        .with_custom_function(NamedNode::new_unchecked(TEMPORAL), move |args| boolean(both(&as_written(args, &r1, &d1)).is_some()))
        .with_custom_function(NamedNode::new_unchecked(TEMPORAL_IN), move |args| {
            let args = as_written(args, &r2, &d2);
            let (first, rest) = args.split_first()?;
            boolean(first.value().is_some() && rest.iter().any(|t| t.value().is_some()))
        })
        .with_custom_function(NamedNode::new_unchecked(EQUAL), move |args| {
            let args = as_written(args, &r3, &d3);
            let [a, b] = args.as_slice() else { return None };
            // A cast may give what is of its type by name alone, `"-044"^^xsd:gYear`: equal to itself.
            if a.term() == b.term() {
                return boolean(true);
            }
            boolean(a.value()?.same_value(b.value()?)?)
        })
        .with_custom_function(NamedNode::new_unchecked(IN), move |args| {
            // `E_OneOf`: true at the first item equal, else an error if one was, else false.
            let args = as_written(args, &r4, &d4);
            let (first, rest) = args.split_first()?;
            let a = first.value()?;
            let mut error = false;
            for item in rest {
                match same_value_as_term(a, first.term(), item) {
                    Some(true) => return boolean(true),
                    Some(false) => {}
                    None => error = true,
                }
            }
            if error { None } else { boolean(false) }
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn t(lexical: &str, local: &str) -> Temporal {
        let term: ox::Term =
            ox::Literal::new_typed_literal(lexical, ox::NamedNode::new_unchecked(format!("http://www.w3.org/2001/XMLSchema#{local}")))
                .into();
        Temporal::of(&term).unwrap_or_else(|| panic!("{lexical} is a {local}"))
    }

    #[test]
    fn compares_as_jena() {
        use Ordering::*;
        // A date with a timezone at its UTC date.
        assert_eq!(t("2020-01-01+05:00", "date").same_value(&t("2019-12-31Z", "date")), Some(true));
        // Within fourteen hours, one with a timezone and one without are indeterminate.
        assert_eq!(t("2020-01-01T00:00:00", "dateTime").compare(&t("2020-01-01T14:00:00Z", "dateTime")), None);
        assert_eq!(t("2020-01-01T00:00:00", "dateTime").compare(&t("2020-01-01T14:00:01Z", "dateTime")), Some(Less));
        // A month and 32 days are of two kinds.
        assert_eq!(t("P1M", "duration").compare(&t("P32D", "duration")), None);
        assert_eq!(t("P1Y", "duration").compare(&t("P11M", "yearMonthDuration")), Some(Greater));
        assert_eq!(t("P1D", "duration").compare(&t("PT23H", "dayTimeDuration")), Some(Greater));
        // Two that set both kinds of field: without seconds, equal where they
        // meet from 1970-02-01; else at the four test points.
        assert_eq!(t("P1M2D", "duration").compare(&t("P0M30D", "duration")), Some(Equal));
        assert_eq!(t("P1M2DT0S", "duration").compare(&t("P0M30DT0S", "duration")), None);
        assert_eq!(t("P1M2DT0S", "duration").compare(&t("P0M28DT0S", "duration")), Some(Greater));
        // Hour 24 is the next day's midnight, and the start of a time's day.
        assert_eq!(t("24:00:00", "time").same_value(&t("00:00:00", "time")), Some(true));
        assert_eq!(t("2020-01-01T24:00:00Z", "dateTime").same_value(&t("2020-01-02T00:00:00Z", "dateTime")), Some(true));
        // Two of the date-time space but of different datatypes: equality tries, order does not.
        assert_eq!(t("2020", "gYear").compare(&t("2020-01-01T00:00:00Z", "dateTime")), None);
        assert_eq!(t("2020", "gYear").same_value(&t("2020-01-01T00:00:00Z", "dateTime")), None);
        assert_eq!(t("9999", "gYear").compare(&t("10000", "gYear")), Some(Less));
    }
}
