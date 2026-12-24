//! Numbers past those `spareval` holds, computed with and compared as Jena does.
//!
//! `spareval`'s integers have 64 bits and its decimals 18 digits after the
//! point and some 20 before it, where Jena's are Java's `BigInteger` and
//! `BigDecimal`. A literal past them is one of an unknown datatype to it, with
//! which nothing can be computed and to which nothing compares; a sum or a
//! product past them has no value. So `9223372036854775807 + 1` was an error,
//! and `FILTER(?v > 0)` dropped each row with such a number.
//!
//! [`query`] leaves each operation of a query as it is, and has it computed
//! again where it gives no value: `a + b` is made
//! `COALESCE(a + b, ADD(a, b))`, `ADD` being `numeric`'s. Where `spareval` has
//! the numbers, which is nearly always, it costs nothing. Arithmetic within
//! arithmetic is copied once, as a whole, and so are the operands of a
//! comparison: `a + b < c` is made
//! `COALESCE(a + b < c, LESS(ADD(a, b), c))`.
//!
//! A comparison that has no value is most often one of what is no number:
//! `?s ?p ?v FILTER(?v > 5)` compares every IRI and string. It is computed
//! again only once one such number was met, where it needs one to have a value
//! ([`MET`], [`notice`]): where its operands are variables, and constants that
//! `spareval` holds.
//!
//! What `spareval` rounds is not asked first. A quotient has 18 digits after
//! the point there and 24 or more in Jena (`1/3 > 0.333333333333333333` is
//! true): two such are in the order their rounded values are, unless those are equal, and are computed again if they
//! are; where a rounded number is computed with, all of it is computed here,
//! and by `spareval` what has no value here ([`Exactness`]).
//!
//! NaN is less than nothing and greater than nothing, as XPath has it, where
//! `spareval` finds no value and Jena puts it after all others.
//!
//! What else is computed here, as it is where `spareval` has no value or
//! another:
//!
//! - A constant that is not one of its datatype, as `"300"^^xsd:byte`, is no
//!   number. `spareval` reads one, so it is given a datatype `spareval` does
//!   not read ([`stored::unread`]), and so is what `STRDT` makes of one.
//! - A duration times or over a number, and over another duration, for which
//!   `spareval` has no value ([`numeric`]).
//! - `"a" + "b"`, which is `"ab"` in Jena, and what is compared with it.
//! - The effective boolean value of a string with a language, that of the
//!   string (SPARQL 1.1 §17.2.2), for which `spareval` has none.
//!
//! What a rewrite copies is bounded ([`COPIED`]): of a query with very many
//! operations within one another, each holding the one before in what is not
//! arithmetic, the outer ones are left as they are.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use oxrdf as ox;
use spareval::{ExpressionTerm, QueryEvaluator};
use spargebra::Query;
use spargebra::algebra::{Expression, Function, GraphPattern};

use super::numeric::{self, Number};
use super::temporal::Temporal;
use super::{stored, walk};
use crate::order::{Value, typed_value_of};

/// What the names of the functions here begin with, but for `numeric`'s.
const PREFIX: &str = "urn:x-beakgraph:wide:";
/// `MET()`: true once an expression was given a number [`notice`] knows; an error before.
const MET: &str = "urn:x-beakgraph:wide:met";
const EQUAL: &str = "urn:x-beakgraph:wide:equal";
const LESS: &str = "urn:x-beakgraph:wide:less";
const LESS_OR_EQUAL: &str = "urn:x-beakgraph:wide:less-or-equal";
const GREATER: &str = "urn:x-beakgraph:wide:greater";
const GREATER_OR_EQUAL: &str = "urn:x-beakgraph:wide:greater-or-equal";
/// The effective boolean value of a number, or of a string.
const TRUTH: &str = "urn:x-beakgraph:wide:truth";
/// `isNumeric`.
const NUMERIC: &str = "urn:x-beakgraph:wide:numeric";
/// `CAST(e, T)`: Jena's cast of a value to a type of numbers.
const CAST: &str = "urn:x-beakgraph:wide:cast";
/// `STRDT` with an integer type, of what is none of it a literal [`stored::unread`] makes.
const TYPED: &str = "urn:x-beakgraph:wide:typed";

const XSD: &str = "http://www.w3.org/2001/XMLSchema#";

/// The expressions a rewrite may copy in all: more than a query of a megabyte
/// has operands, and some twenty megabytes.
const COPIED: usize = 1 << 18;

/// Whether an expression was given a number [`notice`] knows.
pub(super) type Met = Arc<AtomicBool>;

/// Notes in `met` that `value`, given to an expression, is a number that
/// `spareval` does not hold, or does not compare: NaN.
pub(super) fn notice(met: &Met, value: &ExpressionTerm) {
    if !met.load(Ordering::Relaxed) && unheld(value) {
        met.store(true, Ordering::Relaxed);
    }
}

fn unheld(value: &ExpressionTerm) -> bool {
    match value {
        ExpressionTerm::OtherTypedLiteral { datatype, .. } => {
            datatype.as_str().starts_with(XSD) && Number::of(&value.clone().into()).is_some()
        }
        ExpressionTerm::DoubleLiteral(d) => f64::from(*d).is_nan(),
        ExpressionTerm::FloatLiteral(f) => f32::from(*f).is_nan(),
        ExpressionTerm::Triple(t) => unheld(&t.object),
        _ => false,
    }
}

/// Whether the function `name` is one of those here or of `numeric`'s that
/// give a number or a boolean.
pub(super) fn gives_plain(name: &str) -> bool {
    name.starts_with(PREFIX) || numeric::computes(name)
}

/// Rewrites `query` (see the module's documentation); says whether it calls a
/// function of this module now.
pub(super) fn query(query: &mut Query) -> bool {
    let mut rewriter = Rewriter { copies: walk::Copies::of(COPIED), any: false };
    walk::patterns(walk::pattern_of(query), &mut |p| {
        let condition = matches!(p, GraphPattern::Filter { .. } | GraphPattern::LeftJoin { .. });
        walk::own_expressions(p, &mut |e| if condition { rewriter.condition(e) } else { rewriter.value(e) });
    });
    rewriter.any
}

/// Where a number `spareval` does not hold may come from in what an expression gives.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Width {
    /// From nowhere.
    Held,
    /// From a variable alone: one was given to an expression, if there is one.
    Given,
    /// It may be computed.
    Made,
    /// It is a constant that is one.
    Written,
}

/// What the number `spareval` computes for an expression is to the one Jena computes.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Exactness {
    /// The same, or none.
    Same,
    /// That one rounded, or none: of two of them one is no less than the other
    /// if it is not in Jena.
    Rounded,
    /// One computed from such.
    Other,
}

fn call(name: &str, args: Vec<Expression>) -> Expression {
    Expression::FunctionCall(Function::Custom(ox::NamedNode::new_unchecked(name)), args)
}

fn boolean(b: bool) -> Expression {
    Expression::Literal(ox::Literal::from(b))
}

fn or_else(first: Expression, then: Expression) -> Expression {
    Expression::Coalesce(vec![first, then])
}

fn not(e: Expression) -> Expression {
    Expression::Not(Box::new(e))
}

fn when(condition: Expression, then: Expression, otherwise: Expression) -> Expression {
    Expression::If(Box::new(condition), Box::new(then), Box::new(otherwise))
}

/// `own`, computed only once a number of `width` can have been met.
fn guarded(own: Expression, width: Width) -> Expression {
    if width == Width::Given { when(call(MET, Vec::new()), own, boolean(false)) } else { own }
}

/// Takes `e` out, leaving something in its place.
fn take(e: &mut Expression) -> Expression {
    std::mem::replace(e, boolean(false))
}

/// The local name of the type of numbers that `f` casts to, if it is such a cast.
fn cast_to_number(f: &Function) -> Option<&str> {
    match f {
        Function::Custom(f) => f.as_str().strip_prefix(XSD).filter(|local| stored::cast_by_value(local)),
        _ => None,
    }
}

/// Whether `e` computes a number of the numbers its operands are: the operation
/// is copied with them ([`own`]). An `IF` is one, whose branches may be.
pub(super) fn computes(e: &Expression) -> bool {
    match e {
        Expression::Add(..)
        | Expression::Subtract(..)
        | Expression::Multiply(..)
        | Expression::Divide(..)
        | Expression::UnaryMinus(_)
        | Expression::UnaryPlus(_)
        | Expression::If(..) => true,
        Expression::FunctionCall(f, args) => {
            let one = matches!(f, Function::Abs | Function::Ceil | Function::Floor | Function::Round) || cast_to_number(f).is_some();
            // What `stored` left for `spareval` is a number that it holds.
            one && args.len() == 1 && !stored::reads_left(&args[0])
        }
        _ => false,
    }
}

/// `e`, computed by the functions of `numeric` and [`CAST`] in place of `spareval`'s.
fn own(e: &Expression) -> Expression {
    if !computes(e) {
        return e.clone();
    }
    match e {
        Expression::Add(a, b) => call(numeric::ADD, vec![own(a), own(b)]),
        Expression::Subtract(a, b) => call(numeric::SUBTRACT, vec![own(a), own(b)]),
        Expression::Multiply(a, b) => call(numeric::MULTIPLY, vec![own(a), own(b)]),
        Expression::Divide(a, b) => call(numeric::DIVIDE, vec![own(a), own(b)]),
        Expression::UnaryMinus(a) => call(numeric::NEGATE, vec![own(a)]),
        Expression::UnaryPlus(a) => call(numeric::PLUS, vec![own(a)]),
        Expression::If(c, a, b) => when((**c).clone(), own(a), own(b)),
        Expression::FunctionCall(f, args) => {
            let arg = own(&args[0]);
            match f {
                Function::Abs => call(numeric::ABS, vec![arg]),
                Function::Ceil => call(numeric::CEIL, vec![arg]),
                Function::Floor => call(numeric::FLOOR, vec![arg]),
                Function::Round => call(numeric::ROUND, vec![arg]),
                Function::Custom(target) => call(CAST, vec![arg, Expression::NamedNode(target.clone())]),
                _ => unreachable!("computes a number"),
            }
        }
        _ => unreachable!("computes a number"),
    }
}

/// Where a number `spareval` does not hold may come from in what `e` gives.
fn width(e: &Expression) -> Width {
    match e {
        // Its value is asked here, where it is known to be none.
        Expression::Literal(l) if is_unread(l) => Width::Written,
        Expression::Literal(l) => {
            let term = ox::Term::from(l.clone());
            if Number::of(&term).is_some() && unheld(&term.into()) { Width::Written } else { Width::Held }
        }
        Expression::Variable(_) => Width::Given,
        Expression::If(_, a, b) => either(width(a), width(b)),
        Expression::Coalesce(list) => list.iter().map(width).fold(Width::Held, either),
        Expression::UnaryPlus(a) => width(a),
        Expression::Add(..) | Expression::Subtract(..) | Expression::Multiply(..) | Expression::Divide(..) | Expression::UnaryMinus(_) => {
            Width::Made
        }
        Expression::FunctionCall(f, args) => match f {
            Function::Abs | Function::Ceil | Function::Floor | Function::Round | Function::StrDt | Function::Object => Width::Made,
            Function::Triple => args.get(2).map_or(Width::Held, width).min(Width::Made),
            Function::Custom(name) if gives_text(name.as_str()) => Width::Held,
            // Of the others, those that are not ours give no such number.
            Function::Custom(name) if name.as_str().starts_with("urn:x-beakgraph:") || cast_to_number(f).is_some() => Width::Made,
            _ => Width::Held,
        },
        _ => Width::Held,
    }
}

/// The width of what is one of two: a constant that is one of them may be the other.
fn either(a: Width, b: Width) -> Width {
    if a == b { a } else { a.max(b).min(Width::Made) }
}

/// Whether `name` is a function of ours that gives a string, an IRI, a boolean or a small number.
fn gives_text(name: &str) -> bool {
    stored::gives_plain(name)
        || super::seq::gives_plain(name)
        || [super::EXACT_STR, super::EXACT_DATATYPE].contains(&name)
        // Those here, but for the one that casts.
        || (name.starts_with(PREFIX) && ![CAST, TYPED].contains(&name))
}

/// Whether `l` is a constant [`Rewriter::constant`] has made no number.
fn is_unread(l: &ox::Literal) -> bool {
    l.datatype().as_str().starts_with("urn:")
        && matches!(&*stored::as_written(&l.clone().into()), ox::Term::Literal(l) if numeric::is_misfit(l))
}

/// Whether `e` computes with a product or a quotient that may be a duration's.
fn scales(e: &Expression) -> bool {
    match e {
        Expression::Multiply(a, b) | Expression::Divide(a, b) => may_be_duration(a) || scales(b),
        Expression::Add(a, b) | Expression::Subtract(a, b) => scales(a) || scales(b),
        Expression::UnaryPlus(a) | Expression::UnaryMinus(a) => scales(a),
        Expression::If(_, a, b) => scales(a) || scales(b),
        Expression::FunctionCall(_, args) if computes(e) => scales(&args[0]),
        _ => false,
    }
}

/// Whether `e` may give a duration, or be computed of one.
fn may_be_duration(e: &Expression) -> bool {
    match e {
        Expression::Variable(_) => true,
        // Of two dates too, or two times.
        Expression::Literal(l) => Number::of(&l.clone().into()).is_none(),
        Expression::Add(a, b) | Expression::Subtract(a, b) => may_be_duration(a) || may_be_duration(b),
        Expression::Multiply(a, b) | Expression::Divide(a, b) => may_be_duration(a) || scales(b),
        Expression::UnaryPlus(a) | Expression::UnaryMinus(a) => may_be_duration(a),
        Expression::If(_, a, b) => may_be_duration(a) || may_be_duration(b),
        Expression::Coalesce(list) => list.iter().any(may_be_duration),
        Expression::FunctionCall(f, args) => match f {
            Function::Timezone | Function::Adjust | Function::StrDt | Function::Object | Function::Now => true,
            _ if computes(e) => scales(&args[0]),
            Function::Custom(name) => !gives_text(name.as_str()),
            _ => false,
        },
        _ => false,
    }
}

/// Whether `e` may give a number.
fn may_be_number(e: &Expression) -> bool {
    match e {
        Expression::Literal(l) => is_unread(l) || Number::of(&l.clone().into()).is_some(),
        Expression::If(_, a, b) => may_be_number(a) || may_be_number(b),
        Expression::Coalesce(list) => list.iter().any(may_be_number),
        Expression::FunctionCall(f, _) => match f {
            Function::Rand
            | Function::StrLen
            | Function::Year
            | Function::Month
            | Function::Day
            | Function::Hours
            | Function::Minutes
            | Function::Seconds => true,
            Function::Custom(name) => !gives_text(name.as_str()),
            _ => width(e) != Width::Held,
        },
        _ => width(e) != Width::Held,
    }
}

/// Whether `e` may be a sum of two strings, which `spareval` has not.
fn joins(e: &Expression) -> bool {
    match e {
        Expression::Add(a, b) => may_be_string(a) && may_be_string(b),
        Expression::If(_, a, b) => joins(a) || joins(b),
        _ => false,
    }
}

/// Whether `e` may give an `xsd:string`.
fn may_be_string(e: &Expression) -> bool {
    match e {
        Expression::Variable(_) => true,
        Expression::Literal(l) => l.datatype() == ox::vocab::xsd::STRING,
        Expression::If(_, a, b) => may_be_string(a) || may_be_string(b),
        Expression::Coalesce(list) => list.iter().any(may_be_string),
        Expression::Add(..) => joins(e),
        Expression::FunctionCall(..) => !computes(e),
        _ => false,
    }
}

/// Whether `e` may give a string with a language.
pub(super) fn may_have_language(e: &Expression) -> bool {
    match e {
        Expression::Variable(_) => true,
        Expression::Literal(l) => l.language().is_some(),
        Expression::If(_, a, b) => may_have_language(a) || may_have_language(b),
        Expression::Coalesce(list) => list.iter().any(may_have_language),
        e if computes(e) => false,
        Expression::FunctionCall(f, _) => match f {
            Function::SubStr
            | Function::Replace
            | Function::UCase
            | Function::LCase
            | Function::Concat
            | Function::StrBefore
            | Function::StrAfter
            | Function::StrLang
            | Function::StrLangDir
            | Function::Object => true,
            Function::Custom(name) => !gives_text(name.as_str()) && !name.as_str().starts_with(XSD),
            _ => false,
        },
        _ => false,
    }
}

/// Whether `spareval` compares `e` for equality with any other term: an IRI, or
/// a string with a language.
fn known(e: &Expression) -> bool {
    match e {
        Expression::NamedNode(_) => true,
        Expression::Literal(l) => l.language().is_some(),
        _ => false,
    }
}

/// How exact `spareval` is in what `e` gives.
fn exactness(e: &Expression) -> Exactness {
    let of = |operands: &[&Expression], least: Exactness| {
        let most = operands.iter().map(|e| exactness(e)).max().unwrap_or(Exactness::Same);
        if most == Exactness::Same { least } else { Exactness::Other }
    };
    match e {
        Expression::Add(a, b) | Expression::Subtract(a, b) | Expression::Multiply(a, b) => of(&[a, b], Exactness::Same),
        Expression::Divide(a, b) => of(&[a, b], Exactness::Rounded),
        Expression::UnaryMinus(a) | Expression::UnaryPlus(a) => of(&[a], Exactness::Same),
        Expression::If(_, a, b) => exactness(a).max(exactness(b)),
        // Of a float or a double, whose cast to a decimal is not the one Jena makes, `stored` has made it.
        Expression::FunctionCall(_, args) if computes(e) => of(&[&args[0]], Exactness::Same),
        _ => Exactness::Same,
    }
}

struct Rewriter {
    copies: walk::Copies,
    any: bool,
}

impl Rewriter {
    /// Rewrites `e`, whose value is wanted.
    fn value(&mut self, e: &mut Expression) {
        if !computes(e) || matches!(e, Expression::If(..)) {
            return self.inside(e);
        }
        self.operands(e);
        let exact = exactness(e);
        if !self.copies.take(e) {
            return;
        }
        let own = own(e);
        let native = take(e);
        *e = if exact == Exactness::Same { or_else(native, own) } else { or_else(own, native) };
        self.any = true;
    }

    /// Rewrites what the number that `e` computes is computed of; anything else, itself.
    fn operands(&mut self, e: &mut Expression) {
        match e {
            Expression::If(condition, a, b) => {
                self.condition(condition);
                self.operands(a);
                self.operands(b);
            }
            e if computes(e) => walk::children(e, &mut |c| self.operands(c)),
            e => self.value(e),
        }
    }

    /// Rewrites `e`, whose effective boolean value is wanted.
    fn condition(&mut self, e: &mut Expression) {
        match e {
            Expression::And(a, b) | Expression::Or(a, b) => {
                self.condition(a);
                self.condition(b);
                return;
            }
            Expression::Not(a) => return self.condition(a),
            Expression::If(condition, a, b) => {
                self.condition(condition);
                self.condition(a);
                self.condition(b);
                return;
            }
            Expression::Literal(l) if l.language().is_some() => {
                *e = boolean(!l.value().is_empty());
                self.any = true;
                return;
            }
            _ => {}
        }
        // Of the functions that are no operations of numbers, one that gives a number is not looked for.
        let number = computes(e) || matches!(e, Expression::Variable(_) | Expression::Literal(_) | Expression::Coalesce(_));
        if number {
            self.operands(e);
        } else {
            self.inside(e);
        }
        let number = number && width(e) != Width::Held && may_be_number(e);
        if !(number || may_have_language(e)) || !self.copies.take(e) {
            return;
        }
        // Not asked first whether a number was met: it may be a string with a language.
        let (own, exact) = (call(TRUTH, vec![own(e)]), exactness(e));
        let native = not(not(take(e)));
        *e = if exact == Exactness::Same { or_else(native, own) } else { or_else(own, native) };
        self.any = true;
    }

    /// Rewrites `e`, no operation of numbers, and what is in it.
    fn inside(&mut self, e: &mut Expression) {
        match e {
            Expression::And(..) | Expression::Or(..) | Expression::Not(_) => self.condition(e),
            Expression::If(condition, a, b) => {
                self.condition(condition);
                self.value(a);
                self.value(b);
            }
            Expression::Equal(a, b)
            | Expression::Less(a, b)
            | Expression::LessOrEqual(a, b)
            | Expression::Greater(a, b)
            | Expression::GreaterOrEqual(a, b) => {
                self.operands(a);
                self.operands(b);
                self.comparison(e);
            }
            // False, but where `a` is an error; `spareval` asks for its effective boolean value.
            Expression::In(a, list) if list.is_empty() => {
                self.value(a);
                let asked = Expression::FunctionCall(Function::IsBlank, vec![take(a)]);
                *e = when(asked, boolean(false), boolean(false));
            }
            Expression::In(a, list) => {
                self.operands(a);
                list.iter_mut().for_each(|item| self.operands(item));
                self.one_of(e);
            }
            Expression::FunctionCall(Function::IsNumeric, args) if args.len() == 1 => {
                self.operands(&mut args[0]);
                let width = width(&args[0]);
                if width == Width::Held || !self.copies.take(&mut args[0]) {
                    return;
                }
                let own = call(NUMERIC, vec![own(&args[0])]);
                let native = take(e);
                *e = if width == Width::Given {
                    when(native, boolean(true), or_else(guarded(own, width), boolean(false)))
                } else {
                    // An argument with no value here has none.
                    when(or_else(native, boolean(false)), boolean(true), own)
                };
                self.any = true;
            }
            Expression::Literal(_) => self.constant(e),
            Expression::FunctionCall(Function::StrDt, args) if matches!(&args[..], [_, Expression::NamedNode(t)] if types_integers(t.as_str())) =>
            {
                self.value(&mut args[0]);
                *e = call(TYPED, std::mem::take(args));
                self.any = true;
            }
            // Of a function that is not of this crate, nor a cast, a constant is what it is written.
            Expression::FunctionCall(Function::Custom(f), args)
                if !f.as_str().starts_with("urn:x-beakgraph:") && !f.as_str().starts_with(XSD) =>
            {
                args.iter_mut().filter(|a| !matches!(a, Expression::Literal(_))).for_each(|a| self.value(a));
            }
            e => walk::children(e, &mut |c| self.value(c)),
        }
    }

    /// Makes `e` no number to `spareval`, if it is a constant that is not one of its datatype.
    fn constant(&mut self, e: &mut Expression) {
        if let Expression::Literal(l) = e
            && numeric::is_misfit(l)
        {
            *l = stored::unread(l);
            self.any = true;
        }
    }

    /// Rewrites the comparison `e`, its operands rewritten.
    fn comparison(&mut self, e: &mut Expression) {
        let (name, a, b) = match e {
            Expression::Equal(a, b) => (EQUAL, a, b),
            Expression::Less(a, b) => (LESS, a, b),
            Expression::LessOrEqual(a, b) => (LESS_OR_EQUAL, a, b),
            Expression::Greater(a, b) => (GREATER, a, b),
            Expression::GreaterOrEqual(a, b) => (GREATER_OR_EQUAL, a, b),
            _ => return,
        };
        let equal = name == EQUAL;
        let width = width(a).max(width(b));
        let numbers = [&**a, &**b].map(may_be_number);
        let needed = if equal { !known(a) && !known(b) && numbers.contains(&true) } else { !numbers.contains(&false) };
        // What `spareval` compares with it is any other, too.
        let needed = needed || scales(a) || scales(b) || joins(a) || joins(b);
        if width == Width::Held || !needed || !self.copies.take(a) || !self.copies.take(b) {
            return;
        }
        let (exact, own) = (exactness(a).max(exactness(b)), call(name, vec![own(a), own(b)]));
        self.any = true;
        if width == Width::Written {
            // `spareval` has no value for it.
            *e = own;
            return;
        }
        if exact != Exactness::Rounded {
            let native = take(e);
            *e = if exact == Exactness::Same { or_else(native, guarded(own, width)) } else { or_else(own, native) };
            return;
        }
        let same = or_else(Expression::Equal(a.clone(), b.clone()), boolean(true));
        let otherwise = if equal { boolean(false) } else { take(e) };
        *e = when(same, own, otherwise);
    }

    /// Rewrites `e`, an `IN` whose parts are rewritten.
    fn one_of(&mut self, e: &mut Expression) {
        let Expression::In(a, list) = e else { return };
        let width = list.iter().map(width).fold(width(a), Width::max);
        if width == Width::Held || known(a) || (!may_be_number(a) && !list.iter().any(may_be_number)) {
            return;
        }
        let exact = list.iter().map(exactness).fold(exactness(a), Exactness::max);
        let again = exact == Exactness::Same && width != Width::Written;
        // Asked again, the numbers that are equal are looked for: none is one of the terms that are `known`.
        let mut asked: Vec<&mut Expression> = list.iter_mut().filter(|item| !(again && known(item))).collect();
        if asked.is_empty() || !asked.iter_mut().all(|item| self.copies.take(a) && self.copies.take(item)) {
            return;
        }
        let mut each: Vec<Expression> = asked
            .iter()
            .map(|item| {
                let mut e = Expression::Equal(a.clone(), Box::new((**item).clone()));
                if again {
                    // Only once a number was met, if they are to wait for one: all of them.
                    or_else(e, call(EQUAL, vec![own(a), own(item)]))
                } else {
                    self.comparison(&mut e);
                    e
                }
            })
            .collect();
        // One after the other they would be as deep as the list is long.
        while each.len() > 1 {
            let mut pairs = Vec::with_capacity(each.len().div_ceil(2));
            let mut rest = each.into_iter();
            while let Some(a) = rest.next() {
                pairs.push(match rest.next() {
                    Some(b) => Expression::Or(Box::new(a), Box::new(b)),
                    None => a,
                });
            }
            each = pairs;
        }
        let Some(mut own) = each.pop() else { return };
        self.any = true;
        if again && width == Width::Made && computes(a) && self.copies.take(a) {
            // Where it is computed of what is no number it has no value: asked once, not for each of the list.
            let asked = Expression::FunctionCall(Function::IsBlank, vec![self::own(a)]);
            own = when(asked, boolean(false), own);
        }
        *e = if again { or_else(take(e), guarded(own, width)) } else { own };
    }
}

/// Whether `datatype` is one derived from `xsd:integer`.
fn types_integers(datatype: &str) -> bool {
    datatype.strip_prefix(XSD).is_some_and(|local| local != "integer" && crate::order::number::is_integer_type(local))
}

/// The string `t` is.
pub(super) fn string_of(t: &ox::Term) -> Option<&str> {
    match t {
        ox::Term::Literal(l) if l.datatype() == ox::vocab::xsd::STRING => Some(l.value()),
        _ => None,
    }
}

/// The effective boolean value of a number, or of a string with a language or without.
fn truth(t: &ox::Term) -> Option<bool> {
    match t {
        ox::Term::Literal(l) if l.language().is_some() || l.datatype() == ox::vocab::xsd::STRING => Some(!l.value().is_empty()),
        _ => Some(!Number::of(t)?.is_nothing()),
    }
}

/// The order of two numbers or strings, or of two dates, times or durations
/// computed here: `None` if one is none of them, or they are not of one kind.
fn compared(a: &ox::Term, b: &ox::Term, accept: fn(std::cmp::Ordering) -> bool) -> Option<bool> {
    if let (ox::Term::Triple(a), ox::Term::Triple(b)) = (a, b) {
        return if a.subject == b.subject && a.predicate == b.predicate { compared(&a.object, &b.object, accept) } else { None };
    }
    match (Number::of(a), Number::of(b)) {
        (Some(a), Some(b)) => Some(!a.is_nan() && !b.is_nan() && accept(a.compare(&b))),
        (None, None) => {
            // A constant that is no number is the same as itself.
            let unread = [a, b].into_iter().any(|t| matches!(t, ox::Term::Literal(l) if is_unread(l)));
            if unread && stored::as_written(a) == stored::as_written(b) {
                Some(accept(std::cmp::Ordering::Equal))
            } else if let (Some(a), Some(b)) = (string_of(a), string_of(b)) {
                Some(accept(a.cmp(b)))
            } else {
                Temporal::of(a)?.compare(&Temporal::of(b)?).map(accept)
            }
        }
        _ => None,
    }
}

/// Whether two terms are equal, one of them a number: another literal of a
/// datatype Jena knows is not (`NVCompare.sameValueAs`), any other is an error.
fn equal(a: &ox::Term, b: &ox::Term) -> Option<bool> {
    if let (ox::Term::Triple(a), ox::Term::Triple(b)) = (a, b) {
        return if a.subject != b.subject || a.predicate != b.predicate { Some(false) } else { equal(&a.object, &b.object) };
    }
    let other = match (Number::of(a), Number::of(b)) {
        (Some(a), Some(b)) => return Some(a.equals(&b)),
        (Some(_), None) => b,
        (None, Some(_)) => a,
        // Equal in a triple term, or a constant that is no number, or a duration computed here.
        (None, None) => {
            let (a, b) = (stored::as_written(a), stored::as_written(b));
            if a == b {
                return Some(true);
            }
            if ![&a, &b].into_iter().all(|t| matches!(&**t, ox::Term::Literal(l) if l.language().is_none())) {
                return Some(false);
            }
            return match (Temporal::of(&a), Temporal::of(&b)) {
                (Some(a), Some(b)) => a.same_value(&b),
                _ => apart(&a).and(apart(&b)),
            };
        }
    };
    apart(other)
}

/// `false` where `other`, compared with a value of another kind, is known to
/// be another; `None` of a literal that has no value Jena knows.
fn apart(other: &ox::Term) -> Option<bool> {
    match other {
        ox::Term::Literal(l) if l.language().is_none() => {
            (!matches!(typed_value_of(l.datatype().as_str(), l.value()), Value::Unknown)).then_some(false)
        }
        _ => Some(false),
    }
}

/// `evaluator` with the functions here and those of `numeric` that compute,
/// `met` saying whether a number was met ([`notice`]).
pub(super) fn with_functions(evaluator: QueryEvaluator, met: &Met) -> QueryEvaluator {
    let boolean = |b: bool| ox::Term::from(ox::Literal::from(b));
    let function = |evaluator: QueryEvaluator, name: &str, f: fn(&[ox::Term]) -> Option<bool>| {
        evaluator.with_custom_function(ox::NamedNode::new_unchecked(name), move |args| f(args).map(boolean))
    };
    let met = Arc::clone(met);
    let evaluator = numeric::with_arithmetic(evaluator)
        .with_custom_function(ox::NamedNode::new_unchecked(MET), move |_| met.load(Ordering::Relaxed).then(|| boolean(true)))
        .with_custom_function(ox::NamedNode::new_unchecked(CAST), |args| {
            let [a, ox::Term::NamedNode(target)] = args else { return None };
            let ox::Term::Literal(l) = &*stored::as_written(a) else { return None };
            stored::cast_or_computed(l, target.as_str())?.map(Into::into)
        })
        .with_custom_function(ox::NamedNode::new_unchecked(TYPED), |args| {
            let [ox::Term::Literal(l), ox::Term::NamedNode(datatype)] = args else { return None };
            if l.datatype() != ox::vocab::xsd::STRING {
                return None;
            }
            let made = ox::Literal::new_typed_literal(l.value(), datatype.clone());
            Some(if numeric::is_misfit(&made) { stored::unread(&made) } else { made }.into())
        });
    let evaluator = function(evaluator, EQUAL, |args| equal(args.first()?, args.get(1)?));
    let evaluator = function(evaluator, LESS, |args| compared(args.first()?, args.get(1)?, std::cmp::Ordering::is_lt));
    let evaluator = function(evaluator, LESS_OR_EQUAL, |args| compared(args.first()?, args.get(1)?, std::cmp::Ordering::is_le));
    let evaluator = function(evaluator, GREATER, |args| compared(args.first()?, args.get(1)?, std::cmp::Ordering::is_gt));
    let evaluator = function(evaluator, GREATER_OR_EQUAL, |args| compared(args.first()?, args.get(1)?, std::cmp::Ordering::is_ge));
    let evaluator = function(evaluator, TRUTH, |args| truth(args.first()?));
    function(evaluator, NUMERIC, |args| Some(Number::of(args.first()?).is_some()))
}

#[cfg(test)]
mod tests {
    use super::*;

    const PROLOGUE: &str = "PREFIX : <http://e/> PREFIX xsd: <http://www.w3.org/2001/XMLSchema#> ";

    /// What `condition` of a filter is made, as SPARQL.
    fn made(condition: &str) -> String {
        let text = format!("{PROLOGUE}SELECT * {{ ?s ?p ?v . ?s ?q ?w FILTER({condition}) }}");
        let mut parsed = spargebra::SparqlParser::new().parse_query(&text).unwrap();
        query(&mut parsed);
        let made = parsed.to_string();
        let start = made.find("FILTER(").unwrap() + "FILTER(".len();
        made[start..made.rfind(") }").unwrap()].trim().to_owned()
    }

    fn calls(condition: &str) -> bool {
        made(condition).contains("urn:x-beakgraph:")
    }

    /// What no such number can be in is left as it is written.
    #[test]
    fn what_needs_nothing_is_left_as_it_is() {
        for condition in [
            "?v = :a",
            "?v != \"a\"@en",
            "STR(?v) = \"a\"",
            "LANG(?v) = LANG(?w)",
            "STRLEN(STR(?v)) > 5",
            "YEAR(?v) >= 2020 && MONTH(?v) = 5",
            "?v IN (:a, :b, :c)",
            "isIRI(?v) || BOUND(?w)",
            "sameTerm(?v, ?w)",
            "isNumeric(5)",
            "5 > 3",
            "REGEX(STR(?v), \"a\")",
        ] {
            assert!(!calls(condition), "{condition}: {}", made(condition));
        }
        for condition in ["?v = 5", "?v > ?w", "?v", "!?v", "isNumeric(?v)", "?v IN (:a, 5)", "?v + 1 = 2", "9223372036854775808 > ?v"] {
            assert!(calls(condition), "{condition}: {}", made(condition));
        }
    }

    /// The effective boolean value of a string with a language is that of the string.
    #[test]
    fn a_string_with_a_language_is_a_condition() {
        assert!(made("\"a\"@en").starts_with("\"true\"") && made("\"\"@en").starts_with("\"false\""));
        for condition in ["!UCASE(?v)", "STRLANG(\"a\", \"en\")", "COALESCE(?v, \"a\"@en)", "IF(?v, true, false)"] {
            assert!(made(condition).contains(TRUTH), "{condition}: {}", made(condition));
        }
        // These give none.
        for condition in ["!STR(?v)", "LANG(?v)", "BOUND(?v)", "COALESCE(STR(?v), \"a\")"] {
            assert!(!calls(condition), "{condition}: {}", made(condition));
        }
    }

    /// A comparison of variables is computed again only once a number is met.
    #[test]
    fn a_comparison_of_variables_asks_first() {
        assert!(made("?v > ?w").contains(MET));
        assert!(made("?v IN (:a, 5)").contains(MET));
        // What is computed may be such a number whatever was met, and so is a constant that is one.
        assert!(!made("?v + 1 > ?w").contains(MET));
        assert!(!made("?v > 9223372036854775808").contains(MET));
    }

    /// The operations within one another are copied once, not once for each they are in.
    #[test]
    fn what_is_made_is_no_more_than_twice_as_long() {
        let sum = |n: usize| (0..n).map(|_| "?v").collect::<Vec<_>>().join(" + ");
        let long = made(&format!("{} > 5", sum(2000))).len();
        assert!(long < 3 * made(&format!("{} > 5", sum(1000))).len(), "{long}");
        // Each of these holds the one before in what is no arithmetic: they double, up to a bound.
        let nested = (0..60).fold("?v".to_owned(), |e, _| format!("({e} = ?w)"));
        assert!(made(&nested).len() < 60 << 20);
    }

    #[test]
    fn numbers_are_compared_by_value_and_with_the_terms_that_are_none() {
        let typed = |s: &str, datatype: &str| {
            ox::Term::from(ox::Literal::new_typed_literal(s, ox::NamedNode::new_unchecked(format!("{XSD}{datatype}"))))
        };
        let wide = typed("9223372036854775808", "integer");
        assert_eq!(equal(&wide, &typed("9223372036854775808.00", "decimal")), Some(true));
        assert_eq!(equal(&wide, &typed("9223372036854775807", "integer")), Some(false));
        assert_eq!(equal(&wide, &ox::NamedNode::new_unchecked("http://e/a").into()), Some(false));
        assert_eq!(equal(&ox::Literal::new_simple_literal("9223372036854775808").into(), &wide), Some(false));
        assert_eq!(equal(&wide, &typed("abc", "integer")), None);
        assert_eq!(equal(&wide, &ox::Literal::new_typed_literal("x", ox::NamedNode::new_unchecked("http://e/dt")).into()), None);
        assert_eq!(compared(&wide, &typed("1e30", "double"), std::cmp::Ordering::is_lt), Some(true));
        assert_eq!(compared(&wide, &typed("a", "string"), std::cmp::Ordering::is_lt), None);
        let nan = typed("NaN", "double");
        for accept in [std::cmp::Ordering::is_lt, std::cmp::Ordering::is_le, std::cmp::Ordering::is_gt, std::cmp::Ordering::is_ge] {
            assert_eq!(compared(&nan, &nan, accept), Some(false));
            assert_eq!(compared(&wide, &nan, accept), Some(false));
        }
        assert_eq!(equal(&nan, &nan), Some(false));
    }

    #[test]
    fn a_number_that_is_not_held_is_noticed() {
        let noticed = |s: &str, datatype: &str| {
            let met = Met::default();
            let term = ox::Term::from(ox::Literal::new_typed_literal(s, ox::NamedNode::new_unchecked(format!("{XSD}{datatype}"))));
            notice(&met, &numeric::read(term));
            met.load(Ordering::Relaxed)
        };
        for (s, datatype) in [("9223372036854775808", "integer"), ("0.1234567890123456789", "decimal"), ("NaN", "double"), ("NaN", "float")]
        {
            assert!(noticed(s, datatype), "{s}");
        }
        for (s, datatype) in
            [("5", "integer"), ("0.5", "decimal"), ("INF", "double"), ("abc", "integer"), ("00", "hexBinary"), ("300", "byte")]
        {
            assert!(!noticed(s, datatype), "{s}");
        }
    }
}
