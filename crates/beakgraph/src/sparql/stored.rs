//! The term an expression gives, where the term counts and not its value.
//!
//! `spareval` works on values and gives values back: `MAX` of `"42"^^xsd:int`
//! values is the integer 42, written `"42"^^xsd:integer`, and
//! `IF(true, 01, 1)` is `1`. An expression of Jena's gives a term, the one it
//! was given or was written with where it computes nothing. [`query`] rewrites
//! a query so that its expressions do, in the places where the term is seen:
//!
//! - what a `BIND` or a `SELECT` expression gives, and `GROUP BY`'s;
//! - what is given to `STR`, `DATATYPE`, `xsd:string`, `sameTerm` and `SEQ`
//!   (SPARQL-array: a sequence holds terms);
//! - what `MIN`, `MAX`, `SAMPLE` and `SUM` are of: `SUM` of one value is that
//!   value's term in Jena (`AccSum` adds from the second on).
//!
//! Anywhere else - compared, added to, a condition - only its value counts, and
//! the expression is left as it is.
//!
//! In such a place an expression is made to give a stand-in of the term it is
//! ([`Rewriter::kept`]), a literal of the datatype [`KEPT`] that names a place
//! the term is kept in ([`Kept`]), one for each such part of the query:
//!
//! - a variable gives the term it is bound to ([`KEEP`]);
//! - a literal written in the query is given a datatype that says its own
//!   ([`WRITTEN`]);
//! - an `IF` or a `COALESCE` gives what its branches do, and unary `+` its
//!   operand, if that is a number ([`NUMBER`]);
//! - `STRDT` gives the literal it is told to make ([`TYPED`]);
//! - `OBJECT` gives the object as the triple term has it ([`OBJECT`]), `s[i]`
//!   the element as the sequence has it, a triple term what its parts are;
//! - a cast gives what Jena's does (`CastXSD.castByLex`): the literal itself
//!   where it has the datatype already (`xsd:boolean("0"^^xsd:boolean)` is
//!   `"0"`), its lexical form where that is one of the datatype's
//!   (`xsd:double("+33.3300")` is `"+33.3300"^^xsd:double`, `xsd:float(1)` is
//!   `"1"^^xsd:float`), and what is computed otherwise ([`CAST`], [`keeps`]);
//! - `CEIL`, `FLOOR` and `ROUND` of an integer give that integer ([`WHOLE`]).
//!
//! What is computed goes on as its value, and whoever reads it writes a number
//! as Jena does ([`Kept::given`]). A variable alone is left where it is: the
//! dataset binds a node to a node, and `STR(?v)`, `DATATYPE(?v)` and the
//! aggregates of a variable read the stored term by the value it was given as
//! (`super::exact_term`), which the fast paths look for.
//!
//! The stand-in goes back to the dataset, which makes it the term again when it
//! is bound, or to the function that reads it: [`STR`], [`DATATYPE`],
//! [`STRING`], [`SAME`], `SEQ` and the aggregates here.

use std::cmp::Ordering;
use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

use oxrdf as ox;
use spareval::{AggregateFunctionAccumulator, QueryEvaluator};
use spargebra::Query;
use spargebra::algebra::{AggregateExpression, AggregateFunction, Expression, Function, GraphPattern};
use spargebra::term::Variable;

use super::{ExactSlot, exact_term, rendered, seq, walk};
use crate::order::number;
use crate::term::Term;

/// The aggregate `MIN` of a variable is made into.
pub(super) const MIN: &str = "urn:x-beakgraph:min";
/// The aggregate `MAX` of a variable is made into.
pub(super) const MAX: &str = "urn:x-beakgraph:max";
/// The aggregate `SAMPLE` of a variable is made into.
pub(super) const SAMPLE: &str = "urn:x-beakgraph:sample";
/// `MIN` of any other expression, which gives stand-ins.
const MIN_OF: &str = "urn:x-beakgraph:min-of";
/// `MAX` of any other expression.
const MAX_OF: &str = "urn:x-beakgraph:max-of";
/// `SAMPLE` of any other expression.
const SAMPLE_OF: &str = "urn:x-beakgraph:sample-of";

/// `KEEP(?v, n)`: the term `?v` is bound to, kept in the place `n`.
const KEEP: &str = "urn:x-beakgraph:keep";
/// `PUT(e, n)`: what `e` computes, kept in the place `n`.
const PUT: &str = "urn:x-beakgraph:put";
/// `NUMBER(e, n)`: the term `e` gives, if it is a number: unary `+`.
const NUMBER: &str = "urn:x-beakgraph:number";
/// `TYPED(s, d, n)`: `STRDT(s, d)`.
const TYPED: &str = "urn:x-beakgraph:typed";
/// `OBJECT(t, n)`: the object of the triple term `t` gives.
const OBJECT: &str = "urn:x-beakgraph:object";
/// `CAST(e, T, n)`: Jena's cast of what `e` gives to `T`, where it keeps a term
/// or a lexical form ([`keeps`]) or computes a number or a boolean. Where it
/// computes another value it is an error, and what `e` gives is left for [`READ`].
const CAST: &str = "urn:x-beakgraph:cast";
/// `WHOLE(e, n)`: the term `e` gives, if it is an integer; else an error, and
/// what `e` gives is left for [`READ`].
const WHOLE: &str = "urn:x-beakgraph:whole";
/// `READ(n)`: the value of what [`CAST`] or [`WHOLE`] left in the place `n`, once.
const READ: &str = "urn:x-beakgraph:read";

/// `STR` of the term its argument gives.
const STR: &str = "urn:x-beakgraph:str-of";
/// `DATATYPE` of the term its argument gives.
const DATATYPE: &str = "urn:x-beakgraph:datatype-of";
/// Jena's cast of the term its argument gives to `xsd:string`
/// (`CastXSD.castToString`).
const STRING: &str = "urn:x-beakgraph:string";
/// `sameTerm` of the terms its arguments give.
const SAME: &str = "urn:x-beakgraph:same";

/// The datatype of a kept term's stand-in: its lexical form is the number or
/// the place [`Kept`] holds it by.
const KEPT: &str = "urn:x-beakgraph:kept";
/// What begins the datatype of a literal written in the query where its term
/// counts and not its value: its own datatype follows, for `spareval` reads
/// `"01"^^xsd:integer` as 1.
const WRITTEN: &str = "urn:x-beakgraph:written:";
/// The datatype of what stands for no value in [`SAMPLE`]'s argument.
const NONE: &str = "urn:x-beakgraph:none";

/// Whether `name` is an aggregate that gives the least or the greatest of its values.
pub(super) fn is_extreme(name: &str) -> bool {
    [MIN, MAX, MIN_OF, MAX_OF].contains(&name)
}

/// Whether the function `name` reads the terms all its arguments give: those a
/// division in them is computed Jena's way for (see `numeric`).
pub(super) fn reads_terms(name: &str) -> bool {
    [STR, STRING, SAME, seq::MAKE].contains(&name)
}

/// Whether the function `name` gives what its first argument does, or a cast of it.
pub(super) fn passes_on(name: &str) -> bool {
    [PUT, NUMBER, CAST].contains(&name)
}

/// Whether the function `name`, one of those here, gives a string, an IRI or a
/// boolean, whatever it is given.
pub(super) fn gives_plain(name: &str) -> bool {
    [STR, DATATYPE, STRING, SAME].contains(&name)
}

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

/// Rewrites `query` (see the module's documentation); says whether it now
/// reads stored literals, with a function or an aggregate of this module.
pub(super) fn query(query: &mut Query) -> bool {
    let mut rewriter = Rewriter::default();
    walk::patterns(walk::pattern_of(query), &mut |p| {
        walk::own_expressions(p, &mut |e| {
            walk::expressions(e, &mut |e| {
                unary_plus(e);
                rewriter.reader(e);
            })
        });
        match p {
            GraphPattern::Group { aggregates, .. } => aggregates.iter_mut().for_each(|(_, a)| rewriter.aggregate(a)),
            GraphPattern::Extend { expression, .. } => rewriter.result(expression),
            _ => {}
        }
    });
    rewriter.reads
}

fn call(name: &str, args: Vec<Expression>) -> Expression {
    Expression::FunctionCall(Function::Custom(ox::NamedNode::new_unchecked(name)), args)
}

/// Any expression, where another is taken out.
fn nothing() -> Expression {
    Expression::Bound(Variable::new_unchecked("_"))
}

/// The type `T` of the function `f`, if it is one of the casts [`CASTS`].
fn cast_to(f: &Function) -> Option<&ox::NamedNode> {
    match f {
        Function::Custom(t) if CASTS.contains(&t.as_str().strip_prefix(XSD)?) => Some(t),
        _ => None,
    }
}

/// Whether a call of `f` may be made into two, one within the other ([`Rewriter::kept`]).
pub(super) fn deepens(f: &Function) -> bool {
    matches!(f, Function::Ceil | Function::Floor | Function::Round | Function::Triple) || cast_to(f).is_some()
}

/// Whether the dataset binds what `e` gives as the node it is, without a value
/// made of it: variables and constants, and the `IF`s and `COALESCE`s of them.
fn bound_as_it_is(e: &Expression) -> bool {
    match e {
        Expression::Variable(_) | Expression::Literal(_) | Expression::NamedNode(_) => true,
        Expression::If(_, then, otherwise) => bound_as_it_is(then) && bound_as_it_is(otherwise),
        Expression::Coalesce(list) => list.iter().all(bound_as_it_is),
        _ => false,
    }
}

/// Whether the value `e` gives says its term, and is no sequence: a boolean, an
/// IRI, a string, a count.
fn plain(e: &Expression) -> bool {
    match e {
        Expression::NamedNode(_)
        | Expression::Or(..)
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
        Expression::Literal(l) => says_its_term(l),
        Expression::FunctionCall(Function::Custom(f), _) => gives_plain(f.as_str()),
        Expression::FunctionCall(f, _) => {
            let computes =
                matches!(f, Function::Abs | Function::Ceil | Function::Floor | Function::Round | Function::Rand | Function::Seconds);
            walk::gives_plain(f) && !computes
        }
        _ => false,
    }
}

/// Whether the value of `l`, written in the query, says its term: a string, and
/// what is no literal but one of the names used here.
fn says_its_term(l: &ox::Literal) -> bool {
    l.language().is_some() || l.datatype() == ox::vocab::xsd::STRING || l.datatype().as_str().starts_with("urn:x-beakgraph:")
}

/// What rewrites a query: the places it has given out, and whether it has made
/// a function or an aggregate of this module.
#[derive(Default)]
struct Rewriter {
    places: usize,
    reads: bool,
}

impl Rewriter {
    /// A place of its own, as an argument: the stand-in of what is kept there.
    fn place(&mut self) -> Expression {
        self.places += 1;
        self.reads = true;
        Expression::Literal(ox::Literal::new_typed_literal(format!("{PLACE}{}", self.places - 1), ox::NamedNode::new_unchecked(KEPT)))
    }

    /// The expression `e` of a `BIND` or a `SELECT` made to give its term.
    fn result(&mut self, e: &mut Expression) {
        if !bound_as_it_is(e) {
            self.kept(e);
        }
    }

    /// `e`, if it reads the terms its arguments give, made to: `STR`,
    /// `DATATYPE`, `sameTerm` where the value of an argument may not say its
    /// term, and `xsd:string` and `SEQ` always.
    fn reader(&mut self, e: &mut Expression) {
        let own = match e {
            Expression::FunctionCall(f @ (Function::Str | Function::Datatype), args) => match args.as_slice() {
                [Expression::Variable(_) | Expression::Literal(_)] => return,
                [arg] if !plain(arg) => {
                    if matches!(f, Function::Str) {
                        STR
                    } else {
                        DATATYPE
                    }
                }
                _ => return,
            },
            Expression::FunctionCall(Function::Custom(f), args) => match f.as_str() {
                seq::MAKE => {
                    for a in args {
                        self.kept(a);
                    }
                    return;
                }
                "http://www.w3.org/2001/XMLSchema#string" if args.len() == 1 => STRING,
                _ => return,
            },
            Expression::SameTerm(a, b) if [&*a, &*b].iter().any(|e| !bound_as_it_is(e) && !plain(e)) => {
                *e = call(SAME, vec![std::mem::replace(a, nothing()), std::mem::replace(b, nothing())]);
                SAME
            }
            _ => return,
        };
        let Expression::FunctionCall(f, args) = e else { unreachable!("a call") };
        *f = Function::Custom(ox::NamedNode::new_unchecked(own));
        self.reads = true;
        for a in args {
            self.kept(a);
        }
    }

    /// `a`, if it is one of `MIN`, `MAX`, `SAMPLE` and `SUM`, made to read the
    /// terms its argument gives; the first three made aggregates of this module.
    fn aggregate(&mut self, a: &mut AggregateExpression) {
        let AggregateExpression::FunctionCall { name, expr, distinct } = a else { return };
        let of_variable = matches!(expr, Expression::Variable(_));
        let own = match (&*name, of_variable) {
            (AggregateFunction::Min, true) => MIN,
            (AggregateFunction::Min, false) => MIN_OF,
            (AggregateFunction::Max, true) => MAX,
            (AggregateFunction::Max, false) => MAX_OF,
            (AggregateFunction::Sample, true) => SAMPLE,
            (AggregateFunction::Sample, false) => SAMPLE_OF,
            // Made one of `numeric`'s.
            (AggregateFunction::Sum, false) => {
                self.kept(expr);
                return;
            }
            _ => return,
        };
        if !of_variable {
            self.kept(expr);
        }
        if matches!(name, AggregateFunction::Sample) {
            // SAMPLE passes over what has no value; an aggregate of its own would fail on it.
            let value = std::mem::replace(expr, nothing());
            *expr = Expression::Coalesce(vec![value, Expression::Literal(none())]);
        }
        *name = AggregateFunction::Custom(ox::NamedNode::new_unchecked(own));
        *distinct = false;
        self.reads = true;
    }

    /// Makes `e` give a stand-in of the term it is wherever its value may not
    /// say it (see the module's documentation). Says whether a stand-in may come
    /// of it: if not, `e` gives a value that is computed, or says its term.
    fn kept(&mut self, e: &mut Expression) -> bool {
        let made = match e {
            Expression::If(_, then, otherwise) => return self.kept(then) | self.kept(otherwise),
            Expression::Coalesce(list) => return list.iter_mut().fold(false, |any, e| self.kept(e) | any),
            Expression::Literal(_) => return write(e),
            Expression::Variable(_) => {
                let variable = std::mem::replace(e, nothing());
                call(KEEP, vec![variable, self.place()])
            }
            Expression::UnaryPlus(operand) => {
                if !self.kept(operand) {
                    return false;
                }
                call(NUMBER, vec![std::mem::replace(operand, nothing()), self.place()])
            }
            Expression::FunctionCall(Function::Triple, args) => {
                // Its subject and its predicate are no literals.
                let Some(object) = args.get_mut(2) else { return false };
                if self.kept(object) || matches!(object, Expression::NamedNode(_) | Expression::Literal(_)) {
                    return true;
                }
                let computed = std::mem::replace(object, nothing());
                *object = call(PUT, vec![computed, self.place()]);
                return true;
            }
            Expression::FunctionCall(Function::Object, args) => {
                let mut args = std::mem::take(args);
                if let Some(t) = args.first_mut() {
                    self.kept(t);
                }
                args.push(self.place());
                call(OBJECT, args)
            }
            Expression::FunctionCall(Function::StrDt, args) => {
                let mut args = std::mem::take(args);
                args.push(self.place());
                call(TYPED, args)
            }
            Expression::FunctionCall(f @ (Function::Ceil | Function::Floor | Function::Round), args) if args.len() == 1 => {
                if !self.kept(&mut args[0]) {
                    return false;
                }
                let mut args = std::mem::take(args);
                let place = self.place();
                args.push(place.clone());
                let computed = Expression::FunctionCall(f.clone(), vec![call(READ, vec![place])]);
                Expression::Coalesce(vec![call(WHOLE, args), computed])
            }
            Expression::FunctionCall(f, args) if args.len() == 1 && cast_to(f).is_some() => {
                self.kept(&mut args[0]);
                let mut args = std::mem::take(args);
                let place = self.place();
                args.extend([Expression::NamedNode(cast_to(f).expect("a cast").clone()), place.clone()]);
                let computed = Expression::FunctionCall(f.clone(), vec![call(READ, vec![place])]);
                Expression::Coalesce(vec![call(CAST, args), computed])
            }
            Expression::FunctionCall(Function::Custom(f), args) if f.as_str() == seq::AT && args.len() == 2 => {
                args.push(self.place());
                return true;
            }
            _ => return false,
        };
        *e = made;
        true
    }
}

/// `e`, if it is a literal whose value may be another's too, made to say its
/// own datatype ([`WRITTEN`]); says whether it was one.
fn write(e: &mut Expression) -> bool {
    let Expression::Literal(l) = e else { return false };
    if says_its_term(l) {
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

/// Terms kept, by what their stand-in holds: an aggregate's by number, a few of
/// them, since the dataset binds one as soon as its group is done; an
/// expression's in the place of the part of it that gave it, until that part
/// gives another, whatever is evaluated between that and its being read.
#[derive(Clone, Default)]
pub(super) struct Kept {
    held: Arc<Mutex<Held>>,
    /// The query's sequence values, when it may meet a sequence: a term may be
    /// one's handle, or a triple term with one in it (see `seq`).
    sequences: Option<seq::Shared>,
}

#[derive(Default)]
struct Held {
    /// The number last given.
    last: u64,
    /// The terms kept under the last few numbers.
    ring: VecDeque<(u64, ox::Term)>,
    /// The term last kept in each place.
    places: Vec<Option<ox::Term>>,
    /// The term left in each place for [`READ`].
    left: Vec<Option<ox::Term>>,
}

/// How many terms [`Kept`] holds by number.
const HOLD: usize = 64;

/// What begins a stand-in that names a place, not a number.
const PLACE: char = '#';

/// The place `stand_in` names.
fn place_of(stand_in: &ox::Term) -> Option<usize> {
    match stand_in {
        ox::Term::Literal(l) if l.datatype().as_str() == KEPT => l.value().strip_prefix(PLACE)?.parse().ok(),
        _ => None,
    }
}

/// Puts `term` in the place `n` of `places`.
fn set(places: &mut Vec<Option<ox::Term>>, n: usize, term: Option<ox::Term>) {
    if places.len() <= n {
        places.resize(n + 1, None);
    }
    places[n] = term;
}

impl Kept {
    /// None yet, of a query whose sequence values are `sequences`.
    pub(super) fn new(sequences: Option<&seq::Shared>) -> Self {
        Kept { held: Arc::default(), sequences: sequences.cloned() }
    }

    fn held(&self) -> std::sync::MutexGuard<'_, Held> {
        self.held.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// The stand-in of `term`.
    pub(super) fn keep(&self, term: ox::Term) -> ox::Term {
        let mut held = self.held();
        let Held { last, ring, .. } = &mut *held;
        *last += 1;
        if ring.len() == HOLD {
            ring.pop_front();
        }
        ring.push_back((*last, term));
        ox::Literal::new_typed_literal(last.to_string(), ox::NamedNode::new_unchecked(KEPT)).into()
    }

    /// The stand-in of `term`, kept in the place `place` names until another is.
    pub(super) fn put(&self, place: &ox::Term, term: ox::Term) -> Option<ox::Term> {
        set(&mut self.held().places, place_of(place)?, Some(term));
        Some(place.clone())
    }

    /// Leaves `term` in the place `place` names for [`READ`]: `None`.
    fn leave(&self, place: &ox::Term, term: ox::Term) -> Option<ox::Term> {
        set(&mut self.held().left, place_of(place)?, Some(term));
        None
    }

    /// The term `arg`, an expression's value, is: the one it stands in for, if it
    /// is a stand-in or [`WRITTEN`], a number as Jena writes it, a triple term
    /// what its object is.
    pub(super) fn given(&self, arg: &ox::Term) -> ox::Term {
        match arg {
            ox::Term::Literal(l) => match l.datatype().as_str() {
                KEPT => self.get(l.value()).unwrap_or_else(|| arg.clone()),
                super::XSD_DOUBLE | super::XSD_FLOAT | super::XSD_DECIMAL => rendered(arg.clone().into()),
                _ => read(l).map_or_else(|| arg.clone(), Into::into),
            },
            ox::Term::Triple(t) => {
                let mut t = t.clone();
                t.object = self.given(&t.object);
                t.into()
            }
            _ => arg.clone(),
        }
    }

    /// The term `arg` is, as [`Kept::given`] has it, a sequence with its elements.
    fn term(&self, arg: &ox::Term) -> Term {
        let term = self.given(arg);
        match &self.sequences {
            Some(shared) => shared.lock().unwrap_or_else(|e| e.into_inner()).term(&term),
            None => Term::from_oxrdf(&term),
        }
    }

    /// `term`, as results have it: a sequence spelled out.
    fn spelled(&self, term: ox::Term) -> ox::Term {
        match &self.sequences {
            Some(_) if seq::has_handle(&term) => seq::spelled(&self.term(&term)).unwrap_or(term),
            _ => term,
        }
    }

    /// `term`, a stored one, as expressions have it: a sequence's handle.
    fn value(&self, term: ox::Term) -> ox::Term {
        match (&self.sequences, term) {
            (Some(shared), term @ ox::Term::Triple(_)) => shared.lock().unwrap_or_else(|e| e.into_inner()).value(term),
            (_, term) => term,
        }
    }

    /// Whether `value` is a stand-in or [`WRITTEN`], or a triple term with one in it.
    pub(super) fn stands_in(value: &ox::Term) -> bool {
        match value {
            ox::Term::Literal(l) => l.datatype().as_str() == KEPT || l.datatype().as_str().starts_with(WRITTEN),
            ox::Term::Triple(t) => Self::stands_in(&t.object),
            _ => false,
        }
    }

    /// The term kept under the number `n`, or in the place it names.
    fn get(&self, n: &str) -> Option<ox::Term> {
        let held = self.held();
        if let Some(place) = n.strip_prefix(PLACE) {
            return held.places.get(place.parse::<usize>().ok()?)?.clone();
        }
        let n: u64 = n.parse().ok()?;
        held.ring.iter().find(|(k, _)| *k == n).map(|(_, t)| t.clone())
    }
}

/// `evaluator` with the functions and the aggregates of this module, reading
/// stored terms from `slot`.
pub(super) fn with_functions(evaluator: QueryEvaluator, slot: &ExactSlot, kept: &Kept) -> QueryEvaluator {
    let aggregate = |evaluator: QueryEvaluator, name: &'static str, choose: Choose, slot: Option<&ExactSlot>| {
        let (slot, kept) = (slot.cloned(), kept.clone());
        evaluator.with_custom_aggregate_function(ox::NamedNode::new_unchecked(name), move || {
            Box::new(Chooser { slot: slot.clone(), kept: kept.clone(), choose, chosen: None })
        })
    };
    let evaluator = aggregate(evaluator, MIN, Choose::Least, Some(slot));
    let evaluator = aggregate(evaluator, MAX, Choose::Greatest, Some(slot));
    let evaluator = aggregate(evaluator, SAMPLE, Choose::First, Some(slot));
    let evaluator = aggregate(evaluator, MIN_OF, Choose::Least, None);
    let evaluator = aggregate(evaluator, MAX_OF, Choose::Greatest, None);
    let evaluator = aggregate(evaluator, SAMPLE_OF, Choose::First, None);
    let function = |evaluator: QueryEvaluator, name: &str, f: fn(&Kept, &[ox::Term]) -> Option<ox::Term>| {
        let kept = kept.clone();
        evaluator.with_custom_function(ox::NamedNode::new_unchecked(name), move |args| f(&kept, args))
    };
    let evaluator = function(evaluator, PUT, |kept, args| {
        let [arg, place] = args else { return None };
        kept.put(place, kept.given(arg))
    });
    let evaluator = function(evaluator, NUMBER, |kept, args| {
        let [arg, place] = args else { return None };
        let term = kept.given(arg);
        super::numeric::Number::of(&term)?;
        kept.put(place, term)
    });
    let evaluator = function(evaluator, TYPED, |kept, args| {
        let [ox::Term::Literal(lexical), ox::Term::NamedNode(datatype), place] = args else { return None };
        if lexical.datatype() != ox::vocab::xsd::STRING {
            return None;
        }
        kept.put(place, ox::Literal::new_typed_literal(lexical.value(), datatype.clone()).into())
    });
    let evaluator = function(evaluator, OBJECT, |kept, args| {
        let [arg, place] = args else { return None };
        let ox::Term::Triple(t) = kept.given(arg) else { return None };
        kept.put(place, t.object)
    });
    let evaluator = function(evaluator, WHOLE, |kept, args| {
        let [arg, place] = args else { return None };
        let term = kept.given(arg);
        match super::numeric::Number::of(&term) {
            Some(super::numeric::Number::Integer(_)) => kept.put(place, term),
            _ => kept.leave(place, term),
        }
    });
    let evaluator = function(evaluator, CAST, |kept, args| {
        let [arg, ox::Term::NamedNode(target), place] = args else { return None };
        let term = kept.given(arg);
        match &term {
            ox::Term::Literal(l) if keeps(l, target.as_str().strip_prefix(XSD)?) => kept.put(place, cast(l, target.as_str())?.into()),
            ox::Term::Literal(l) => match computed(l, target.as_str()) {
                Some(literal) => kept.put(place, literal?.into()),
                None => kept.leave(place, term),
            },
            _ => kept.leave(place, term),
        }
    });
    let evaluator = function(evaluator, READ, |kept, args| {
        let [place] = args else { return None };
        let left = kept.held().left.get_mut(place_of(place)?)?.take()?;
        Some(super::numeric::read(left).into())
    });
    let evaluator = function(evaluator, STR, |kept, args| {
        let [arg] = args else { return None };
        Some(ox::Literal::new_simple_literal(lexical(&kept.term(arg))?).into())
    });
    let evaluator = function(evaluator, DATATYPE, |kept, args| {
        let [arg] = args else { return None };
        match kept.given(arg) {
            ox::Term::Literal(l) if seq::handle_of(&l.clone().into()).is_none() => Some(l.datatype().into_owned().into()),
            _ => None,
        }
    });
    let evaluator = function(evaluator, STRING, |kept, args| {
        let [arg] = args else { return None };
        Some(ox::Literal::new_simple_literal(cast_to_string(&kept.given(arg))?).into())
    });
    let evaluator = function(evaluator, SAME, |kept, args| {
        let [a, b] = args else { return None };
        Some(ox::Literal::from(kept.term(a) == kept.term(b)).into())
    });
    let (last, kept) = (Arc::clone(slot), kept.clone());
    evaluator.with_custom_function(ox::NamedNode::new_unchecked(KEEP), move |args| {
        let [arg, place] = args else { return None };
        // The variable's value, given to an expression just now.
        let term = exact_term(&last, arg).map_or_else(|| arg.clone(), |t| kept.value(t));
        kept.put(place, term)
    })
}

/// Jena's `STR` of `term` (`NodeFunctions.str`): of an IRI, a literal, and a
/// triple term, each of its parts in Turtle; of a blank node its label after
/// `_:`; `None` for a sequence.
pub(super) fn lexical(term: &Term) -> Option<String> {
    Some(match term {
        Term::Iri(i) => i.to_string(),
        Term::Blank(label) => format!("_:{label}"),
        Term::Literal(l) => l.lexical().to_owned(),
        Term::Triple(_) => crate::export::jena_str_of_triple(term)?,
        Term::Sequence(_) => return None,
    })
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

/// Jena's cast of `literal` to `target`, where [`keeps`] does not hold and Jena's
/// answer is not `spareval`'s, whose integers have 64 bits and whose decimals 18
/// digits after the point: a number made an integer or a decimal, anything made a
/// boolean, a date-time made a time (its lexical form's). `Some(None)` where the
/// cast fails, `None` for any other cast.
fn computed(literal: &ox::Literal, target: &str) -> Option<Option<ox::Literal>> {
    let made = |lexical: String| ox::Literal::new_typed_literal(lexical, ox::NamedNode::new_unchecked(target));
    let number = || super::numeric::Number::of(&literal.clone().into());
    match (target.strip_prefix(XSD)?, xsd(literal)) {
        ("integer", Some("decimal" | "double" | "float")) => Some(number()?.integer_lexical().map(made)),
        ("decimal", Some("double" | "float")) => Some(number()?.decimal_lexical().map(made)),
        // NaN is false, as in XPath and in the rule `castToBoolean` quotes; it gives true.
        ("boolean", source) => Some(match (number(), source, literal.value()) {
            (Some(n), ..) => Some(made((!n.is_nothing()).to_string())),
            (None, Some("string"), "true" | "1") => Some(made("true".to_owned())),
            (None, Some("string"), "false" | "0") => Some(made("false".to_owned())),
            (None, Some("string"), _) => None,
            _ => cast(literal, target),
        }),
        ("time", Some(source @ ("dateTime" | "dateTimeStamp"))) if valid(source, literal.value()) => {
            literal.value().trim().split_once('T').map(|(_, time)| Some(made(time.to_owned())))
        }
        _ => None,
    }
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
/// other literal by its lexical form. `None` for a blank node, a triple term or
/// a sequence.
fn cast_to_string(term: &ox::Term) -> Option<String> {
    let l = match term {
        ox::Term::NamedNode(n) => return Some(n.as_str().to_owned()),
        ox::Term::Literal(l) if seq::handle_of(term).is_none() => l,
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
    /// Where a variable's term is read, `None` where the argument is another
    /// expression, which gives stand-ins.
    slot: Option<ExactSlot>,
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
        let term = match &self.slot {
            Some(slot) => exact_term(slot, &element).unwrap_or(element),
            None => self.kept.given(&element),
        };
        let term = self.kept.spelled(term);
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

    /// The reference's answers, but for NaN's, which it makes true.
    #[test]
    fn casts_compute_what_jena_computes() {
        for (literal, target, expected) in [
            (lit("0.333333333333333333333333", "decimal"), "integer", Some("0")),
            (lit("-0.333333333333333333333333", "decimal"), "integer", Some("-0")),
            (lit("123456789012345678901234567890.5", "decimal"), "integer", Some("123456789012345678901234567890")),
            (lit("-0.0", "decimal"), "integer", Some("0")),
            (lit("5.", "decimal"), "integer", Some("5")),
            (lit("-0e0", "double"), "integer", Some("0")),
            (lit("-1.9e0", "double"), "integer", Some("-1")),
            (lit("1e30", "double"), "integer", Some("1000000000000000000000000000000")),
            (lit("1152921504606846976e0", "double"), "integer", Some("1152921504606846976")),
            (lit("INF", "double"), "integer", None),
            (lit("-1.9e0", "double"), "decimal", Some("-1.9")),
            (lit("1e30", "double"), "decimal", Some("1000000000000000000000000000000.0")),
            (lit("-0", "float"), "decimal", Some("0.0")),
            (lit("0.1", "float"), "decimal", Some("0.10000000149011612")),
            (lit("0.000", "decimal"), "boolean", Some("false")),
            (lit("007", "short"), "boolean", Some("true")),
            (lit("NaN", "double"), "boolean", Some("false")),
            (lit("1", "string"), "boolean", Some("true")),
            (lit(" 1", "string"), "boolean", None),
            (lit("x", "integer"), "boolean", None),
            (ox::Literal::new_language_tagged_literal_unchecked("1", "en"), "boolean", Some("1")),
            (lit("2020-01-01T12:34:56.7890-00:00", "dateTime"), "time", Some("12:34:56.7890-00:00")),
            (lit("2020-01-01T24:00:00", "dateTime"), "time", Some("24:00:00")),
        ] {
            assert!(!keeps(&literal, target), "{literal} to {target}");
            let made = computed(&literal, &format!("{XSD}{target}")).unwrap_or_else(|| panic!("{literal} to {target} is not computed"));
            assert_eq!(made, expected.map(|lexical| lit(lexical, target)), "{literal} to {target}");
        }
        for (literal, target) in [(lit("x", "decimal"), "integer"), (lit("1", "boolean"), "integer"), (lit("2020-01-01", "date"), "time")] {
            assert_eq!(computed(&literal, &format!("{XSD}{target}")), None, "{literal} to {target}");
        }
    }
}
