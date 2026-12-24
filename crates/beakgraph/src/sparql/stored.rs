//! The stored term where Jena keeps it.
//!
//! `spareval` works on values and gives values back: `MAX` of `"42"^^xsd:int`
//! values is the integer 42, written `"42"^^xsd:integer`. Jena keeps the term
//! it was given - for `MIN`, `MAX` and `SAMPLE`, for `SUM` of one value, for unary `+`
//! (`+"3"^^xsd:decimal` is `"3"`), for a cast to the datatype a literal has
//! (`xsd:boolean("0"^^xsd:boolean)` is `"0"`) - and a cast it makes by
//! lexical form keeps that form (`xsd:double("+33.3300")` is
//! `"+33.3300"^^xsd:double`, `xsd:float(1)` is `"1"^^xsd:float`;
//! `CastXSD.castByLex`). [`query`] rewrites a query so that it gives those:
//!
//! - `MIN`, `MAX` and `SAMPLE` become aggregates of their own ([`MIN`],
//!   [`MAX`], [`SAMPLE`]), which compare terms as Jena's `AccMin` and
//!   `AccMax` do - by `ORDER BY`'s comparison, one value after the other, the
//!   first of equals kept - and give the stored term of the one they choose;
//! - `SUM` of one value is that value's term in Jena (`AccSum` adds from the
//!   second on): `numeric.rs` makes `SUM` an aggregate of its own;
//! - unary `+` of a variable or a constant becomes `IF(isNumeric(e), e, ?none)`,
//!   which `spareval` evaluates to `e` itself;
//! - a cast to `xsd:integer`, `decimal`, `float`, `double` or `boolean` whose
//!   value is a `BIND`'s or a `SELECT`'s result - the expression, or an `IF`
//!   or `COALESCE` branch that leads to it - becomes
//!   `IF(KEEPS(e, T), CAST(e, T), T(e))`: [`CAST`] where Jena keeps a term or a
//!   lexical form ([`KEEPS`] says where), the cast as before where Jena
//!   computes the value too;
//! - `STR` of such a cast, anywhere, becomes `IF(KEEPS(e, T), LEXICAL(e, T),
//!   STR(T(e)))`: [`LEXICAL`] is the lexical form [`CAST`] keeps
//!   (`STR(xsd:double("+33.3300"))` is `"+33.3300"`). Elsewhere inside a larger
//!   expression a cast is left as it is: only its value counts there;
//! - what is given to `SEQ` (SPARQL-array) goes as the term it is: a sequence
//!   holds terms, and `"42"^^xsd:int` stays one. So does the object of a triple
//!   term that is such an argument, or the value of a `BIND` or a `SELECT`. A
//!   variable's term is kept ([`KEEP`]), as a cast's is, and a literal written
//!   in the query is given a datatype that says its own ([`WRITTEN`]);
//!   an `IF` or a `COALESCE` gives what its branches do.
//!
//! A term kept goes back to the evaluator as a literal of the datatype
//! [`KEPT`], which nothing in it reads, and the dataset makes it the term
//! again when it is bound ([`Kept`]): `spareval` would make the term it is
//! given a value again. One given to `SEQ` is read when `SEQ` has all its
//! arguments, so each argument has a place of its own to keep it in.

use std::cmp::Ordering;
use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex};

use oxrdf as ox;
use spareval::{AggregateFunctionAccumulator, QueryEvaluator};
use spargebra::Query;
use spargebra::algebra::{AggregateExpression, AggregateFunction, Expression, Function, GraphPattern};
use spargebra::term::Variable;

use super::{ExactSlot, exact_literal, exact_term, walk};
use crate::order::number;

/// The aggregate `MIN` is made into.
pub(super) const MIN: &str = "urn:x-beakgraph:min";
/// The aggregate `MAX` is made into.
pub(super) const MAX: &str = "urn:x-beakgraph:max";
/// The aggregate `SAMPLE` is made into.
pub(super) const SAMPLE: &str = "urn:x-beakgraph:sample";
/// `KEEPS(e, T)`: whether Jena's cast of `e` to `T` keeps a term or a lexical
/// form, which [`CAST`] then gives.
pub(super) const KEEPS: &str = "urn:x-beakgraph:keeps";
/// `CAST(e, T)`: Jena's cast of `e` to `T`, where [`KEEPS`] holds.
pub(super) const CAST: &str = "urn:x-beakgraph:cast";
/// `LEXICAL(e, T)`: the lexical form of [`CAST`]'s literal, a string.
pub(super) const LEXICAL: &str = "urn:x-beakgraph:lexical";
/// `KEEP(e, n)`: the term `e` was given as, kept in the place `n` ([`kept`]).
pub(super) const KEEP: &str = "urn:x-beakgraph:keep";
/// The datatype of a kept term's stand-in: its lexical form is the number or
/// the place [`Kept`] holds it by.
pub(super) const KEPT: &str = "urn:x-beakgraph:kept";
/// What begins the datatype of a literal written in the query where its term
/// counts and not its value: its own datatype follows, for `spareval` reads
/// `"01"^^xsd:integer` as 1.
const WRITTEN: &str = "urn:x-beakgraph:written:";
/// The datatype of what stands for no value in [`SAMPLE`]'s argument.
const NONE: &str = "urn:x-beakgraph:none";

/// The variable whose values [`SAMPLE`]'s argument `e` passes on, as
/// [`query`] makes it from `SAMPLE(?v)`; `None` for any other.
pub(super) fn sampled(e: &Expression) -> Option<&Variable> {
    match e {
        Expression::Coalesce(list) => match list.as_slice() {
            [Expression::Variable(v), Expression::Literal(l)] if l.datatype().as_str() == NONE => Some(v),
            _ => None,
        },
        _ => None,
    }
}

const XSD: &str = "http://www.w3.org/2001/XMLSchema#";

/// The casts rewritten, by their local names: those whose lexical forms
/// Jena may keep - numbers, booleans, dates, times and durations.
const CASTS: [&str; 16] = [
    "integer",
    "decimal",
    "float",
    "double",
    "boolean",
    "dateTime",
    "date",
    "time",
    "gYear",
    "gYearMonth",
    "gMonth",
    "gMonthDay",
    "gDay",
    "duration",
    "dayTimeDuration",
    "yearMonthDuration",
];

/// The temporal ones among [`CASTS`].
fn temporal(local: &str) -> bool {
    !matches!(local, "integer" | "decimal" | "float" | "double" | "boolean")
}

/// `STRING(e)`: Jena's cast of `e` to `xsd:string` (`CastXSD.castToString`).
pub(super) const STRING: &str = "urn:x-beakgraph:string";

/// Rewrites `query` (see the module's documentation); says whether it now
/// reads stored literals, with [`MIN`], [`MAX`], [`SAMPLE`] or [`CAST`].
pub(super) fn query(query: &mut Query) -> bool {
    let (mut exact, mut places) = (false, 0);
    walk::patterns(walk::pattern_of(query), &mut |p| {
        walk::own_expressions(p, &mut |e| {
            walk::expressions(e, &mut |e| {
                unary_plus(e);
                exact |= lexical_reads(e) | seq_arguments(e, &mut places);
            })
        });
        match p {
            GraphPattern::Group { aggregates, .. } => {
                for (_, a) in aggregates.iter_mut() {
                    let AggregateExpression::FunctionCall { name, expr, distinct } = a else { continue };
                    let own = match name {
                        AggregateFunction::Min => MIN,
                        AggregateFunction::Max => MAX,
                        AggregateFunction::Sample => {
                            // SAMPLE passes over what has no value; an aggregate of its own would fail on it.
                            let value = std::mem::replace(expr, Expression::Bound(Variable::new_unchecked("_")));
                            *expr = Expression::Coalesce(vec![value, Expression::Literal(none())]);
                            SAMPLE
                        }
                        _ => continue,
                    };
                    *name = AggregateFunction::Custom(ox::NamedNode::new_unchecked(own));
                    *distinct = false;
                    exact = true;
                }
            }
            GraphPattern::Extend { expression, .. } => exact |= result_casts(expression) | result_triples(expression, &mut places),
            _ => {}
        }
    });
    exact
}

/// The cast `T(e)`, if `e` is one of [`CASTS`]: `e` and `T`.
fn as_cast(e: &Expression) -> Option<(Expression, ox::NamedNode)> {
    let Expression::FunctionCall(Function::Custom(t), args) = e else { return None };
    let (Some(local), [arg]) = (t.as_str().strip_prefix(XSD), args.as_slice()) else { return None };
    CASTS.contains(&local).then(|| (arg.clone(), t.clone()))
}

fn call(name: &str, args: Vec<Expression>) -> Expression {
    Expression::FunctionCall(Function::Custom(ox::NamedNode::new_unchecked(name)), args)
}

/// The casts whose values are the result `e` gives - `e`, or an `IF` or
/// `COALESCE` branch or a unary `+` that leads to it - made into
/// `IF(KEEPS, CAST, T(e))`; says whether there was one.
fn result_casts(e: &mut Expression) -> bool {
    match e {
        // The condition's value is no result.
        Expression::If(_, then, otherwise) => result_casts(then) | result_casts(otherwise),
        Expression::Coalesce(list) => list.iter_mut().fold(false, |any, e| result_casts(e) | any),
        // +T(e): T(e)'s term where it is a number (Jena keeps it), an error where not.
        Expression::UnaryPlus(inner) => {
            let numeric = Expression::FunctionCall(Function::IsNumeric, vec![(**inner).clone()]);
            let mut kept = (**inner).clone();
            if !result_casts(&mut kept) {
                return false;
            }
            let none = Expression::Variable(Variable::new_unchecked(format!("{}none", super::array::INTERNAL)));
            *e = Expression::If(Box::new(numeric), Box::new(kept), Box::new(none));
            true
        }
        _ => {
            let Some((mut arg, t)) = as_cast(e) else { return false };
            write(&mut arg);
            let target = Expression::NamedNode(t);
            let cast = std::mem::replace(e, Expression::Bound(Variable::new_unchecked("_")));
            *e = Expression::If(
                Box::new(call(KEEPS, vec![arg.clone(), target.clone()])),
                Box::new(call(CAST, vec![arg, target])),
                Box::new(cast),
            );
            true
        }
    }
}

/// What reads the lexical form of a term: `STR(x)` of a cast where Jena
/// keeps one - `x` the cast, or an `IF`, a `COALESCE` or a unary `+` that
/// leads to it - made `STR'(x')` (`super::EXACT_STR` of `x` with its result
/// casts kept, [`result_casts`]), and any `xsd:string(x)` made
/// [`STRING`]`(x')`; says whether there was one.
fn lexical_reads(e: &mut Expression) -> bool {
    let name = match e {
        Expression::FunctionCall(Function::Str, args)
            if args.len() == 1 && !matches!(args[0], Expression::Variable(_) | Expression::Literal(_)) =>
        {
            super::EXACT_STR
        }
        Expression::FunctionCall(Function::Custom(f), args)
            if args.len() == 1 && f.as_str() == "http://www.w3.org/2001/XMLSchema#string" =>
        {
            STRING
        }
        _ => return false,
    };
    let (Expression::FunctionCall(_, args) | Expression::Coalesce(args)) = e else { unreachable!("a call") };
    let mut arg = args[0].clone();
    if !result_casts(&mut arg) && name == super::EXACT_STR {
        return false;
    }
    *e = call(name, vec![arg]);
    true
}

/// The arguments of `e`, if it is a `SEQ`, made to give the terms they are
/// ([`kept`]); says whether it was one that had to be.
fn seq_arguments(e: &mut Expression, places: &mut u64) -> bool {
    let Expression::FunctionCall(Function::Custom(f), args) = e else { return false };
    if f.as_str() != super::seq::MAKE {
        return false;
    }
    args.iter_mut().fold(false, |any, a| kept(a, places) | any)
}

/// The triple terms that are the result `e` gives - `e`, or an `IF` or
/// `COALESCE` branch that leads to it - made of the terms they are written
/// with ([`kept`]); says whether there was one.
fn result_triples(e: &mut Expression, places: &mut u64) -> bool {
    match e {
        Expression::If(_, then, otherwise) => result_triples(then, places) | result_triples(otherwise, places),
        Expression::Coalesce(list) => list.iter_mut().fold(false, |any, e| result_triples(e, places) | any),
        Expression::FunctionCall(Function::Triple, _) => kept(e, places),
        _ => false,
    }
}

/// Makes `e` give a stand-in of the term it is, not that term's value: a
/// variable or a cast is kept in a place of its own among the query's
/// (`places`, those taken), a literal is [`WRITTEN`]. Says whether it changed.
fn kept(e: &mut Expression, places: &mut u64) -> bool {
    let casts = result_casts(e);
    kept_leaves(e, places) | casts
}

/// [`kept`] of `e`, whose casts are made already.
fn kept_leaves(e: &mut Expression, places: &mut u64) -> bool {
    match e {
        Expression::If(_, then, otherwise) => kept_leaves(then, places) | kept_leaves(otherwise, places),
        // A variable alone is written COALESCE(?v, <undef>): unbound, a slot.
        Expression::Coalesce(list) => list.iter_mut().fold(false, |any, e| kept_leaves(e, places) | any),
        Expression::Literal(_) => write(e),
        // Its subject and its predicate are no literals.
        Expression::FunctionCall(Function::Triple, args) => args.get_mut(2).is_some_and(|object| kept(object, places)),
        Expression::Variable(_) => keep(e, places),
        Expression::FunctionCall(Function::Custom(f), _) if f.as_str() == CAST => keep(e, places),
        _ => false,
    }
}

/// `e` made into `KEEP(e, n)`.
fn keep(e: &mut Expression, places: &mut u64) -> bool {
    *e = call(KEEP, vec![e.clone(), Expression::Literal(ox::Literal::from(*places))]);
    *places += 1;
    true
}

/// `e`, if it is a literal whose value may be another's too, made to say its
/// own datatype ([`WRITTEN`]); says whether it was one.
fn write(e: &mut Expression) -> bool {
    let Expression::Literal(l) = e else { return false };
    if l.language().is_some() || l.datatype() == ox::vocab::xsd::STRING || l.datatype().as_str().starts_with("urn:x-beakgraph:") {
        return false;
    }
    let datatype = ox::NamedNode::new_unchecked(format!("{WRITTEN}{}", l.datatype().as_str()));
    *l = ox::Literal::new_typed_literal(l.value(), datatype);
    true
}

/// The literal `l` stands in for, if it is a [`WRITTEN`] one.
fn read(l: &ox::Literal) -> Option<ox::Literal> {
    let datatype = l.datatype().as_str().strip_prefix(WRITTEN)?;
    Some(ox::Literal::new_typed_literal(l.value(), ox::NamedNode::new_unchecked(datatype)))
}

/// `+e` of a variable or a constant made into `IF(isNumeric(e), e, ?none)`,
/// `?none` a variable nothing binds: `spareval` gives an `IF` whose branches
/// are terms the term itself, and `+` of what is not a number is an error.
fn unary_plus(e: &mut Expression) {
    let Expression::UnaryPlus(inner) = e else { return };
    if !matches!(**inner, Expression::Variable(_) | Expression::Literal(_)) {
        return;
    }
    let operand = (**inner).clone();
    let numeric = Expression::FunctionCall(Function::IsNumeric, vec![operand.clone()]);
    let none = Expression::Variable(Variable::new_unchecked(format!("{}none", super::array::INTERNAL)));
    *e = Expression::If(Box::new(numeric), Box::new(operand), Box::new(none));
}

fn none() -> ox::Literal {
    ox::Literal::new_typed_literal("", ox::NamedNode::new_unchecked(NONE))
}

/// Terms kept, by what their stand-in holds: for the dataset to bind, a few,
/// by number, since one is bound as soon as it is given (an aggregate's when
/// its group is done, a cast's when its row is); for `SEQ` to read, one in the
/// place of each of its arguments, however many it has and whatever is
/// evaluated between two of them.
#[derive(Clone, Default)]
pub(super) struct Kept(Arc<Mutex<Held>>);

#[derive(Default)]
struct Held {
    /// The number last given.
    last: u64,
    /// The terms kept under the last few numbers.
    ring: VecDeque<(u64, ox::Term)>,
    /// The term last kept in each place.
    places: HashMap<String, ox::Term>,
}

/// How many terms [`Kept`] holds by number.
const HOLD: usize = 64;

/// What begins a stand-in that names a place, not a number.
const PLACE: char = '#';

impl Kept {
    /// The stand-in of `term`.
    pub(super) fn keep(&self, term: ox::Term) -> ox::Term {
        let mut held = self.0.lock().unwrap_or_else(|e| e.into_inner());
        let Held { last, ring, .. } = &mut *held;
        *last += 1;
        if ring.len() == HOLD {
            ring.pop_front();
        }
        ring.push_back((*last, term));
        ox::Literal::new_typed_literal(last.to_string(), ox::NamedNode::new_unchecked(KEPT)).into()
    }

    /// The stand-in of `term`, kept in the place `place` until another is.
    fn keep_in(&self, place: &str, term: ox::Term) -> ox::Term {
        let name = format!("{PLACE}{place}");
        self.0.lock().unwrap_or_else(|e| e.into_inner()).places.insert(name.clone(), term);
        ox::Literal::new_typed_literal(name, ox::NamedNode::new_unchecked(KEPT)).into()
    }

    /// The term `t` stands in for, if it is a stand-in, else `t`; a triple
    /// term of what its parts stand in for.
    pub(super) fn unkept(&self, t: &ox::Term) -> ox::Term {
        match t {
            ox::Term::Literal(l) if l.datatype().as_str() == KEPT => self.get(l.value()).unwrap_or_else(|| t.clone()),
            ox::Term::Literal(l) => read(l).map_or_else(|| t.clone(), Into::into),
            ox::Term::Triple(t) => {
                let mut t = t.clone();
                t.object = self.unkept(&t.object);
                ox::Term::Triple(t)
            }
            _ => t.clone(),
        }
    }

    /// The term kept under the number `n`, or in the place it names.
    pub(super) fn get(&self, n: &str) -> Option<ox::Term> {
        let held = self.0.lock().unwrap_or_else(|e| e.into_inner());
        if n.starts_with(PLACE) {
            return held.places.get(n).cloned();
        }
        let n: u64 = n.parse().ok()?;
        held.ring.iter().find(|(k, _)| *k == n).map(|(_, t)| t.clone())
    }
}

/// `evaluator` with [`MIN`], [`MAX`], [`SAMPLE`], [`KEEPS`], [`CAST`],
/// [`LEXICAL`] and [`KEEP`], reading stored terms from `slot`.
pub(super) fn with_functions(evaluator: QueryEvaluator, slot: &ExactSlot, kept: &Kept) -> QueryEvaluator {
    let aggregate = |evaluator: QueryEvaluator, name: &'static str, choose: Choose| {
        let (slot, kept) = (Arc::clone(slot), kept.clone());
        evaluator.with_custom_aggregate_function(ox::NamedNode::new_unchecked(name), move || {
            Box::new(Chooser { slot: Arc::clone(&slot), kept: kept.clone(), choose, chosen: None })
        })
    };
    let evaluator = aggregate(evaluator, MIN, Choose::Least);
    let evaluator = aggregate(evaluator, MAX, Choose::Greatest);
    let evaluator = aggregate(evaluator, SAMPLE, Choose::First);
    let last = Arc::clone(slot);
    let evaluator = evaluator.with_custom_function(ox::NamedNode::new_unchecked(KEEPS), move |args| {
        let [arg, ox::Term::NamedNode(target)] = args else { return None };
        let literal = given(&last, arg)?;
        Some(ox::Literal::from(keeps(&literal, target.as_str().strip_prefix(XSD)?)).into())
    });
    let (last, keeper) = (Arc::clone(slot), kept.clone());
    let evaluator = evaluator.with_custom_function(ox::NamedNode::new_unchecked(CAST), move |args| {
        let [arg, ox::Term::NamedNode(target)] = args else { return None };
        let literal = given(&last, arg)?;
        Some(keeper.keep(cast(&literal, target.as_str())?.into()))
    });
    let last = Arc::clone(slot);
    let evaluator = evaluator.with_custom_function(ox::NamedNode::new_unchecked(LEXICAL), move |args| {
        let [arg, ox::Term::NamedNode(target)] = args else { return None };
        let literal = given(&last, arg)?;
        Some(ox::Literal::new_simple_literal(cast(&literal, target.as_str())?.value()).into())
    });
    let (last, keeper) = (Arc::clone(slot), kept.clone());
    let evaluator = evaluator.with_custom_function(ox::NamedNode::new_unchecked(STRING), move |args| {
        let [arg] = args else { return None };
        let term = match keeper.unkept(arg) {
            t if t != *arg => t,
            _ => exact_term(&last, arg).unwrap_or_else(|| arg.clone()),
        };
        Some(ox::Literal::new_simple_literal(cast_to_string(&term)?).into())
    });
    let (last, kept) = (Arc::clone(slot), kept.clone());
    evaluator.with_custom_function(ox::NamedNode::new_unchecked(KEEP), move |args| {
        let [arg, ox::Term::Literal(place)] = args else { return None };
        let term = match kept.unkept(arg) {
            t if t != *arg => t, // a cast's
            _ => exact_term(&last, arg).unwrap_or_else(|| arg.clone()),
        };
        Some(kept.keep_in(place.value(), term))
    })
}

/// The literal `arg` was given as: the one written, the stored one if it is
/// the value of the last a variable gave, else `arg` itself.
fn given(slot: &ExactSlot, arg: &ox::Term) -> Option<ox::Literal> {
    if let ox::Term::Literal(l) = arg
        && let Some(written) = read(l)
    {
        return Some(written);
    }
    match (exact_literal(slot, arg), arg) {
        (Some(stored), _) => Some(stored),
        (None, ox::Term::Literal(l)) => Some(l.clone()),
        (None, _) => None,
    }
}

fn xsd(literal: &ox::Literal) -> Option<&str> {
    literal.datatype().as_str().strip_prefix(XSD)
}

/// Whether Jena's cast of `literal` to the XSD type with local name `target`
/// keeps the literal or a lexical form (`CastXSD.cast`): the literal itself
/// for its own type; its lexical form for a number or a string made a number
/// - but for a value Jena computes: a float or a double made a decimal or an
///   integer, a decimal made an integer, a boolean made a decimal or an integer,
///   anything made a boolean.
fn keeps(literal: &ox::Literal, target: &str) -> bool {
    let source = xsd(literal);
    if source == Some(target) {
        return true;
    }
    if temporal(target) {
        // A string by its lexical form (`dateTimeCast`, `castByLex`), and a
        // duration made an `xsd:duration`; the rest Jena computes.
        let string = source == Some("string");
        let duration = target == "duration" && matches!(source, Some("dayTimeDuration" | "yearMonthDuration"));
        return string || duration;
    }
    let computed = match target {
        "boolean" => true,
        "decimal" => matches!(source, Some("double" | "float" | "boolean")),
        "integer" => matches!(source, Some("double" | "float" | "decimal" | "boolean")),
        _ => false,
    };
    !computed
}

/// Jena's cast of `literal` to `target`, where [`keeps`] holds; `None` where
/// it fails.
fn cast(literal: &ox::Literal, target: &str) -> Option<ox::Literal> {
    let local = target.strip_prefix(XSD)?;
    let lexical = literal.value();
    if xsd(literal) == Some(local) {
        return valid(local, lexical).then(|| literal.clone());
    }
    let datatype = ox::NamedNode::new_unchecked(target);
    if xsd(literal) == Some("boolean") && matches!(local, "float" | "double") {
        let one = number::parse_boolean(lexical)?;
        return Some(ox::Literal::new_typed_literal(if one { "1.0E0" } else { "0.0E0" }, datatype));
    }
    // castByLex: a lexical form valid for the target, without spaces around it
    // (dateTimeCast, a string made a date or a time, does not ask).
    let spaced = lexical.starts_with(' ') || lexical.ends_with(' ');
    if !valid(local, lexical) || (spaced && !(temporal(local) && !local.ends_with("uration"))) {
        return None;
    }
    Some(ox::Literal::new_typed_literal(lexical, datatype))
}

/// `evaluator` with the casts to the five `g*` types, which `spareval` does
/// not have, as Jena casts (`XSDFuncOp.dateTimeCast`): a string valid for
/// the type, or a literal of the type, as it is; a date-time or a date to
/// its fields, without its timezone.
pub(super) fn with_gregorian_casts(evaluator: QueryEvaluator) -> QueryEvaluator {
    let mut evaluator = evaluator;
    for local in ["gYear", "gYearMonth", "gMonth", "gMonthDay", "gDay"] {
        let target = format!("{XSD}{local}");
        evaluator = evaluator.with_custom_function(ox::NamedNode::new_unchecked(target.clone()), move |args| {
            let [ox::Term::Literal(l)] = args else { return None };
            let datatype = ox::NamedNode::new_unchecked(target.clone());
            let source = xsd(l);
            if matches!(source, Some("string")) || source == Some(local) {
                return valid(local, l.value()).then(|| ox::Literal::new_typed_literal(l.value(), datatype).into());
            }
            let calendar = match crate::order::typed_value_of(l.datatype().as_str(), l.value()) {
                crate::order::Value::Instant(crate::order::temporal::CalendarKind::DateTime, c) | crate::order::Value::Date(c) => c,
                _ => return None,
            };
            let (Some(year), Some(month), Some(day)) = calendar.date_fields() else { return None };
            let year = if year.sign() == num_bigint::Sign::Minus { format!("-{:03}", -year) } else { format!("{year:04}") };
            let lexical = match local {
                "gYear" => year,
                "gYearMonth" => format!("{year}-{month:02}"),
                "gMonth" => format!("--{month:02}"),
                "gMonthDay" => format!("--{month:02}-{day:02}"),
                _ => format!("---{day:02}"),
            };
            Some(ox::Literal::new_typed_literal(lexical, datatype).into())
        });
    }
    evaluator
}

/// Jena's cast of `term` to `xsd:string` (`CastXSD.castToString`): an IRI
/// as itself; a decimal, a double or a float near 1 by its value, as a
/// decimal without a point when it is whole; a boolean by its value; any
/// other literal by its lexical form. `None` for a blank node or a triple
/// term.
fn cast_to_string(term: &ox::Term) -> Option<String> {
    let l = match term {
        ox::Term::NamedNode(n) => return Some(n.as_str().to_owned()),
        ox::Term::Literal(l) => l,
        _ => return None,
    };
    let lexical = l.value();
    Some(match xsd(l) {
        Some("decimal") => match super::numeric::Decimal::parse(lexical) {
            Some(d) => d.canonical().strip_suffix(".0").map(str::to_owned).unwrap_or_else(|| d.canonical()),
            None => lexical.to_owned(),
        },
        Some("boolean") => match number::parse_boolean(lexical) {
            Some(b) => b.to_string(),
            None => lexical.to_owned(),
        },
        Some(dt @ ("double" | "float")) => {
            let v = if dt == "double" { number::parse_double(lexical) } else { number::parse_float(lexical).map(f64::from) };
            match v {
                None => lexical.to_owned(),
                Some(v) if v == 0.0 => if v.is_sign_negative() { "-0" } else { "0" }.to_owned(),
                Some(v) if v.is_nan() => "NaN".to_owned(),
                Some(v) if v.is_infinite() => if v > 0.0 { "INF" } else { "-INF" }.to_owned(),
                Some(v) if (0.000001..1_000_000.0).contains(&v.abs()) => {
                    // BigDecimal.valueOf(d): the shortest decimal that reads back as d.
                    let d = super::numeric::Decimal::parse(&format!("{v}"))?;
                    d.canonical().strip_suffix(".0").map(str::to_owned).unwrap_or_else(|| d.canonical())
                }
                Some(_) => lexical.to_owned(),
            }
        }
        _ => lexical.to_owned(),
    })
}

/// Whether `lexical` is in the lexical space of the XSD type `local`.
fn valid(local: &str, lexical: &str) -> bool {
    match local {
        "decimal" => number::parse_decimal(lexical).is_some(),
        "float" => number::parse_float(lexical).is_some(),
        "double" => number::parse_double(lexical).is_some(),
        "boolean" => number::parse_boolean(lexical).is_some(),
        local if temporal(local) => {
            !matches!(crate::order::typed_value_of(&format!("{XSD}{local}"), lexical), crate::order::Value::Unknown)
        }
        integer => number::parse_integer_of(integer, lexical).is_some(),
    }
}

#[derive(Clone, Copy)]
enum Choose {
    Least,
    Greatest,
    First,
}

/// [`MIN`], [`MAX`] or [`SAMPLE`]: the term chosen, as it was given, and
/// its key in Jena's order.
struct Chooser {
    slot: ExactSlot,
    kept: Kept,
    choose: Choose,
    chosen: Option<(super::order::Key, ox::Term)>,
}

impl AggregateFunctionAccumulator for Chooser {
    fn accumulate(&mut self, element: ox::Term) {
        if matches!(&element, ox::Term::Literal(l) if l.datatype().as_str() == NONE) {
            return;
        }
        // Jena's AccMin and AccMax: `compareAlways(best, value)`, the order of
        // ORDER BY's conditions, the first of equals kept.
        if matches!((&self.chosen, self.choose), (Some(_), Choose::First)) {
            return;
        }
        let term = exact_term(&self.slot, &element).unwrap_or(element);
        let key = super::order::Key::of(&term);
        let better = match (&self.chosen, self.choose) {
            (None, _) => true,
            (Some(_), Choose::First) => false,
            (Some((best, kept)), Choose::Least) => best.compare(kept, &key, &term) == Ordering::Greater,
            (Some((best, kept)), Choose::Greatest) => best.compare(kept, &key, &term) == Ordering::Less,
        };
        if better {
            self.chosen = Some((key, term));
        }
    }

    fn finish(&mut self) -> Option<ox::Term> {
        let (_, term) = self.chosen.take()?;
        Some(self.kept.keep(term))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lit(lexical: &str, local: &str) -> ox::Literal {
        ox::Literal::new_typed_literal(lexical, ox::NamedNode::new_unchecked(format!("{XSD}{local}")))
    }

    #[test]
    fn casts_keep_what_jena_keeps() {
        let string = ox::Literal::new_simple_literal("+33.3300");
        assert!(keeps(&string, "double"));
        assert_eq!(cast(&string, &format!("{XSD}double")), Some(lit("+33.3300", "double")));
        assert_eq!(cast(&string, &format!("{XSD}integer")), None);
        assert_eq!(cast(&lit("1", "integer"), &format!("{XSD}float")), Some(lit("1", "float")));
        assert_eq!(cast(&lit("0", "boolean"), &format!("{XSD}boolean")), Some(lit("0", "boolean")));
        assert_eq!(cast(&lit("true", "boolean"), &format!("{XSD}double")), Some(lit("1.0E0", "double")));
        assert!(!keeps(&lit("1.5", "double"), "decimal"));
        assert!(!keeps(&lit("1", "integer"), "boolean"));
        assert_eq!(cast(&ox::Literal::new_simple_literal(" 1"), &format!("{XSD}integer")), None);
        assert_eq!(cast(&lit("300", "integer"), &format!("{XSD}integer")), Some(lit("300", "integer")));
    }
}
