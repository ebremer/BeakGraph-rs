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
//! ([`Recent`]), in the order they were given.

use std::cmp::Ordering;
use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

use oxrdf as ox;
use spareval::QueryEvaluator;
use spargebra::Query;
use spargebra::algebra::{Expression, Function};
use spargebra::term::{Literal, NamedNode};

use super::walk;
use crate::order::temporal::{Calendar, CalendarKind, Duration, Relation};
use crate::order::{Value, typed_value_of};

/// Whether both arguments are dates, times or durations Jena reads.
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

/// The dates, times and durations expressions were given last, by the value
/// they were given as and as stored, the latest last.
pub(super) type Recent = Arc<Mutex<VecDeque<(spareval::ExpressionTerm, ox::Term)>>>;

/// Keeps `stored`, given to an expression as `value`, if it is a date, time or duration.
pub(super) fn record(recent: &Recent, value: &spareval::ExpressionTerm, stored: &ox::Literal) {
    let local = stored.datatype().as_str().strip_prefix("http://www.w3.org/2001/XMLSchema#").unwrap_or("");
    if !matches!(local.as_bytes().first(), Some(b'd' | b't' | b'g')) || local == "decimal" || local == "double" || local == "token" {
        return;
    }
    if let Ok(mut recent) = recent.lock() {
        if recent.len() == RECENT {
            recent.pop_front();
        }
        recent.push_back((value.clone(), stored.clone().into()));
    }
}

/// The operands of a call as written: each found among the terms given last,
/// the last operand latest, or a constant passed under [`AS`]; as given otherwise.
fn as_written(args: &[ox::Term], recent: &Recent) -> Vec<ox::Term> {
    let recent = recent.lock().map(|r| r.clone()).unwrap_or_default();
    let mut end = recent.len();
    let mut out: Vec<ox::Term> = args.to_vec();
    for (i, arg) in args.iter().enumerate().rev() {
        if let ox::Term::Literal(l) = arg {
            if let Some(datatype) = l.datatype().as_str().strip_prefix(AS) {
                out[i] = ox::Literal::new_typed_literal(l.value(), ox::NamedNode::new_unchecked(datatype)).into();
                continue;
            }
        }
        let value = spareval::ExpressionTerm::from(arg.clone());
        if let Some(k) = (0..end).rev().find(|&k| recent[k].0 == value) {
            out[i] = recent[k].1.clone();
            end = k;
        }
    }
    out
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
    fn same_value(&self, other: &Temporal) -> Option<bool> {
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
fn same_value_as_term(a: &Temporal, at: &ox::Term, b: &ox::Term) -> Option<bool> {
    if at == b {
        return Some(true);
    }
    if let Some(b) = Temporal::of(b) {
        return a.same_value(&b);
    }
    match b {
        ox::Term::Literal(l) if l.language().is_none() => {
            let known = !matches!(typed_value_of(l.datatype().as_str(), l.value()), Value::Unknown);
            known.then_some(false)
        }
        _ => Some(false),
    }
}

/// Rewrites the comparisons of `query` (see the module's documentation);
/// says whether it rewrote one.
pub(super) fn query(query: &mut Query) -> bool {
    let mut any = false;
    walk::patterns(walk::pattern_of(query), &mut |p| {
        walk::own_expressions(p, &mut |e| walk::expressions(e, &mut |e| rewrite(e, &mut any)))
    });
    any
}

/// Whether `e` is a constant that is not a date, time or duration Jena
/// reads: it cannot meet a pair of them.
fn never_temporal(e: &Expression) -> bool {
    match e {
        Expression::NamedNode(_) => true,
        Expression::Literal(l) => {
            let t: ox::Term = l.clone().into();
            Temporal::of(&t).is_none()
        }
        _ => false,
    }
}

fn call(name: &str, args: Vec<Expression>) -> Expression {
    Expression::FunctionCall(Function::Custom(NamedNode::new_unchecked(name)), args)
}

/// Rewrites `e`, if it is a comparison.
fn rewrite(e: &mut Expression, any: &mut bool) {
    let (name, a, b) = match e {
        Expression::Equal(a, b) => (EQUAL, a, b),
        Expression::Less(a, b) => (LESS, a, b),
        Expression::LessOrEqual(a, b) => (LESS_OR_EQUAL, a, b),
        Expression::Greater(a, b) => (GREATER, a, b),
        Expression::GreaterOrEqual(a, b) => (GREATER_OR_EQUAL, a, b),
        Expression::In(a, list) => {
            if never_temporal(a) || list.iter().all(never_temporal) {
                return;
            }
            let mut args = vec![operand(a)];
            args.extend(list.iter().map(operand));
            let original = std::mem::replace(e, Expression::Literal(Literal::from(false)));
            *e = Expression::If(Box::new(call(TEMPORAL_IN, args.clone())), Box::new(call(IN, args)), Box::new(original));
            *any = true;
            return;
        }
        _ => return,
    };
    if never_temporal(a) || never_temporal(b) || impure(a) || impure(b) {
        return;
    }
    let args = vec![operand(a), operand(b)];
    let original = std::mem::replace(e, Expression::Literal(Literal::from(false)));
    *e = Expression::If(Box::new(call(TEMPORAL, args.clone())), Box::new(call(name, args)), Box::new(original));
    *any = true;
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
    fn both(args: &[ox::Term]) -> Option<(Temporal, Temporal, bool)> {
        match args {
            [a, b] => Some((Temporal::of(a)?, Temporal::of(b)?, a == b)),
            _ => None,
        }
    }
    fn order(args: &[ox::Term], accept: fn(Ordering) -> bool) -> Option<ox::Term> {
        let (a, b, same) = both(args)?;
        let order = if same { Some(Ordering::Equal) } else { a.compare(&b) };
        boolean(accept(order?))
    }
    let mut evaluator = evaluator;
    type Accept = fn(Ordering) -> bool;
    let comparisons: [(&str, Accept); 4] =
        [(LESS, Ordering::is_lt), (LESS_OR_EQUAL, Ordering::is_le), (GREATER, Ordering::is_gt), (GREATER_OR_EQUAL, Ordering::is_ge)];
    for (name, accept) in comparisons {
        let recent = Arc::clone(recent);
        evaluator = evaluator.with_custom_function(NamedNode::new_unchecked(name), move |args| order(&as_written(args, &recent), accept));
    }
    let (r1, r2, r3, r4) = (Arc::clone(recent), Arc::clone(recent), Arc::clone(recent), Arc::clone(recent));
    evaluator
        .with_custom_function(NamedNode::new_unchecked(TEMPORAL), move |args| boolean(both(&as_written(args, &r1)).is_some()))
        .with_custom_function(NamedNode::new_unchecked(TEMPORAL_IN), move |args| {
            let args = as_written(args, &r2);
            let (first, rest) = args.split_first()?;
            boolean(Temporal::of(first).is_some() && rest.iter().any(|t| Temporal::of(t).is_some()))
        })
        .with_custom_function(NamedNode::new_unchecked(EQUAL), move |args| {
            let (a, b, same) = both(&as_written(args, &r3))?;
            boolean(same || a.same_value(&b)?)
        })
        .with_custom_function(NamedNode::new_unchecked(IN), move |args| {
            // `E_OneOf`: true at the first item equal, else an error if one was, else false.
            let args = as_written(args, &r4);
            let (first, rest) = args.split_first()?;
            let a = Temporal::of(first)?;
            let mut error = false;
            for item in rest {
                match same_value_as_term(&a, first, item) {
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
