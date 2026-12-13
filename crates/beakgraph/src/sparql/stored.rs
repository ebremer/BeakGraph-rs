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
//!   [`MAX`], [`SAMPLE`]), which compare values as `spareval` orders them and
//!   give the stored term of the one they choose;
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
//! - a variable given to `SEQ` (SPARQL-array) goes as the term it holds
//!   ([`KEEP`]): a sequence holds terms, and `"42"^^xsd:int` stays one.
//!
//! A term kept goes back to the evaluator as a literal of the datatype
//! [`KEPT`], which nothing in it reads, and the dataset makes it the term
//! again when it is bound ([`Kept`]): `spareval` would make the term it is
//! given a value again.

use std::cmp::Ordering;
use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

use oxrdf as ox;
use oxsdatatypes::{Decimal, Double};
use spareval::{AggregateFunctionAccumulator, ExpressionTerm, ExpressionTriple, QueryEvaluator};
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
/// `KEEP(e)`: the term `e` was given as, kept (`SEQ`'s arguments).
pub(super) const KEEP: &str = "urn:x-beakgraph:keep";
/// The datatype of a kept term's stand-in: its lexical form is the number
/// [`Kept`] holds it by.
pub(super) const KEPT: &str = "urn:x-beakgraph:kept";
/// The datatype of what stands for no value in [`SAMPLE`]'s argument.
const NONE: &str = "urn:x-beakgraph:none";

const XSD: &str = "http://www.w3.org/2001/XMLSchema#";

/// The casts rewritten, by their local names: those `spareval` has whose
/// lexical forms Jena may keep.
const CASTS: [&str; 5] = ["integer", "decimal", "float", "double", "boolean"];

/// Rewrites `query` (see the module's documentation); says whether it now
/// reads stored literals, with [`MIN`], [`MAX`], [`SAMPLE`] or [`CAST`].
pub(super) fn query(query: &mut Query) -> bool {
    let mut exact = false;
    walk::patterns(walk::pattern_of(query), &mut |p| {
        walk::own_expressions(p, &mut |e| {
            walk::expressions(e, &mut |e| {
                unary_plus(e);
                exact |= str_of_cast(e) | seq_arguments(e);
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
            GraphPattern::Extend { expression, .. } => exact |= result_casts(expression),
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
/// `COALESCE` branch that leads to it - made into `IF(KEEPS, CAST, T(e))`;
/// says whether there was one.
fn result_casts(e: &mut Expression) -> bool {
    match e {
        // The condition's value is no result.
        Expression::If(_, then, otherwise) => result_casts(then) | result_casts(otherwise),
        Expression::Coalesce(list) => list.iter_mut().fold(false, |any, e| result_casts(e) | any),
        _ => {
            let Some((arg, t)) = as_cast(e) else { return false };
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

/// `STR(T(e))` made into `IF(KEEPS(e, T), LEXICAL(e, T), STR(T(e)))`; says
/// whether it was one.
fn str_of_cast(e: &mut Expression) -> bool {
    let Expression::FunctionCall(Function::Str, args) = e else { return false };
    let Some((arg, t)) = (match args.as_slice() {
        [inner] => as_cast(inner),
        _ => None,
    }) else {
        return false;
    };
    let target = Expression::NamedNode(t);
    let str = std::mem::replace(e, Expression::Bound(Variable::new_unchecked("_")));
    *e =
        Expression::If(Box::new(call(KEEPS, vec![arg.clone(), target.clone()])), Box::new(call(LEXICAL, vec![arg, target])), Box::new(str));
    true
}

/// `SEQ(..., ?v, ...)` made into `SEQ(..., KEEP(?v), ...)`; says whether it was one.
fn seq_arguments(e: &mut Expression) -> bool {
    let Expression::FunctionCall(Function::Custom(f), args) = e else { return false };
    if f.as_str() != super::seq::MAKE {
        return false;
    }
    let mut any = false;
    for a in args.iter_mut() {
        // A variable alone is written COALESCE(?v, <undef>): unbound, a slot.
        let a = match a {
            Expression::Coalesce(list) if list.len() == 2 => &mut list[0],
            a => a,
        };
        if matches!(a, Expression::Variable(_)) {
            *a = call(KEEP, vec![a.clone()]);
            any = true;
        }
    }
    any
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

/// Terms kept for the dataset to bind, by the number their stand-in holds: a
/// few, since one is bound as soon as it is given (an aggregate's when its
/// group is done, a cast's when its row is).
#[derive(Clone, Default)]
pub(super) struct Kept(Arc<Mutex<Ring>>);

/// The number last given, and the terms kept under the last few.
type Ring = (u64, VecDeque<(u64, ox::Term)>);

/// How many terms [`Kept`] holds.
const HOLD: usize = 64;

impl Kept {
    /// The stand-in of `term`.
    pub(super) fn keep(&self, term: ox::Term) -> ox::Term {
        let mut kept = self.0.lock().unwrap_or_else(|e| e.into_inner());
        let (last, ring) = &mut *kept;
        *last += 1;
        if ring.len() == HOLD {
            ring.pop_front();
        }
        ring.push_back((*last, term));
        ox::Literal::new_typed_literal(last.to_string(), ox::NamedNode::new_unchecked(KEPT)).into()
    }

    /// The term `t` stands in for, if it is a stand-in, else `t`.
    pub(super) fn unkept(&self, t: &ox::Term) -> ox::Term {
        match t {
            ox::Term::Literal(l) if l.datatype().as_str() == KEPT => self.get(l.value()).unwrap_or_else(|| t.clone()),
            _ => t.clone(),
        }
    }

    /// The term kept under the number `n`.
    pub(super) fn get(&self, n: &str) -> Option<ox::Term> {
        let n: u64 = n.parse().ok()?;
        let kept = self.0.lock().unwrap_or_else(|e| e.into_inner());
        kept.1.iter().find(|(k, _)| *k == n).map(|(_, t)| t.clone())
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
    let (last, kept) = (Arc::clone(slot), kept.clone());
    evaluator.with_custom_function(ox::NamedNode::new_unchecked(KEEP), move |args| {
        let [arg] = args else { return None };
        Some(kept.keep(exact_term(&last, arg).unwrap_or_else(|| arg.clone())))
    })
}

/// The literal `arg` was given as: the stored one if it is the value of the
/// last a variable gave, else `arg` itself.
fn given(slot: &ExactSlot, arg: &ox::Term) -> Option<ox::Literal> {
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
    // castByLex: a lexical form valid for the target, without spaces around it.
    if !valid(local, lexical) || lexical.starts_with(' ') || lexical.ends_with(' ') {
        return None;
    }
    Some(ox::Literal::new_typed_literal(lexical, datatype))
}

/// Whether `lexical` is in the lexical space of the XSD type `local`.
fn valid(local: &str, lexical: &str) -> bool {
    match local {
        "decimal" => number::parse_decimal(lexical).is_some(),
        "float" => number::parse_float(lexical).is_some(),
        "double" => number::parse_double(lexical).is_some(),
        "boolean" => number::parse_boolean(lexical).is_some(),
        integer => number::parse_integer_of(integer, lexical).is_some(),
    }
}

#[derive(Clone, Copy)]
enum Choose {
    Least,
    Greatest,
    First,
}

/// [`MIN`], [`MAX`] or [`SAMPLE`]: the value chosen, and the term it was
/// given as.
struct Chooser {
    slot: ExactSlot,
    kept: Kept,
    choose: Choose,
    chosen: Option<(ExpressionTerm, ox::Term)>,
}

impl AggregateFunctionAccumulator for Chooser {
    fn accumulate(&mut self, element: ox::Term) {
        if matches!(&element, ox::Term::Literal(l) if l.datatype().as_str() == NONE) {
            return;
        }
        let value = ExpressionTerm::from(element.clone());
        let better = match (&self.chosen, self.choose) {
            (None, _) => true,
            (Some(_), Choose::First) => false,
            (Some((best, _)), Choose::Least) => order(&value, best) == Ordering::Less,
            (Some((best, _)), Choose::Greatest) => order(&value, best) == Ordering::Greater,
        };
        if better {
            let term = exact_term(&self.slot, &element).unwrap_or(element);
            self.chosen = Some((value, term));
        }
    }

    fn finish(&mut self) -> Option<ox::Term> {
        let (_, term) = self.chosen.take()?;
        Some(self.kept.keep(term))
    }
}

/// The order `spareval` sorts terms in (its `cmp_terms`), which its `MIN`
/// and `MAX` choose by: blank nodes, IRIs, literals, triple terms; literals
/// numbers first, then dates and times, durations, the rest by lexical form,
/// datatype, language tag and direction.
fn order(a: &ExpressionTerm, b: &ExpressionTerm) -> Ordering {
    use ExpressionTerm as E;
    match (a, b) {
        (E::BlankNode(a), E::BlankNode(b)) => a.as_str().cmp(b.as_str()),
        (E::BlankNode(_), _) => Ordering::Less,
        (_, E::BlankNode(_)) => Ordering::Greater,
        (E::NamedNode(a), E::NamedNode(b)) => a.as_str().cmp(b.as_str()),
        (E::NamedNode(_), _) => Ordering::Less,
        (_, E::NamedNode(_)) => Ordering::Greater,
        (E::Triple(a), E::Triple(b)) => triple_order(a, b),
        (E::Triple(_), _) => Ordering::Greater,
        (_, E::Triple(_)) => Ordering::Less,
        _ => Key::of(a).cmp(&Key::of(b)),
    }
}

fn triple_order(a: &ExpressionTriple, b: &ExpressionTriple) -> Ordering {
    order(&a.subject.clone().into(), &b.subject.clone().into())
        .then_with(|| a.predicate.as_str().cmp(b.predicate.as_str()))
        .then_with(|| order(&a.object, &b.object))
}

/// A literal's place in [`order`].
enum Key<'a> {
    Number(Number),
    Calendar(&'static str, i128, bool),
    Duration(oxsdatatypes::Duration),
    Lexical(&'a str, &'a str, Option<&'a str>, Option<&'static str>),
}

#[derive(Clone, Copy)]
enum Number {
    Decimal(Decimal),
    Double(Double),
}

impl Key<'_> {
    fn of(term: &ExpressionTerm) -> Key<'_> {
        use ExpressionTerm as E;
        let calendar = |datatype: &'static str, bytes: [u8; 18]| {
            let (timestamp, zone) = bytes.split_first_chunk::<16>().expect("18 bytes");
            Key::Calendar(datatype, i128::from_be_bytes(*timestamp), *zone != i16::MIN.to_be_bytes())
        };
        match term {
            E::IntegerLiteral(v) => Key::Number(Number::Decimal((*v).into())),
            E::DecimalLiteral(v) => Key::Number(Number::Decimal(*v)),
            E::FloatLiteral(v) => Key::Number(Number::Double((*v).into())),
            E::DoubleLiteral(v) => Key::Number(Number::Double(*v)),
            E::BooleanLiteral(v) => Key::Number(Number::Decimal((*v).into())),
            E::DateTimeLiteral(v) => calendar("http://www.w3.org/2001/XMLSchema#dateTime", v.to_be_bytes()),
            E::DateLiteral(v) => calendar("http://www.w3.org/2001/XMLSchema#date", v.to_be_bytes()),
            E::TimeLiteral(v) => calendar("http://www.w3.org/2001/XMLSchema#time", v.to_be_bytes()),
            E::DurationLiteral(v) => Key::Duration(*v),
            E::YearMonthDurationLiteral(v) => Key::Duration((*v).into()),
            E::DayTimeDurationLiteral(v) => Key::Duration((*v).into()),
            E::StringLiteral(v) => Key::Lexical(v, "http://www.w3.org/2001/XMLSchema#string", None, None),
            E::LangStringLiteral { value, language } => {
                Key::Lexical(value, "http://www.w3.org/1999/02/22-rdf-syntax-ns#langString", Some(language), None)
            }
            E::DirLangStringLiteral { value, language, direction } => Key::Lexical(
                value,
                "http://www.w3.org/1999/02/22-rdf-syntax-ns#dirLangString",
                Some(language),
                Some(match direction {
                    ox::BaseDirection::Ltr => "ltr",
                    ox::BaseDirection::Rtl => "rtl",
                }),
            ),
            E::OtherTypedLiteral { value, datatype } => Key::Lexical(value, datatype.as_str(), None, None),
            #[allow(unreachable_patterns)]
            _ => Key::Lexical("", "", None, None),
        }
    }

    fn rank(&self) -> u8 {
        match self {
            Key::Number(_) => 0,
            Key::Calendar(..) => 1,
            Key::Duration(_) => 2,
            Key::Lexical(..) => 3,
        }
    }

    fn cmp(&self, other: &Key<'_>) -> Ordering {
        match (self, other) {
            (Key::Number(a), Key::Number(b)) => a.cmp(b),
            (Key::Calendar(a, b, c), Key::Calendar(d, e, f)) => (a, b, c).cmp(&(d, e, f)),
            (Key::Duration(a), Key::Duration(b)) => a.partial_cmp(b).unwrap_or(Ordering::Equal),
            (Key::Lexical(a, b, c, d), Key::Lexical(e, f, g, h)) => (a, b, c, d).cmp(&(e, f, g, h)),
            _ => self.rank().cmp(&other.rank()),
        }
    }
}

impl Number {
    fn cmp(&self, other: &Number) -> Ordering {
        let double = |d: Double| f64::from(d);
        match (self, other) {
            (Number::Decimal(a), Number::Decimal(b)) => a.cmp(b),
            (Number::Double(a), Number::Double(b)) => {
                let (a, b) = (double(*a), double(*b));
                a.partial_cmp(&b).unwrap_or_else(|| a.is_nan().cmp(&b.is_nan()))
            }
            (Number::Decimal(a), Number::Double(b)) => {
                let (a, b) = (double(Double::from(*a)), double(*b));
                a.partial_cmp(&b).unwrap_or(if b.is_nan() { Ordering::Less } else { Ordering::Equal })
            }
            (Number::Double(_), Number::Decimal(_)) => other.cmp(self).reverse(),
        }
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

    #[test]
    fn values_order_as_spareval_orders_them() {
        let v = |l: ox::Literal| ExpressionTerm::from(ox::Term::from(l));
        assert_eq!(order(&v(lit("42", "int")), &v(lit("7", "integer"))), Ordering::Greater);
        assert_eq!(order(&v(lit("1.5", "decimal")), &v(lit("2", "double"))), Ordering::Less);
        assert_eq!(order(&v(lit("1", "integer")), &v(ox::Literal::new_simple_literal("0"))), Ordering::Less);
        let iri = ExpressionTerm::from(ox::Term::from(ox::NamedNode::new_unchecked("http://ex/a")));
        assert_eq!(order(&iri, &v(lit("1", "integer"))), Ordering::Less);
    }
}
