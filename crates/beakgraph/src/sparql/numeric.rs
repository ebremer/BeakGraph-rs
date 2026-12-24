//! Arithmetic as Jena does it, where a result shows it.
//!
//! `spareval`'s decimals have 18 digits after the point. Jena's are
//! `BigDecimal`s: a division of integers or decimals is exact when it ends,
//! and otherwise has 24 digits, rounded half to even (`XSDFuncOp.numDivide`):
//! `1/3` is `0.333333333333333333333333`, and `1/3 * 3` is
//! `0.999999999999999999999999`. [`query`] has a division computed Jena's way
//! where its term is seen (see `stored`): in what a `BIND` or a `SELECT`
//! expression gives, in what `STR`, `sameTerm` or `SEQ` is given. The
//! division, and the `+`, `-`, `*` and unary `-` and `+` over it, become
//! functions of their own ([`DIVIDE`], ...), up to the expression's top or an
//! `IF` or `COALESCE` branch that leads to it. A result past 18 digits goes on
//! as a literal `spareval` cannot read, which only these functions and the
//! answer see, and `wide`, which has such a number computed with and compared
//! by these functions where `spareval` finds no value.
//!
//! `SUM` and `AVG` become aggregates of their own, [`SUM`] and [`AVG`], which
//! add as Jena does (`AccSum`, `AccAvg`), the division in their argument
//! Jena's too: `AVG` divides the total by the count as above, and `SUM` of a
//! single value is that value's term (`AccSum` adds from the second value on:
//! `SUM` of `"42"^^xsd:int` alone is that literal).

use std::collections::HashSet;

use num_bigint::{BigInt, Sign};
use num_traits::{Signed, Zero};
use oxrdf as ox;
use spareval::{AggregateFunctionAccumulator, ExpressionTerm, QueryEvaluator};
use spargebra::Query;
use spargebra::algebra::{AggregateExpression, AggregateFunction, Expression, Function, GraphPattern};

use super::stored::Kept;
use super::{ExactSlot, exact_term, walk};
use crate::order::number;
use crate::order::temporal::{Duration, DurationClass};

/// `a + b`, Jena's.
pub(super) const ADD: &str = "urn:x-beakgraph:add";
/// `a - b`.
pub(super) const SUBTRACT: &str = "urn:x-beakgraph:subtract";
/// `a * b`.
pub(super) const MULTIPLY: &str = "urn:x-beakgraph:multiply";
/// `a / b`.
pub(super) const DIVIDE: &str = "urn:x-beakgraph:divide";
/// `-a`.
pub(super) const NEGATE: &str = "urn:x-beakgraph:negate";
/// `+a`: `a`, if it is a number.
pub(super) const PLUS: &str = "urn:x-beakgraph:plus";
pub(super) const ABS: &str = "urn:x-beakgraph:abs";
pub(super) const CEIL: &str = "urn:x-beakgraph:ceil";
pub(super) const FLOOR: &str = "urn:x-beakgraph:floor";
pub(super) const ROUND: &str = "urn:x-beakgraph:round";
/// The aggregate `SUM` of a variable is made into.
pub(super) const SUM: &str = "urn:x-beakgraph:sum";
/// `SUM` of any other expression, which gives stand-ins (see `stored`).
const SUM_OF: &str = "urn:x-beakgraph:sum-of";
/// The aggregate `AVG` is made into.
pub(super) const AVG: &str = "urn:x-beakgraph:avg";
/// `SUM(DISTINCT ?v)` and `AVG(DISTINCT ?v)`: of each term once, as `stored` has `DISTINCT`.
const SUM_DISTINCT: &str = "urn:x-beakgraph:sum-distinct";
const AVG_DISTINCT: &str = "urn:x-beakgraph:avg-distinct";
/// The same of any other expression, which gives stand-ins.
const SUM_DISTINCT_OF: &str = "urn:x-beakgraph:sum-distinct-of";
const AVG_DISTINCT_OF: &str = "urn:x-beakgraph:avg-distinct-of";

const XSD: &str = "http://www.w3.org/2001/XMLSchema#";

/// Digits after the point of a decimal division that does not end.
const DIVIDE_PRECISION: u32 = 24;

/// The bits a product may have, and what a quotient is made of, a million
/// digits: squared again and again, a number would soon fill any memory. Past
/// them neither has a value.
const MOST_BITS: u64 = 3_321_928;

/// Whether the function `name` is one of those that compute a number, and
/// nothing else, whatever they are given.
pub(super) fn computes(name: &str) -> bool {
    [NEGATE, PLUS, ABS, CEIL, FLOOR, ROUND].contains(&name)
}

/// Whether the function `name` is one of those that compute a number of two,
/// or a date, a time or a duration of what is one ([`moved`], [`scaled`]).
pub(super) fn computes_of_two(name: &str) -> bool {
    [ADD, SUBTRACT, MULTIPLY, DIVIDE].contains(&name)
}

/// What [`query`] made of a query.
#[derive(Clone, Copy, Default)]
pub(super) struct Uses {
    /// The functions or the aggregates of this module.
    pub(super) any: bool,
    /// [`SUM`], which gives a stored term, or one that asks for stored terms.
    pub(super) sum: bool,
}

/// Rewrites `query` (see the module's documentation).
pub(super) fn query(query: &mut Query) -> Uses {
    let mut uses = Uses::default();
    walk::patterns(walk::pattern_of(query), &mut |p| {
        walk::own_expressions(p, &mut |e| {
            walk::expressions(e, &mut |e| {
                if let Expression::FunctionCall(Function::Custom(f), args) = e
                    && super::stored::reads_terms(f.as_str())
                {
                    args.iter_mut().for_each(|a| uses.any |= result(a));
                }
            })
        });
        match p {
            GraphPattern::Extend { expression, .. } => uses.any |= result(expression),
            GraphPattern::Group { aggregates, .. } => {
                for (_, a) in aggregates.iter_mut() {
                    let AggregateExpression::FunctionCall { name, expr, distinct } = a else { continue };
                    let of_variable = matches!(expr, Expression::Variable(_));
                    let own = match name {
                        AggregateFunction::Sum | AggregateFunction::Avg if of_variable && *distinct => {
                            uses.sum = true;
                            if matches!(name, AggregateFunction::Sum) { SUM_DISTINCT } else { AVG_DISTINCT }
                        }
                        AggregateFunction::Sum if of_variable => {
                            uses.sum = true;
                            SUM
                        }
                        AggregateFunction::Sum if *distinct => SUM_DISTINCT_OF,
                        AggregateFunction::Sum => SUM_OF,
                        AggregateFunction::Avg if *distinct => AVG_DISTINCT_OF,
                        AggregateFunction::Avg => AVG,
                        AggregateFunction::Custom(_) => {
                            uses.any |= result(expr);
                            continue;
                        }
                        _ => continue,
                    };
                    *name = AggregateFunction::Custom(ox::NamedNode::new_unchecked(own));
                    *distinct = false;
                    // Each value is added as it is: the division in it Jena's.
                    result(expr);
                    uses.any = true;
                }
            }
            _ => {}
        }
    });
    uses
}

/// Rewrites the arithmetic over a division in `e`, whose value is a result;
/// says whether `e` holds such a division.
fn result(e: &mut Expression) -> bool {
    let call = |name: &str, args: Vec<Expression>| Expression::FunctionCall(Function::Custom(ox::NamedNode::new_unchecked(name)), args);
    match e {
        Expression::Divide(a, b) => {
            result(a);
            result(b);
            *e = call(DIVIDE, vec![(**a).clone(), (**b).clone()]);
            true
        }
        Expression::Add(a, b) | Expression::Subtract(a, b) | Expression::Multiply(a, b) => {
            let below = result(a) | result(b);
            if below {
                let name = match e {
                    Expression::Add(..) => ADD,
                    Expression::Subtract(..) => SUBTRACT,
                    _ => MULTIPLY,
                };
                let (Expression::Add(a, b) | Expression::Subtract(a, b) | Expression::Multiply(a, b)) = e else { unreachable!() };
                *e = call(name, vec![(**a).clone(), (**b).clone()]);
            }
            below
        }
        Expression::UnaryMinus(a) | Expression::UnaryPlus(a) => {
            let below = result(a);
            if below {
                let name = if matches!(e, Expression::UnaryMinus(_)) { NEGATE } else { PLUS };
                let (Expression::UnaryMinus(a) | Expression::UnaryPlus(a)) = e else { unreachable!() };
                *e = call(name, vec![(**a).clone()]);
            }
            below
        }
        // The condition's value is no result.
        Expression::If(_, then, otherwise) => result(then) | result(otherwise),
        Expression::Coalesce(list) => list.iter_mut().fold(false, |any, e| result(e) | any),
        // A triple term's object, and what `stored` made of an expression in such a place.
        Expression::FunctionCall(Function::Triple, args) => args.get_mut(2).is_some_and(result),
        Expression::FunctionCall(Function::Custom(f), args) if super::stored::passes_on(f.as_str()) => args.first_mut().is_some_and(result),
        _ => false,
    }
}

/// `evaluator` with the functions of [`with_arithmetic`], [`SUM`], [`AVG`] and
/// those like them, which read stored terms from `slot`.
pub(super) fn with_functions(evaluator: QueryEvaluator, slot: Option<&ExactSlot>, kept: &Kept) -> QueryEvaluator {
    let aggregate = |evaluator: QueryEvaluator, name: &'static str, average: bool, distinct: bool, slot: Option<&ExactSlot>| {
        let (slot, kept) = (slot.cloned(), kept.clone());
        evaluator.with_custom_aggregate_function(ox::NamedNode::new_unchecked(name), move || {
            let seen = distinct.then(HashSet::new);
            Box::new(Total { slot: slot.clone(), kept: kept.clone(), average, seen, total: None, first: None, count: 0, error: false })
        })
    };
    let evaluator = aggregate(evaluator, SUM, false, false, slot);
    let evaluator = aggregate(evaluator, SUM_OF, false, false, None);
    let evaluator = aggregate(evaluator, AVG, true, false, None);
    let evaluator = aggregate(evaluator, SUM_DISTINCT, false, true, slot);
    let evaluator = aggregate(evaluator, SUM_DISTINCT_OF, false, true, None);
    let evaluator = aggregate(evaluator, AVG_DISTINCT, true, true, slot);
    let evaluator = aggregate(evaluator, AVG_DISTINCT_OF, true, true, None);
    with_arithmetic(evaluator)
}

/// `evaluator` with the functions that compute a number ([`computes`]).
pub(super) fn with_arithmetic(evaluator: QueryEvaluator) -> QueryEvaluator {
    // The time a number takes to read and to write goes with its digits, and more.
    let read = |t: &ox::Term| {
        if let ox::Term::Literal(l) = t {
            super::limits::text(l.value().len());
        }
        Number::of(t)
    };
    type Binary = fn(Number, Number) -> Option<Number>;
    type Other = fn(&ox::Literal, &ox::Literal) -> Option<ox::Term>;
    let binary = |evaluator: QueryEvaluator, name: &str, op: Binary, other: Other| {
        evaluator.with_custom_function(ox::NamedNode::new_unchecked(name), move |args| {
            let [a, b] = args else { return None };
            match (read(a), b) {
                (Some(n), _) => Some(op(n, read(b)?)?.literal().into()),
                (None, ox::Term::Literal(l)) if let ox::Term::Literal(a) = a => other(a, l),
                _ => None,
            }
        })
    };
    let add: Binary = |a, b| Some(arithmetic(a, b, |x, y| x + y, |x, y| x + y, Decimal::add, |x, y| x + y));
    let subtract: Binary = |a, b| Some(arithmetic(a, b, |x, y| x - y, |x, y| x - y, Decimal::subtract, |x, y| x - y));
    let evaluator = binary(evaluator, ADD, add, |a, b| joined(a, b).or_else(|| moved(a, b, false)));
    let evaluator = binary(evaluator, SUBTRACT, subtract, |a, b| moved(a, b, true));
    let evaluator = binary(evaluator, MULTIPLY, multiply, |a, b| scaled(a, b, false));
    let evaluator = binary(evaluator, DIVIDE, divide, |a, b| scaled(a, b, true));
    type Unary = fn(Number) -> Number;
    let unary: [(&str, Unary); 5] = [
        (NEGATE, |n| n.map(|i| -i, |d| Decimal { unscaled: -d.unscaled, scale: d.scale }, |v| -v)),
        (ABS, |n| n.map(|i| i.abs(), |d| Decimal { unscaled: d.unscaled.abs(), scale: d.scale }, f64::abs)),
        (CEIL, |n| n.whole(Whole::Ceil)),
        (FLOOR, |n| n.whole(Whole::Floor)),
        (ROUND, |n| n.whole(Whole::Round)),
    ];
    let evaluator = unary.into_iter().fold(evaluator, |evaluator, (name, op)| {
        evaluator.with_custom_function(ox::NamedNode::new_unchecked(name), move |args| {
            let [a] = args else { return None };
            Some(op(read(a)?).literal().into())
        })
    });
    evaluator.with_custom_function(ox::NamedNode::new_unchecked(PLUS), |args| {
        let [a] = args else { return None };
        Number::of(a)?;
        Some(a.clone())
    })
}

/// [`SUM`] or [`AVG`] of a group: Jena's `AccSum` and `AccAvg`. A value that
/// is not a number makes the aggregate an error.
struct Total {
    /// Where a variable's term is read, `None` where the argument is another
    /// expression, which gives stand-ins, or no term is wanted.
    slot: Option<ExactSlot>,
    kept: Kept,
    average: bool,
    /// The terms added, where each is to be only once.
    seen: Option<HashSet<ox::Term>>,
    total: Option<Number>,
    /// The first value, as it was given.
    first: Option<ox::Term>,
    count: u64,
    error: bool,
}

impl AggregateFunctionAccumulator for Total {
    fn accumulate(&mut self, element: ox::Term) {
        if self.error {
            return;
        }
        let mut element = if self.slot.is_some() { element } else { self.kept.given(&element) };
        if let Some(seen) = &mut self.seen {
            element = self.slot.as_ref().and_then(|slot| exact_term(slot, &element)).unwrap_or(element);
            if !seen.insert(element.clone()) {
                return;
            }
        }
        let Some(n) = Number::of(&element) else {
            self.error = true;
            return;
        };
        self.total = Some(match self.total.take() {
            None => {
                self.first = Some(self.slot.as_ref().and_then(|slot| exact_term(slot, &element)).unwrap_or(element));
                n
            }
            Some(total) => add(n, total),
        });
        self.count += 1;
    }

    fn finish(&mut self) -> Option<ox::Term> {
        if self.error {
            return None;
        }
        let Some(total) = self.total.take() else { return Some(ox::Literal::from(0).into()) };
        if self.average {
            return Some(average(total, self.count)?.literal().into());
        }
        if self.count == 1 {
            return Some(self.kept.keep(self.first.take()?));
        }
        Some(total.literal().into())
    }
}

/// A number of one of the four types Jena computes in (`XSDFuncOp.classifyNumeric`).
#[derive(Clone, Debug)]
pub(super) enum Number {
    Integer(BigInt),
    Decimal(Decimal),
    Float(f32),
    Double(f64),
}

/// To which whole number a decimal is made one (`XSDFuncOp.ceiling`, `floor`, `round`).
#[derive(Clone, Copy)]
pub(super) enum Whole {
    Ceil,
    Floor,
    /// The nearer one, and of two as near the greater.
    Round,
}

/// Whether `l` is of a type derived from `xsd:integer` and not one of it, as
/// `"300"^^xsd:byte`: no number, where `spareval` reads the integer.
pub(super) fn is_misfit(l: &ox::Literal) -> bool {
    l.datatype()
        .as_str()
        .strip_prefix(XSD)
        .is_some_and(|local| local != "integer" && number::is_integer_type(local) && number::parse_integer_of(local, l.value()).is_none())
}

/// The value `spareval` reads of `term`. A decimal past its 18 digits after the
/// point (a stored one, or a division's) is none, but where those past them
/// are zeros: `wide` has it compared and computed with. An integer that is not
/// one of its datatype is none either ([`is_misfit`]).
pub(super) fn read(term: ox::Term) -> ExpressionTerm {
    if let ox::Term::Literal(l) = &term
        && is_misfit(l)
    {
        return ExpressionTerm::OtherTypedLiteral { value: l.value().to_owned(), datatype: l.datatype().into_owned() };
    }
    match ExpressionTerm::from(term) {
        ExpressionTerm::OtherTypedLiteral { value, datatype } if datatype.as_str() == super::XSD_DECIMAL => {
            match Decimal::parse(&value).and_then(|d| d.canonical().parse::<oxsdatatypes::Decimal>().ok()) {
                Some(d) => ExpressionTerm::DecimalLiteral(d),
                None => ExpressionTerm::OtherTypedLiteral { value, datatype },
            }
        }
        other => other,
    }
}

impl Number {
    /// The number `t` is: a literal of a numeric XSD datatype, in its lexical
    /// space (and range).
    pub(super) fn of(t: &ox::Term) -> Option<Number> {
        let ox::Term::Literal(l) = t else { return None };
        let local = l.datatype().as_str().strip_prefix(XSD)?;
        let lexical = l.value();
        Some(match local {
            "decimal" => Number::Decimal(Decimal::parse(lexical)?),
            "float" => Number::Float(number::parse_float(lexical)?),
            "double" => Number::Double(number::parse_double(lexical)?),
            _ => Number::Integer(number::parse_integer_of(local, lexical)?),
        })
    }

    /// The lexical form of Jena's cast of it to `xsd:integer` (`CastXSD`,
    /// `doubleToIntegerLex` and `decimalToIntegerLex`): what is before the point,
    /// so that -0.5 is `-0`. `None` for NaN and the infinities.
    pub(super) fn integer_lexical(&self) -> Option<String> {
        let plain = match self {
            Number::Integer(i) => return Some(i.to_string()),
            Number::Decimal(d) if d.scale == 0 => return Some(d.unscaled.to_string()),
            Number::Decimal(d) => d.plain(),
            Number::Float(_) | Number::Double(_) => {
                let v = self.double();
                if !v.is_finite() {
                    return None;
                }
                // A long, as Java's `Math.round` gives it, by all its digits.
                if v.trunc() == v && v.abs() < 9_223_372_036_854_775_808.0 {
                    return Some((v as i64).to_string());
                }
                v.to_string()
            }
        };
        Some(plain.split('.').next().unwrap_or_default().to_owned())
    }

    /// The lexical form of Jena's cast of a float or a double to `xsd:decimal`
    /// (`doubleToDecimalLex`): the shortest decimal that reads back as it.
    /// `None` for NaN and the infinities, and for the other two, whose own
    /// lexical forms it keeps.
    pub(super) fn decimal_lexical(&self) -> Option<String> {
        let v = match self {
            Number::Float(_) | Number::Double(_) => self.double(),
            _ => return None,
        };
        if !v.is_finite() {
            return None;
        }
        // Java's decimals have no -0.
        let plain = if v == 0.0 { "0".to_owned() } else { v.to_string() };
        Some(if plain.contains('.') { plain } else { format!("{plain}.0") })
    }

    /// Whether it is 0 or NaN, which `xsd:boolean` makes false.
    pub(super) fn is_nothing(&self) -> bool {
        match self {
            Number::Integer(i) => i.is_zero(),
            Number::Decimal(d) => d.unscaled.is_zero(),
            Number::Float(_) | Number::Double(_) => self.double() == 0.0 || self.double().is_nan(),
        }
    }

    /// `XSDFuncOp.compareNumeric`: in the type the two make, a double's and
    /// a float's as Java's `Double.compare` and `Float.compare` (-0 before 0,
    /// NaN after everything).
    pub(super) fn compare(&self, other: &Number) -> std::cmp::Ordering {
        match (self, other) {
            (Number::Double(_), _) | (_, Number::Double(_)) => java_compare(self.double(), other.double()),
            (Number::Float(_), _) | (_, Number::Float(_)) => java_compare(f64::from(self.float()), f64::from(other.float())),
            (Number::Integer(a), Number::Integer(b)) => a.cmp(b),
            _ => {
                let (a, b, _) = self.decimal().expect("exact").aligned(&other.decimal().expect("exact"));
                a.cmp(&b)
            }
        }
    }

    pub(super) fn is_nan(&self) -> bool {
        match self {
            Number::Integer(_) | Number::Decimal(_) => false,
            Number::Float(f) => f.is_nan(),
            Number::Double(d) => d.is_nan(),
        }
    }

    /// The number an operation makes of it, in its type.
    fn map(self, integer: fn(BigInt) -> BigInt, decimal: fn(Decimal) -> Decimal, double: fn(f64) -> f64) -> Number {
        match self {
            Number::Integer(i) => Number::Integer(integer(i)),
            Number::Decimal(d) => Number::Decimal(decimal(d)),
            Number::Float(f) => Number::Float(double(f64::from(f)) as f32),
            Number::Double(d) => Number::Double(double(d)),
        }
    }

    /// `CEIL`, `FLOOR` or `ROUND` of it.
    pub(super) fn whole(self, to: Whole) -> Number {
        match to {
            Whole::Ceil => self.map(|i| i, |d| d.whole(Whole::Ceil), f64::ceil),
            Whole::Floor => self.map(|i| i, |d| d.whole(Whole::Floor), f64::floor),
            Whole::Round => self.map(|i| i, |d| d.whole(Whole::Round), |v| if v.fract() == -0.5 { v.ceil() } else { v.round() }),
        }
    }

    /// The bits an exact number has, about.
    fn bits(&self) -> u64 {
        match self {
            Number::Integer(i) => i.bits(),
            // Its digits after the point are written too, zeros as they may be.
            Number::Decimal(d) => d.unscaled.bits().max(u64::from(d.scale) * 10 / 3),
            Number::Float(_) | Number::Double(_) => 0,
        }
    }

    fn decimal(&self) -> Option<Decimal> {
        match self {
            Number::Integer(i) => Some(Decimal { unscaled: i.clone(), scale: 0 }),
            Number::Decimal(d) => Some(d.clone()),
            _ => None,
        }
    }

    /// `getDouble`: an exact number to the nearest double.
    fn double(&self) -> f64 {
        match self {
            Number::Integer(i) => i.to_string().parse().unwrap_or(f64::NAN),
            Number::Decimal(d) => d.plain().parse().unwrap_or(f64::NAN),
            Number::Float(f) => f64::from(*f),
            Number::Double(d) => *d,
        }
    }

    /// `getFloat`: an exact number to the nearest float.
    fn float(&self) -> f32 {
        match self {
            Number::Integer(i) => i.to_string().parse().unwrap_or(f32::NAN),
            Number::Decimal(d) => d.plain().parse().unwrap_or(f32::NAN),
            Number::Float(f) => *f,
            Number::Double(d) => *d as f32,
        }
    }

    /// Whether it is equal to `other` as Jena compares numbers (`XSDFuncOp.compareNumeric`):
    /// as doubles if either is one, floats, or exactly; NaN to nothing.
    pub(super) fn equals(&self, other: &Number) -> bool {
        match (self, other) {
            (Number::Double(_), _) | (_, Number::Double(_)) => self.double() == other.double(),
            (Number::Float(_), _) | (_, Number::Float(_)) => self.float() == other.float(),
            _ => self.decimal().zip(other.decimal()).is_some_and(|(a, b)| a.stripped() == b.stripped()),
        }
    }

    /// Whether it is exact: an integer or a decimal, whose additions give
    /// the same total in any order.
    pub(super) fn is_exact(&self) -> bool {
        matches!(self, Number::Integer(_) | Number::Decimal(_))
    }

    /// The literal Jena makes of it. A float or a double is written again
    /// when the dataset binds it, the way Jena writes one it computed.
    pub(super) fn literal(&self) -> ox::Literal {
        let (lexical, local) = match self {
            Number::Integer(i) => (i.to_string(), "integer"),
            Number::Decimal(d) => (d.canonical(), "decimal"),
            Number::Float(f) => (format!("{f:e}"), "float"),
            Number::Double(d) => (format!("{d:e}"), "double"),
        };
        let lexical = match lexical.as_str() {
            "inf" => "INF".to_owned(),
            "-inf" => "-INF".to_owned(),
            "NaN" => "NaN".to_owned(),
            _ => lexical,
        };
        ox::Literal::new_typed_literal(lexical, ox::NamedNode::new_unchecked(format!("{XSD}{local}")))
    }
}

/// Java's `Double.compare`: by value, -0 before 0, NaN equal to itself and
/// after everything.
fn java_compare(a: f64, b: f64) -> std::cmp::Ordering {
    use std::cmp::Ordering;
    if a < b {
        return Ordering::Less;
    }
    if a > b {
        return Ordering::Greater;
    }
    let bits = |x: f64| if x.is_nan() { 0x7ff8_0000_0000_0000_i64 } else { x.to_bits() as i64 };
    bits(a).cmp(&bits(b))
}

/// `SUM`'s and `AVG`'s addition of `value` to `total`, as [`Total`] adds.
pub(super) fn add(value: Number, total: Number) -> Number {
    arithmetic(value, total, |x, y| x + y, |x, y| x + y, Decimal::add, |x, y| x + y)
}

/// `AVG`'s division of `total` by `count`, as [`Total`] divides.
pub(super) fn average(total: Number, count: u64) -> Option<Number> {
    divide(total, Number::Integer(BigInt::from(count)))
}

/// `+`, `-` or `*` in the type the operands make: double if either is one,
/// float, decimal, integer.
fn arithmetic(
    a: Number,
    b: Number,
    integer: fn(BigInt, BigInt) -> BigInt,
    float: fn(f32, f32) -> f32,
    decimal: fn(&Decimal, &Decimal) -> Decimal,
    double: fn(f64, f64) -> f64,
) -> Number {
    match (&a, &b) {
        (Number::Double(_), _) | (_, Number::Double(_)) => Number::Double(double(a.double(), b.double())),
        (Number::Float(_), _) | (_, Number::Float(_)) => Number::Float(float(a.float(), b.float())),
        (Number::Integer(x), Number::Integer(y)) => Number::Integer(integer(x.clone(), y.clone())),
        _ => Number::Decimal(decimal(&a.decimal().expect("exact"), &b.decimal().expect("exact"))),
    }
}

/// Whether two numbers have no more than [`MOST_BITS`].
fn few_bits(a: &Number, b: &Number) -> bool {
    a.bits().saturating_add(b.bits()) <= MOST_BITS
}

fn multiply(a: Number, b: Number) -> Option<Number> {
    few_bits(&a, &b).then(|| arithmetic(a, b, |x, y| x * y, |x, y| x * y, Decimal::multiply, |x, y| x * y))
}

/// `/`: a division of integers or decimals is a decimal (an error by zero);
/// of floats or doubles, IEEE's.
fn divide(a: Number, b: Number) -> Option<Number> {
    if !few_bits(&a, &b) {
        return None;
    }
    Some(match (&a, &b) {
        (Number::Double(_), _) | (_, Number::Double(_)) => Number::Double(a.double() / b.double()),
        (Number::Float(_), _) | (_, Number::Float(_)) => Number::Float(a.float() / b.float()),
        _ => Number::Decimal(a.decimal()?.divide(&b.decimal()?)?),
    })
}

/// `a + b` of two strings, one after the other, as Jena has it.
fn joined(a: &ox::Literal, b: &ox::Literal) -> Option<ox::Term> {
    if [a, b].iter().any(|l| l.datatype() != ox::vocab::xsd::STRING) {
        return None;
    }
    super::limits::made(a.value().len() + b.value().len());
    Some(ox::Literal::new_simple_literal([a.value(), b.value()].concat()).into())
}

/// `a + b`, or `a - b` where `less`, of dates, times and durations, as
/// `spareval` has them: asked where one of them is computed here ([`scaled`]).
fn moved(a: &ox::Literal, b: &ox::Literal, less: bool) -> Option<ox::Term> {
    use ExpressionTerm::{
        DateLiteral as Date, DateTimeLiteral as DateTime, DayTimeDurationLiteral as DayTime, DurationLiteral as Both, TimeLiteral as Time,
        YearMonthDurationLiteral as YearMonth,
    };
    let duration = |t: ExpressionTerm| -> Option<oxsdatatypes::Duration> {
        match t {
            Both(d) => Some(d),
            DayTime(d) => Some(d.into()),
            YearMonth(d) => Some(d.into()),
            _ => None,
        }
    };
    let value = |l: &ox::Literal| ExpressionTerm::from(ox::Term::from(l.clone()));
    let made = match (value(a), value(b)) {
        (DateTime(a), DateTime(b)) if less => DayTime(a.checked_sub(b)?),
        (Date(a), Date(b)) if less => DayTime(a.checked_sub(b)?),
        (Time(a), Time(b)) if less => DayTime(a.checked_sub(b)?),
        (DayTime(a), DayTime(b)) => DayTime(if less { a.checked_sub(b)? } else { a.checked_add(b)? }),
        (YearMonth(a), YearMonth(b)) => YearMonth(if less { a.checked_sub(b)? } else { a.checked_add(b)? }),
        (Time(_), YearMonth(_)) => return None,
        (a, b) => {
            let b = duration(b)?;
            match a {
                DateTime(a) => DateTime(if less { a.checked_sub_duration(b)? } else { a.checked_add_duration(b)? }),
                Date(a) => Date(if less { a.checked_sub_duration(b)? } else { a.checked_add_duration(b)? }),
                Time(a) => Time(if less { a.checked_sub_duration(b)? } else { a.checked_add_duration(b)? }),
                a => {
                    let a = duration(a)?;
                    Both(if less { a.checked_sub(b)? } else { a.checked_add(b)? })
                }
            }
        }
    };
    Some(made.into())
}

/// `a * b`, or `a / b` where `over`, `a` a duration, as Jena computes them
/// (`NodeValueOps`): a duration times a number, one of days and times only, and
/// over a number; and how many times one duration another is. The result
/// is of the datatype `a` is of and in its least form, as `+` gives it here.
fn scaled(a: &ox::Literal, b: &ox::Literal, over: bool) -> Option<ox::Term> {
    let read = |l: &ox::Literal| {
        l.datatype().as_str().strip_prefix(XSD).filter(|local| local.ends_with("uration"))?;
        super::limits::text(l.value().len());
        match super::temporal::Temporal::of(&l.clone().into())? {
            super::temporal::Temporal::Duration(d) if d.valued() => Some(d),
            _ => None,
        }
    };
    let duration: Duration = read(a)?;
    let Some(by) = Number::of(&b.clone().into()) else {
        let ratio = if over { duration.ratio(&read(b)?)? } else { return None };
        return Some(ox::Literal::new_typed_literal(Number::Double(ratio).decimal_lexical()?, ox::vocab::xsd::DECIMAL).into());
    };
    if (!over && duration.class() != DurationClass::DayTime) || by.bits() > MOST_BITS {
        return None;
    }
    let by = match by.decimal() {
        Some(exact) => exact,
        None => Decimal::parse(&by.decimal_lexical()?)?,
    };
    let one = ten_to(by.scale);
    let lexical = if over { duration.times(&one, &by.unscaled) } else { duration.times(&by.unscaled, &one) }?;
    Some(ox::Literal::new_typed_literal(lexical, a.datatype().into_owned()).into())
}

/// A `BigDecimal`: `unscaled / 10^scale`.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct Decimal {
    unscaled: BigInt,
    scale: u32,
}

fn ten_to(n: u32) -> BigInt {
    num_traits::pow(BigInt::from(10), n as usize)
}

/// `n`, which is not zero, with every factor `by` divided out, and how many
/// there were: by its powers, each the square of the one before, as one at a
/// time would take as many divisions as a number of a megabyte has digits.
fn divided_out(n: &BigInt, by: u32) -> (BigInt, u32) {
    let (mut rest, mut times) = (n.clone(), 0);
    let mut powers = vec![(BigInt::from(by), 1u32)];
    while let Some((power, exponent)) = powers.last() {
        let (quotient, remainder) = num_integer::Integer::div_rem(&rest, power);
        if !remainder.is_zero() {
            break;
        }
        (rest, times) = (quotient, times + exponent);
        let square = (power * power, exponent * 2);
        powers.push(square);
    }
    // What is left has fewer than the last power tried.
    while let Some((power, exponent)) = powers.pop() {
        let (quotient, remainder) = num_integer::Integer::div_rem(&rest, &power);
        if remainder.is_zero() {
            (rest, times) = (quotient, times + exponent);
        }
    }
    (rest, times)
}

impl Decimal {
    /// An `xsd:decimal` lexical form's value.
    pub(super) fn parse(lexical: &str) -> Option<Decimal> {
        let (unscaled, scale) = number::parse_decimal(lexical)?;
        Some(Decimal { unscaled, scale })
    }

    fn aligned(&self, other: &Decimal) -> (BigInt, BigInt, u32) {
        let scale = self.scale.max(other.scale);
        (&self.unscaled * ten_to(scale - self.scale), &other.unscaled * ten_to(scale - other.scale), scale)
    }

    fn add(&self, other: &Decimal) -> Decimal {
        let (a, b, scale) = self.aligned(other);
        Decimal { unscaled: a + b, scale }
    }

    fn subtract(&self, other: &Decimal) -> Decimal {
        let (a, b, scale) = self.aligned(other);
        Decimal { unscaled: a - b, scale }
    }

    fn multiply(&self, other: &Decimal) -> Decimal {
        Decimal { unscaled: &self.unscaled * &other.unscaled, scale: self.scale + other.scale }
    }

    /// `decimalDivide`: the exact quotient if it ends, else 24 digits after the
    /// point, rounded half to even; `None` for a divisor of zero.
    fn divide(&self, other: &Decimal) -> Option<Decimal> {
        if other.unscaled.is_zero() {
            return None;
        }
        // self / other = numerator / (divisor * 10^scale), the divisor positive.
        let (mut numerator, divisor) = if other.unscaled.is_negative() {
            (-&self.unscaled, -&other.unscaled)
        } else {
            (self.unscaled.clone(), other.unscaled.clone())
        };
        let scale = self.scale.saturating_sub(other.scale);
        numerator *= ten_to(other.scale.saturating_sub(self.scale));
        // It ends when the numerator has each prime factor of the divisor but 2 and 5.
        let (rest, twos) = divided_out(&divisor, 2);
        let (rest, fives) = divided_out(&rest, 5);
        let (quotient, remainder) = num_integer::Integer::div_rem(&numerator, &rest);
        if remainder.is_zero() {
            let more = twos.max(fives);
            let rest = num_traits::pow(BigInt::from(2), (more - twos) as usize) * num_traits::pow(BigInt::from(5), (more - fives) as usize);
            return Some(Decimal { unscaled: quotient * rest, scale: scale + more }.stripped());
        }
        let two = BigInt::from(2);
        let denominator = divisor * ten_to(scale);
        let scaled = numerator * ten_to(DIVIDE_PRECISION);
        let (quotient, remainder) = num_integer::Integer::div_rem(&scaled, &denominator);
        // Half to even, on magnitudes; the quotient rounds away from zero.
        let twice: BigInt = remainder.abs() * 2;
        let up = match twice.cmp(&denominator) {
            std::cmp::Ordering::Greater => true,
            std::cmp::Ordering::Less => false,
            std::cmp::Ordering::Equal => (&quotient % &two) != BigInt::zero(),
        };
        let quotient = if up { if scaled.sign() == Sign::Minus { quotient - 1 } else { quotient + 1 } } else { quotient };
        Some(Decimal { unscaled: quotient, scale: DIVIDE_PRECISION })
    }

    /// Without trailing zeros: the same value at its least scale.
    fn stripped(&self) -> Decimal {
        if self.unscaled.is_zero() || self.scale == 0 {
            return Decimal { unscaled: self.unscaled.clone(), scale: 0 };
        }
        let (rest, zeros) = divided_out(&self.unscaled, 10);
        // Of a whole number's zeros, those past the point stay.
        Decimal { unscaled: rest * ten_to(zeros.saturating_sub(self.scale)), scale: self.scale.saturating_sub(zeros) }
    }

    /// `toPlainString`.
    fn plain(&self) -> String {
        let digits = self.unscaled.abs().to_string();
        let sign = if self.unscaled.is_negative() { "-" } else { "" };
        let scale = self.scale as usize;
        if scale == 0 {
            return format!("{sign}{digits}");
        }
        let digits = if digits.len() <= scale { format!("{}{digits}", "0".repeat(scale + 1 - digits.len())) } else { digits };
        let (int, frac) = digits.split_at(digits.len() - scale);
        format!("{sign}{int}.{frac}")
    }

    /// `XSDNumUtils.canonicalDecimalStrWithDot`: no trailing zeros, and `.0`
    /// for a whole number.
    pub(super) fn canonical(&self) -> String {
        let s = self.stripped();
        if s.scale == 0 { format!("{}.0", s.unscaled) } else { s.plain() }
    }

    fn whole(&self, to: Whole) -> Decimal {
        let one = ten_to(self.scale);
        let unscaled = match to {
            Whole::Floor => num_integer::Integer::div_floor(&self.unscaled, &one),
            Whole::Ceil => -num_integer::Integer::div_floor(&-&self.unscaled, &one),
            Whole::Round => num_integer::Integer::div_floor(&(&self.unscaled * 2 + &one), &(&one * 2)),
        };
        Decimal { unscaled, scale: 0 }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn d(s: &str) -> Decimal {
        Decimal::parse(s).unwrap()
    }

    fn quotient(a: &str, b: &str) -> String {
        d(a).divide(&d(b)).unwrap().canonical()
    }

    #[test]
    fn divisions_are_jenas() {
        assert_eq!(quotient("1", "3"), "0.333333333333333333333333");
        assert_eq!(quotient("2.0", "3"), "0.666666666666666666666667");
        assert_eq!(quotient("-2", "3"), "-0.666666666666666666666667");
        assert_eq!(quotient("2", "-3"), "-0.666666666666666666666667");
        assert_eq!(quotient("10", "4"), "2.5");
        assert_eq!(quotient("1.5", "0.5"), "3.0");
        assert_eq!(quotient("100", "8"), "12.5");
        assert_eq!(quotient("1.0", "7"), "0.142857142857142857142857");
        assert_eq!(quotient("1", "1073741824"), "0.000000000931322574615478515625");
        assert_eq!(quotient("0", "5"), "0.0");
        assert!(d("1").divide(&d("0.0")).is_none());
        // Half to even at the 24th digit: 1/8 ends; 5e-25 / 1 is exact too.
        assert_eq!(quotient("0.0000000000000000000000005", "1"), "0.0000000000000000000000005");
        let third = d("1").divide(&d("3")).unwrap();
        assert_eq!(third.multiply(&d("3")).canonical(), "0.999999999999999999999999");
    }

    /// The factors taken out by powers are those taken out one at a time, and
    /// a number with very many is no longer to divide than to read.
    #[test]
    fn factors_are_divided_out_by_powers() {
        for by in [2u32, 5, 10] {
            for times in [0u32, 1, 2, 3, 6, 7, 8, 31, 100] {
                for rest in [1i64, -1, 3, 7, 21, -999, 123_457] {
                    let n = BigInt::from(rest) * num_traits::pow(BigInt::from(by), times as usize);
                    assert_eq!(divided_out(&n, by), (BigInt::from(rest), times), "{rest} * {by}^{times}");
                }
            }
        }
        let small = format!("0.{}1", "0".repeat(100_000));
        let began = std::time::Instant::now();
        assert_eq!(quotient(&small, "1"), small);
        assert_eq!(quotient("1", &small), format!("1{}.0", "0".repeat(100_001)));
        assert_eq!(quotient(&small, &small), "1.0");
        assert_eq!(quotient("300", "-0.00012"), "-2500000.0");
        assert_eq!(d(&format!("1200.{}", "0".repeat(50_000))).canonical(), "1200.0");
        assert!(began.elapsed() < std::time::Duration::from_secs(20), "{:?}", began.elapsed());
    }

    #[test]
    fn decimals_are_written_as_jena_writes_them() {
        assert_eq!(d("3.000").canonical(), "3.0");
        assert_eq!(d("-0.50").canonical(), "-0.5");
        assert_eq!(d("0.0").canonical(), "0.0");
        assert_eq!(d("007").canonical(), "7.0");
        assert_eq!(d(".5").canonical(), "0.5");
    }

    #[test]
    fn decimals_are_made_whole_as_jena_makes_them() {
        let whole = |s: &str| [Whole::Ceil, Whole::Floor, Whole::Round].map(|to| d(s).whole(to).canonical());
        assert_eq!(whole("2.5"), ["3.0", "2.0", "3.0"]);
        assert_eq!(whole("-2.5"), ["-2.0", "-3.0", "-2.0"]);
        assert_eq!(whole("-2.51"), ["-2.0", "-3.0", "-3.0"]);
        assert_eq!(whole("-0.4999999999999999999999"), ["0.0", "-1.0", "0.0"]);
        assert_eq!(whole("7.00"), ["7.0", "7.0", "7.0"]);
        assert_eq!(whole("0"), ["0.0", "0.0", "0.0"]);
    }

    /// `spareval` is given a decimal it holds, and no other rounded.
    #[test]
    fn a_decimal_past_what_spareval_holds_is_not_rounded() {
        let decimal = |s: &str| read(ox::Literal::new_typed_literal(s, ox::vocab::xsd::DECIMAL).into());
        for held in ["1.5", "0.123456789012345678", "1.50000000000000000000000000", "-100000000000000000000.0"] {
            assert!(matches!(decimal(held), ExpressionTerm::DecimalLiteral(_)), "{held}");
        }
        for past in ["0.1234567890123456789", "0.0000000000000000001", "123456789012345678901234567890.5"] {
            assert!(matches!(decimal(past), ExpressionTerm::OtherTypedLiteral { .. }), "{past}");
        }
    }

    #[test]
    fn an_integer_past_its_datatype_is_no_number() {
        let integer = |s: &str, datatype: &str| {
            read(ox::Literal::new_typed_literal(s, ox::NamedNode::new_unchecked(format!("{XSD}{datatype}"))).into())
        };
        for (held, datatype) in [("127", "byte"), ("-128", "byte"), ("300", "short"), ("300", "integer"), ("0", "nonNegativeInteger")] {
            assert!(matches!(integer(held, datatype), ExpressionTerm::IntegerLiteral(_)), "{held} {datatype}");
        }
        for (past, datatype) in [("300", "byte"), ("-1", "unsignedInt"), ("0", "positiveInteger"), ("99999999999", "int")] {
            assert!(matches!(integer(past, datatype), ExpressionTerm::OtherTypedLiteral { .. }), "{past} {datatype}");
        }
    }
}
