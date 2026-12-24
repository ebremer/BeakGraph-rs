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
//! answer see; where an expression reads it again, from a variable it was
//! bound to, the dataset gives `spareval` its 18 digits.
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

/// `evaluator` with [`ADD`], [`SUBTRACT`], [`MULTIPLY`], [`DIVIDE`],
/// [`NEGATE`], [`PLUS`], [`SUM`], [`AVG`] and those like them, which read stored terms from `slot`.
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
    let binary = |evaluator: QueryEvaluator, name: &str, op: fn(Number, Number) -> Option<Number>| {
        evaluator.with_custom_function(ox::NamedNode::new_unchecked(name), move |args| {
            let [a, b] = args else { return None };
            Some(op(Number::of(a)?, Number::of(b)?)?.literal().into())
        })
    };
    let evaluator = binary(evaluator, ADD, |a, b| Some(arithmetic(a, b, |x, y| x + y, |x, y| x + y, Decimal::add, |x, y| x + y)));
    let evaluator = binary(evaluator, SUBTRACT, |a, b| Some(arithmetic(a, b, |x, y| x - y, |x, y| x - y, Decimal::subtract, |x, y| x - y)));
    let evaluator = binary(evaluator, MULTIPLY, |a, b| Some(arithmetic(a, b, |x, y| x * y, |x, y| x * y, Decimal::multiply, |x, y| x * y)));
    let evaluator = binary(evaluator, DIVIDE, divide);
    let evaluator = evaluator.with_custom_function(ox::NamedNode::new_unchecked(NEGATE), |args| {
        let [a] = args else { return None };
        Some(
            match Number::of(a)? {
                Number::Integer(i) => Number::Integer(-i),
                Number::Decimal(d) => Number::Decimal(Decimal { unscaled: -d.unscaled, scale: d.scale }),
                Number::Float(f) => Number::Float(-f),
                Number::Double(d) => Number::Double(-d),
            }
            .literal()
            .into(),
        )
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

/// The value `spareval` reads of `term`: a decimal past its 18 digits after the
/// point (a stored one, or a division's) rounded to them.
pub(super) fn read(term: ox::Term) -> ExpressionTerm {
    match ExpressionTerm::from(term) {
        ExpressionTerm::OtherTypedLiteral { value, datatype } if datatype.as_str() == super::XSD_DECIMAL => {
            match Decimal::parse(&value).and_then(|d| d.rounded(18).canonical().parse::<oxsdatatypes::Decimal>().ok()) {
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

/// `/`: a division of integers or decimals is a decimal (an error by zero);
/// of floats or doubles, IEEE's.
fn divide(a: Number, b: Number) -> Option<Number> {
    Some(match (&a, &b) {
        (Number::Double(_), _) | (_, Number::Double(_)) => Number::Double(a.double() / b.double()),
        (Number::Float(_), _) | (_, Number::Float(_)) => Number::Float(a.float() / b.float()),
        _ => Number::Decimal(a.decimal()?.divide(&b.decimal()?)?),
    })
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

    /// The value with at most `digits` after the point, rounded half to even:
    /// what `spareval` can hold of it.
    pub(super) fn rounded(&self, digits: u32) -> Decimal {
        if self.scale <= digits {
            return self.clone();
        }
        let divisor = ten_to(self.scale - digits);
        let (quotient, remainder) = num_integer::Integer::div_rem(&self.unscaled, &divisor);
        let twice: BigInt = remainder.abs() * 2;
        let up = match twice.cmp(&divisor) {
            std::cmp::Ordering::Greater => true,
            std::cmp::Ordering::Less => false,
            std::cmp::Ordering::Equal => !(&quotient % BigInt::from(2)).is_zero(),
        };
        let quotient = if up { if self.unscaled.is_negative() { quotient - 1 } else { quotient + 1 } } else { quotient };
        Decimal { unscaled: quotient, scale: digits }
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
        assert_eq!(d("0.333333333333333333333333").rounded(18).canonical(), "0.333333333333333333");
        assert_eq!(d("0.666666666666666666666667").rounded(18).canonical(), "0.666666666666666667");
        assert_eq!(d("-0.0000000000000000005").rounded(18).canonical(), "0.0");
        assert_eq!(d("-0.0000000000000000015").rounded(18).canonical(), "-0.000000000000000002");
    }
}
