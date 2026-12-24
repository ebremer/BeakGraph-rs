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
//!   value's term in Jena (`AccSum` adds from the second on);
//! - what an aggregate with `DISTINCT` is of: Jena tells terms apart there
//!   (`AccumulatorExpr`), `spareval` values ([`Distinct`]).
//!
//! Anywhere else - compared, added to, a condition - only its value counts, and
//! the expression is left as it is, but for a cast `spareval` does not have or
//! makes another way ([`CAST_OF`], [`VALUE`]). Jena casts a float to `xsd:double`
//! by its lexical form and a double to `xsd:decimal` by its shortest, so that
//! `xsd:double("0.1"^^xsd:float) = 0.1e0` and `xsd:decimal(0.1e0) = 0.1`, and
//! `spareval` by the values, `0.10000000149011612` and `0.100000000000000006`:
//! those casts are made here where they may be given a float or a double, the
//! store's or one the query makes ([`binary`]). `COUNT` of an expression passes
//! over the rows where it is an error, as in Jena ([`valued`]).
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
use std::collections::{HashSet, VecDeque};
use std::sync::{Arc, Mutex};

use oxrdf as ox;
use spareval::{AggregateFunctionAccumulator, QueryEvaluator};
use spargebra::Query;
use spargebra::algebra::{AggregateExpression, AggregateFunction, Expression, Function, GraphPattern};
use spargebra::term::Variable;

use super::numeric::{Number, Whole};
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
/// The value of the term its argument stands in for: a cast's, where that is what counts.
const VALUE: &str = "urn:x-beakgraph:value";
/// `CAST_OF(?v, T)`: that value of the cast of a variable, in one call.
const CAST_OF: &str = "urn:x-beakgraph:cast-of";
/// With the name of a field after it, one of [`FIELDS`], `FIELD_OF_YEAR(?v)`: that of what a variable
/// is bound to, where it is of a type `spareval` finds none in and Jena does ([`field`]).
const FIELD_OF: &str = "urn:x-beakgraph:field-of:";
/// `FIELD(e, f, n)`: that of what `e` gives; where it is of another type an error, and left for [`READ`].
const FIELD: &str = "urn:x-beakgraph:field";
/// [`FIELD`] where the field is a timezone, a duration.
const ZONE: &str = "urn:x-beakgraph:zone";
/// `WHOLE(e, f, n)`, `f` the name of `CEIL`, `FLOOR` or `ROUND`: the term `e` gives,
/// if it is an integer, and what the function gives of a decimal; else an
/// error, and what `e` gives is left for [`READ`].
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

/// The aggregate `COUNT(DISTINCT e)` of an expression is made into.
const COUNT_DISTINCT: &str = "urn:x-beakgraph:count-distinct";
/// What the names of the aggregates begin with that `GROUP_CONCAT(DISTINCT ?v)`
/// is made into: its separator follows, in hexadecimal.
const CONCAT_DISTINCT: &str = "urn:x-beakgraph:concat-distinct:";
/// The same of any other expression, which gives stand-ins.
const CONCAT_DISTINCT_OF: &str = "urn:x-beakgraph:concat-distinct-of:";

/// Whether `name` is an aggregate that is the same whatever rows are repeated: the
/// least or the greatest of its values, or how many there are.
pub(super) fn takes_repeats(name: &str) -> bool {
    [MIN, MAX, MIN_OF, MAX_OF, COUNT_DISTINCT].contains(&name)
}

/// The separator of the aggregate `name`, if `GROUP_CONCAT(DISTINCT ?v)` was made into it.
pub(super) fn concat_separator(name: &str) -> Option<String> {
    separator(name.strip_prefix(CONCAT_DISTINCT)?)
}

fn separator(hex: &str) -> Option<String> {
    let bytes = hex.as_bytes().chunks(2).map(|pair| u8::from_str_radix(std::str::from_utf8(pair).ok()?, 16).ok());
    String::from_utf8(bytes.collect::<Option<_>>()?).ok()
}

/// Whether the function `name` reads the terms all its arguments give: those a
/// division in them is computed Jena's way for (see `numeric`).
pub(super) fn reads_terms(name: &str) -> bool {
    [STR, STRING, SAME, seq::MAKE, seq::IN].contains(&name)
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

/// Whether the function `name` gives a field of a date or a duration: a number, or a string.
pub(super) fn gives_field(name: &str) -> bool {
    name == FIELD || name.strip_prefix(FIELD_OF).is_some_and(|field| field != "TIMEZONE")
}

/// The fields of [`field_of`].
const FIELDS: [&str; 8] = ["YEAR", "MONTH", "DAY", "HOURS", "MINUTES", "SECONDS", "TIMEZONE", "TZ"];

/// The name of `f`, if it is one of the functions that give a field ([`field`]).
fn field_of(f: &Function) -> Option<&'static str> {
    Some(match f {
        Function::Year => "YEAR",
        Function::Month => "MONTH",
        Function::Day => "DAY",
        Function::Hours => "HOURS",
        Function::Minutes => "MINUTES",
        Function::Seconds => "SECONDS",
        Function::Timezone => "TIMEZONE",
        Function::Tz => "TZ",
        _ => return None,
    })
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
/// Jena may keep - numbers, booleans, dates, times and durations - and those
/// `spareval` does not have, to the integer types ([`DERIVED`]) and the `g*` types.
const CASTS: [&str; 28] = [
    "long",
    "int",
    "short",
    "byte",
    "nonPositiveInteger",
    "negativeInteger",
    "nonNegativeInteger",
    "positiveInteger",
    "unsignedLong",
    "unsignedInt",
    "unsignedShort",
    "integer",
    "decimal",
    "float",
    "double",
    "boolean",
    "anyURI",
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

/// How many of [`CASTS`], its first, are types derived from `xsd:integer`: those
/// Jena casts to (`StandardFunctions`), which `xsd:unsignedByte` is not among.
const DERIVED: usize = 11;

/// Whether `local` is `integer` or one of the [`DERIVED`] types.
fn integral(local: &str) -> bool {
    local == "integer" || CASTS[..DERIVED].contains(&local)
}

/// Whether `spareval`'s own cast to `local` will do where only the value
/// counts: to a number, but for those past what it holds, which `wide` has cast
/// here. A boolean, a date or a duration it reads otherwise.
pub(super) fn cast_by_value(local: &str) -> bool {
    matches!(local, "integer" | "decimal" | "float" | "double")
}

/// The temporal ones among [`CASTS`].
fn temporal(local: &str) -> bool {
    !integral(local) && !matches!(local, "decimal" | "float" | "double" | "boolean" | "anyURI")
}

/// What [`query`] made of a query.
#[derive(Clone, Default)]
pub(super) struct Uses {
    /// Whether it now reads stored literals, with a function or an aggregate of this module.
    pub(super) reads: bool,
    /// The names of the aggregates its `GROUP_CONCAT(DISTINCT ...)`s were made into.
    pub(super) concats: Vec<String>,
}

/// The casts of a query `spareval` would make by the value, where Jena makes
/// them by the lexical form, and which may be given such a value.
#[derive(Clone, Copy, Default)]
struct Binary {
    /// To `xsd:double`, of a float.
    double: bool,
    /// To `xsd:decimal`, of a float or a double.
    decimal: bool,
}

/// Those of `query`: of a value the store has, `holds` saying whether it may
/// have one of a type, or of one the query is written with, casts to, computes
/// or types a string as.
fn binary(query: &mut Query, holds: impl Fn(&str) -> bool) -> Binary {
    /// Which of the two types a datatype is, a float or a double.
    fn kinds(datatype: &str) -> (bool, bool) {
        (datatype.ends_with("XMLSchema#float"), datatype.ends_with("XMLSchema#double"))
    }
    fn of_term(term: &spargebra::term::GroundTerm) -> (bool, bool) {
        match term {
            spargebra::term::GroundTerm::NamedNode(n) => kinds(n.as_str()),
            spargebra::term::GroundTerm::Literal(l) => kinds(l.datatype().as_str()),
            spargebra::term::GroundTerm::Triple(t) => of_term(&t.object),
        }
    }
    let mut casts = Binary::default();
    let (mut float, mut double) = (false, false);
    let mut see = |(f, d): (bool, bool)| {
        float |= f;
        double |= d;
    };
    walk::patterns(walk::pattern_of(query), &mut |p| {
        walk::own_expressions(p, &mut |e| {
            walk::expressions(e, &mut |e| match e {
                Expression::NamedNode(n) => see(kinds(n.as_str())),
                Expression::Literal(l) => see(kinds(l.datatype().as_str())),
                Expression::FunctionCall(f, args) => {
                    match cast_to(f).map(|t| t.as_str()) {
                        Some(super::XSD_DOUBLE) => casts.double = true,
                        Some(super::XSD_DECIMAL) => casts.decimal = true,
                        _ => {}
                    }
                    see(match f {
                        // Of a type that may be read or computed.
                        Function::StrDt if !matches!(args.get(1), Some(Expression::NamedNode(_))) => (true, true),
                        Function::Rand => (false, true),
                        Function::Custom(name) if name.as_str().starts_with(XSD) => kinds(name.as_str()),
                        // Another's, which may give any number.
                        Function::Custom(name) if !name.as_str().starts_with("urn:x-beakgraph:") => (true, true),
                        _ => (false, false),
                    });
                }
                _ => {}
            })
        });
        if let GraphPattern::Values { bindings, .. } = p {
            bindings.iter().flatten().flatten().for_each(|term| see(of_term(term)));
        }
    });
    let any_float = (casts.double || casts.decimal) && (float || holds("float"));
    Binary { double: casts.double && any_float, decimal: casts.decimal && (any_float || double || holds("double")) }
}

/// Whether `e` may give an `xsd:float`, or where `double` an `xsd:double`, if there is one.
fn may_be_binary(e: &Expression, double: bool) -> bool {
    let of = |e: &Expression| may_be_binary(e, double);
    let is = |datatype: &str| datatype == super::XSD_FLOAT || (double && datatype == super::XSD_DOUBLE);
    match e {
        Expression::Variable(_) => true,
        Expression::Literal(l) => is(l.datatype().as_str()),
        Expression::Add(a, b) | Expression::Subtract(a, b) | Expression::Multiply(a, b) | Expression::Divide(a, b) => of(a) || of(b),
        Expression::If(_, a, b) => of(a) || of(b),
        Expression::Coalesce(list) => list.iter().any(of),
        Expression::UnaryPlus(a) | Expression::UnaryMinus(a) => of(a),
        Expression::FunctionCall(f, args) => match f {
            Function::Abs | Function::Ceil | Function::Floor | Function::Round => args.iter().any(of),
            Function::StrDt | Function::Object => true,
            Function::Rand => double,
            Function::Custom(name) => match cast_to(f) {
                Some(to) => is(to.as_str()),
                None => !gives_plain(name.as_str()),
            },
            _ => false,
        },
        _ => false,
    }
}

/// Rewrites `query` (see the module's documentation), `holds` saying whether
/// the store may have a literal of the XSD type with a local name.
pub(super) fn query(query: &mut Query, holds: impl Fn(&str) -> bool) -> Uses {
    let mut rewriter = Rewriter { binary: binary(query, holds), ..Rewriter::default() };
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
    rewriter.uses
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
    matches!(f, Function::Ceil | Function::Floor | Function::Round | Function::Triple) || field_of(f).is_some() || cast_to(f).is_some()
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
    uses: Uses,
    /// The casts to be made here though `spareval` has them ([`binary`]).
    binary: Binary,
}

impl Rewriter {
    /// A place of its own, as an argument: the stand-in of what is kept there.
    fn place(&mut self) -> Expression {
        self.places += 1;
        self.uses.reads = true;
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
    /// term, and `xsd:string`, `SEQ` and the casts Jena makes of terms
    /// ([`cast_by_value`]) always.
    fn reader(&mut self, e: &mut Expression) {
        let own = match e {
            Expression::FunctionCall(f, args) if args.len() == 1 && cast_to(f).is_some() => {
                let target = cast_to(f).expect("a cast").clone();
                let of_binary = match target.as_str() {
                    super::XSD_DOUBLE => self.binary.double && may_be_binary(&args[0], false),
                    super::XSD_DECIMAL => self.binary.decimal && may_be_binary(&args[0], true),
                    _ => false,
                };
                if !of_binary && target.as_str().strip_prefix(XSD).is_some_and(cast_by_value) {
                    return;
                }
                if matches!(args[0], Expression::Variable(_)) {
                    *e = call(CAST_OF, vec![std::mem::replace(&mut args[0], nothing()), Expression::NamedNode(target)]);
                    self.uses.reads = true;
                } else {
                    self.kept(e);
                    *e = call(VALUE, vec![std::mem::replace(e, nothing())]);
                }
                return;
            }
            Expression::FunctionCall(f, args) if args.len() == 1 && field_of(f).is_some() => {
                let name = field_of(f).expect("a field");
                let mut arg = std::mem::replace(&mut args[0], nothing());
                self.uses.reads = true;
                let other = if matches!(arg, Expression::Variable(_)) {
                    args[0] = arg.clone();
                    let native = Expression::FunctionCall(f.clone(), std::mem::take(args));
                    vec![native, call(&format!("{FIELD_OF}{name}"), vec![arg])]
                } else {
                    self.kept(&mut arg);
                    let place = self.place();
                    let native = Expression::FunctionCall(f.clone(), vec![call(READ, vec![place.clone()])]);
                    let own = if name == "TIMEZONE" { ZONE } else { FIELD };
                    vec![call(own, vec![arg, Expression::Literal(ox::Literal::new_simple_literal(name)), place]), native]
                };
                *e = Expression::Coalesce(other);
                return;
            }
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
        self.uses.reads = true;
        for a in args {
            self.kept(a);
        }
    }

    /// `a`, if it is one of `MIN`, `MAX`, `SAMPLE` and `SUM`, or `DISTINCT`, made
    /// to read the terms its argument gives - `DISTINCT` is of terms, as Jena
    /// has it (`AccumulatorExpr`), and `spareval`'s of values - and all but `SUM`
    /// and `AVG` made aggregates of this module.
    fn aggregate(&mut self, a: &mut AggregateExpression) {
        let AggregateExpression::FunctionCall { name, expr, distinct } = a else { return };
        let of_variable = matches!(expr, Expression::Variable(_));
        let concat;
        let own = match (&*name, of_variable) {
            (AggregateFunction::Count, _) if bound_as_it_is(expr) => return,
            (AggregateFunction::Count, _) if *distinct => {
                self.kept(expr);
                pass_over(expr);
                COUNT_DISTINCT
            }
            (AggregateFunction::Count, _) => {
                valued(expr);
                return;
            }
            (AggregateFunction::GroupConcat { .. }, _) if !*distinct || matches!(expr, Expression::FunctionCall(Function::Str, _)) => {
                return;
            }
            (AggregateFunction::GroupConcat { separator }, of_variable) => {
                let hex: String = separator.as_deref().unwrap_or(" ").bytes().map(|b| format!("{b:02x}")).collect();
                concat = format!("{}{hex}", if of_variable { CONCAT_DISTINCT } else { CONCAT_DISTINCT_OF });
                self.uses.concats.push(concat.clone());
                &concat
            }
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
            (AggregateFunction::Avg, false) if *distinct => {
                self.kept(expr);
                return;
            }
            _ => return,
        };
        if !of_variable && own != COUNT_DISTINCT {
            self.kept(expr);
        }
        if matches!(name, AggregateFunction::Sample) {
            pass_over(expr);
        }
        *name = AggregateFunction::Custom(ox::NamedNode::new_unchecked(own));
        *distinct = false;
        self.uses.reads = true;
    }

    /// Makes `e` give a stand-in of the term it is wherever its value may not
    /// say it (see the module's documentation). Says whether a stand-in may come
    /// of it: if not, `e` gives a value that is computed, or says its term.
    fn kept(&mut self, e: &mut Expression) -> bool {
        let made = match e {
            // The value of a stand-in, wanted no more.
            Expression::FunctionCall(Function::Custom(f), args) if f.as_str() == VALUE => {
                *e = std::mem::replace(&mut args[0], nothing());
                return true;
            }
            Expression::FunctionCall(Function::Custom(f), args) if f.as_str() == CAST_OF => {
                let Some(Expression::NamedNode(target)) = args.pop() else { unreachable!("made with its type") };
                *e = Expression::FunctionCall(Function::Custom(target), std::mem::take(args));
                return self.kept(e);
            }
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
                let name = match f {
                    Function::Ceil => "CEIL",
                    Function::Floor => "FLOOR",
                    _ => "ROUND",
                };
                let place = self.place();
                args.extend([Expression::Literal(ox::Literal::new_simple_literal(name)), place.clone()]);
                let computed = Expression::FunctionCall(f.clone(), vec![call(READ, vec![place])]);
                Expression::Coalesce(vec![call(WHOLE, args), computed])
            }
            Expression::FunctionCall(f, args) if args.len() == 1 && cast_to(f).is_some() => {
                self.kept(&mut args[0]);
                let mut args = std::mem::take(args);
                let place = self.place();
                let target = cast_to(f).expect("a cast").clone();
                let own = target.as_str().strip_prefix(XSD).is_some_and(cast_by_value);
                args.extend([Expression::NamedNode(target), place.clone()]);
                let cast = call(CAST, args);
                if own {
                    let computed = Expression::FunctionCall(f.clone(), vec![call(READ, vec![place])]);
                    Expression::Coalesce(vec![cast, computed])
                } else {
                    cast
                }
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

/// The argument `e` of an aggregate that passes over what has no value, as
/// `SAMPLE` and `COUNT` do, made to say so: one of our own would fail on it.
fn pass_over(e: &mut Expression) {
    let value = std::mem::replace(e, nothing());
    *e = Expression::Coalesce(vec![value, Expression::Literal(none())]);
}

/// The argument `e` of a `COUNT`, made into something `spareval` counts where `e`
/// has a value and not where it is an error: it counts none of a group with
/// an error in it, but for a variable's or a constant's. `isIRI(e)` is true or
/// false of any value, and the `IF` an error where `e` is one; `e` is evaluated
/// once, where an `IN` would evaluate it for each item.
fn valued(e: &mut Expression) {
    let counted = || Box::new(Expression::Literal(ox::Literal::from(true)));
    let any = Expression::FunctionCall(Function::IsIri, vec![std::mem::replace(e, nothing())]);
    *e = Expression::If(Box::new(any), counted(), counted());
}

/// `e`, if it is a literal whose value may be another's too, made to say its
/// own datatype ([`WRITTEN`]); says whether it was one.
fn write(e: &mut Expression) -> bool {
    let Expression::Literal(l) = e else { return false };
    if says_its_term(l) {
        return false;
    }
    *l = unread(l);
    true
}

/// `l`, a literal whose value `spareval` would read and should not, made to say its own datatype ([`WRITTEN`]).
pub(super) fn unread(l: &ox::Literal) -> ox::Literal {
    ox::Literal::new_typed_literal(l.value(), ox::NamedNode::new_unchecked(format!("{WRITTEN}{}", l.datatype().as_str())))
}

/// `term`, or the literal it is where it is one made by [`unread`].
pub(super) fn as_written(term: &ox::Term) -> std::borrow::Cow<'_, ox::Term> {
    match term {
        ox::Term::Literal(l) if let Some(l) = read(l) => std::borrow::Cow::Owned(l.into()),
        _ => std::borrow::Cow::Borrowed(term),
    }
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

/// `term` as a function gives it to be computed with: `spareval` reads its value of it.
fn value_of(term: ox::Term) -> ox::Term {
    match &term {
        ox::Term::Literal(l) if super::numeric::is_misfit(l) => unread(l).into(),
        _ => super::numeric::read(term).into(),
    }
}

/// `evaluator` with the functions and the aggregates of this module, `concats`
/// among them ([`Uses::concats`]), reading stored terms from `slot`.
pub(super) fn with_functions(evaluator: QueryEvaluator, slot: &ExactSlot, kept: &Kept, concats: &[String]) -> QueryEvaluator {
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
    let counted = kept.clone();
    let mut evaluator = evaluator.with_custom_aggregate_function(ox::NamedNode::new_unchecked(COUNT_DISTINCT), move || {
        Box::new(Distinct { slot: None, kept: counted.clone(), seen: HashSet::new(), joined: None, error: false })
    });
    for name in concats {
        let (slot, hex) = match name.strip_prefix(CONCAT_DISTINCT) {
            Some(hex) => (Some(slot.clone()), hex),
            None => (None, name.strip_prefix(CONCAT_DISTINCT_OF).unwrap_or_default()),
        };
        let (separator, kept) = (separator(hex).unwrap_or_default(), kept.clone());
        evaluator = evaluator.with_custom_aggregate_function(ox::NamedNode::new_unchecked(name), move || {
            let joined = Some((String::new(), separator.clone()));
            Box::new(Distinct { slot: slot.clone(), kept: kept.clone(), seen: HashSet::new(), joined, error: false })
        });
    }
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
        let [arg, ox::Term::Literal(name), place] = args else { return None };
        let to = match name.value() {
            "CEIL" => Whole::Ceil,
            "FLOOR" => Whole::Floor,
            _ => Whole::Round,
        };
        let term = kept.given(arg);
        match Number::of(&term) {
            Some(Number::Integer(_)) => kept.put(place, term),
            Some(n @ Number::Decimal(_)) => kept.put(place, n.whole(to).literal().into()),
            _ => kept.leave(place, term),
        }
    });
    let evaluator = function(evaluator, CAST, |kept, args| {
        let [arg, ox::Term::NamedNode(target), place] = args else { return None };
        let term = kept.given(arg);
        match &term {
            ox::Term::Literal(l) => match cast_or_computed(l, target.as_str()) {
                Some(literal) => kept.put(place, literal?.into()),
                None => kept.leave(place, term),
            },
            _ => kept.leave(place, term),
        }
    });
    let evaluator = function(evaluator, READ, |kept, args| {
        let [place] = args else { return None };
        let left = kept.held().left.get_mut(place_of(place)?)?.take()?;
        Some(value_of(left))
    });
    let evaluator = function(evaluator, VALUE, |kept, args| {
        let [arg] = args else { return None };
        Some(value_of(kept.given(arg)))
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
    let evaluator = [FIELD, ZONE].into_iter().fold(evaluator, |evaluator, name| {
        function(evaluator, name, |kept, args| {
            let [arg, ox::Term::Literal(name), place] = args else { return None };
            let term = kept.given(arg);
            match &term {
                ox::Term::Literal(l) if let Some(field) = field(l, name.value()) => Some(field.into()),
                _ => kept.leave(place, term),
            }
        })
    });
    let evaluator = FIELDS.into_iter().fold(evaluator, |evaluator, name| {
        let last = Arc::clone(slot);
        evaluator.with_custom_function(ox::NamedNode::new_unchecked(format!("{FIELD_OF}{name}")), move |args| {
            // A value has the datatype its term has, where that is one of these.
            let [arg @ ox::Term::Literal(l)] = args else { return None };
            xsd(l).filter(|local| has_fields(local))?;
            match exact_term(&last, arg) {
                Some(ox::Term::Literal(stored)) => Some(field(&stored, name)?.into()),
                _ => Some(field(l, name)?.into()),
            }
        })
    });
    let (last, own) = (Arc::clone(slot), kept.clone());
    let evaluator = evaluator.with_custom_function(ox::NamedNode::new_unchecked(CAST_OF), move |args| {
        let [arg, ox::Term::NamedNode(target)] = args else { return None };
        let ox::Term::Literal(l) = exact_term(&last, arg).map_or_else(|| arg.clone(), |t| own.value(t)) else { return None };
        cast_or_computed(&l, target.as_str())?.map(Into::into)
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
        target if integral(target) => matches!(source, Some("double" | "float" | "decimal" | "boolean")),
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
    let spaced = local != "anyURI" && (lexical.starts_with(' ') || lexical.ends_with(' '));
    if !valid(local, lexical) || (spaced && !(temporal(local) && !local.ends_with("uration"))) {
        return None;
    }
    Some(ox::Literal::new_typed_literal(lexical, datatype))
}

/// Jena's cast of `literal` to `target`: [`cast`] or [`computed`], as [`keeps`] has it.
pub(super) fn cast_or_computed(literal: &ox::Literal, target: &str) -> Option<Option<ox::Literal>> {
    if keeps(literal, target.strip_prefix(XSD)?) { Some(cast(literal, target)) } else { computed(literal, target) }
}

/// Whether the function `name` is a cast, SPARQL's or as [`query`] makes it where
/// its value counts: a literal, or an error.
pub(super) fn casts(name: &str) -> bool {
    [VALUE, CAST_OF].contains(&name) || name.strip_prefix(XSD).is_some_and(|local| local == "string" || CASTS.contains(&local))
}

/// Whether `e` is what [`CAST`] or [`WHOLE`] left ([`READ`]): a value `spareval` is to compute with.
pub(super) fn reads_left(e: &Expression) -> bool {
    matches!(e, Expression::FunctionCall(Function::Custom(f), _) if f.as_str() == READ)
}

/// Whether `e` is a cast to a date, a time or a duration, as [`query`] makes it
/// where its value counts: a value of that type, or an error.
pub(super) fn casts_to_temporal(e: &Expression) -> bool {
    let Expression::FunctionCall(Function::Custom(f), args) = e else { return false };
    let to = |target: &Expression| matches!(target, Expression::NamedNode(t) if t.as_str().strip_prefix(XSD).is_some_and(temporal));
    match (f.as_str(), args.as_slice()) {
        (CAST_OF, [_, target]) | (CAST, [_, target, _]) => to(target),
        (VALUE, [cast]) => casts_to_temporal(cast),
        _ => false,
    }
}

/// Jena's cast of `literal` to `target`, where [`keeps`] does not hold and Jena's
/// answer is not `spareval`'s, whose integers have 64 bits and whose decimals 18
/// digits after the point: a number made an integer or a decimal, anything made a
/// boolean, a date, a time or a duration, by the lexical form. `Some(None)` where
/// the cast fails, `None` for a cast that is `spareval`'s ([`cast_by_value`]).
fn computed(literal: &ox::Literal, target: &str) -> Option<Option<ox::Literal>> {
    let made = |lexical: String| ox::Literal::new_typed_literal(lexical, ox::NamedNode::new_unchecked(target));
    let number = || super::numeric::Number::of(&literal.clone().into());
    match (target.strip_prefix(XSD)?, xsd(literal)) {
        (target, Some("decimal" | "double" | "float")) if integral(target) => {
            let lexical = number().and_then(|n| n.integer_lexical()).filter(|lexical| valid(target, lexical));
            Some(lexical.map(made))
        }
        // Jena makes true an `xsd:negativeInteger` too, "1"; there it is an error, as in XPath.
        (target, Some("boolean")) if integral(target) => {
            let one = number::parse_boolean(literal.value()).map(|b| if b { "1" } else { "0" });
            Some(one.filter(|lexical| valid(target, lexical)).map(|lexical| made(lexical.to_owned())))
        }
        ("decimal", Some("double" | "float")) => Some(number()?.decimal_lexical().map(made)),
        ("decimal", Some("boolean")) => {
            Some(number::parse_boolean(literal.value()).map(|b| made(if b { "1.0" } else { "0.0" }.to_owned())))
        }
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
        // Jena leaves this one an `xsd:dateTimeStamp`.
        ("dateTime", Some(source @ "dateTimeStamp")) if valid(source, literal.value()) => Some(Some(made(literal.value().to_owned()))),
        (part @ ("yearMonthDuration" | "dayTimeDuration"), Some(source))
            if source.ends_with("uration") && valid(source, literal.value()) =>
        {
            Some(Some(made(part_of_duration(literal.value(), part == "yearMonthDuration"))))
        }
        (target, _) if temporal(target) => Some(date_of(literal).and_then(|(date, zone)| date_as(date, zone, target)).map(made)),
        _ => None,
    }
}

/// The date of `literal`, a date-time or a date, and its timezone as they are
/// written: `24:00:00` is of the day it ends, as in Jena's calendar.
fn date_of(literal: &ox::Literal) -> Option<(&str, &str)> {
    let source = xsd(literal)?;
    if !matches!(source, "dateTime" | "dateTimeStamp" | "date") || !valid(source, literal.value()) {
        return None;
    }
    let text = literal.value().trim();
    if let Some((date, time)) = text.split_once('T') {
        return Some((date, time.find(['Z', '+', '-']).map_or("", |at| &time[at..])));
    }
    let zone = match text.len().checked_sub(6).map(|at| text.split_at(at)) {
        _ if text.ends_with('Z') => 1,
        Some((_, zone)) if zone.starts_with(['+', '-']) && zone.contains(':') => 6,
        _ => 0,
    };
    Some(text.split_at(text.len() - zone))
}

/// The lexical form of Jena's cast of `date`, in `zone`, to `target`, another of
/// the types with a date in them (`XSDFuncOp.dateTimeCast`): the `g*` types
/// without the timezone, and a year before the first as Java's `%04d` has it.
fn date_as(date: &str, zone: &str, target: &str) -> Option<String> {
    let (year_month, day) = date.rsplit_once('-')?;
    let (year, month) = year_month.rsplit_once('-')?;
    let year = match year.strip_prefix('-') {
        Some(before) => format!("-{:0>3}", before.trim_start_matches('0')),
        None => year.to_owned(),
    };
    Some(match target {
        "dateTime" => format!("{date}T00:00:00{zone}"),
        "date" => format!("{date}{zone}"),
        "gYear" => year,
        "gYearMonth" => format!("{year}-{month}"),
        "gMonth" => format!("--{month}"),
        "gMonthDay" => format!("--{month}-{day}"),
        "gDay" => format!("---{day}"),
        _ => return None,
    })
}

/// The fields of the duration `lexical`, a valid one, as numbers with their
/// designators: those of its date, and those of its time.
fn duration_fields(lexical: &str) -> [Vec<(String, char)>; 2] {
    let text = lexical.trim().trim_start_matches('-');
    let (date, time) = text.split_once('T').unwrap_or((text, ""));
    [date, time].map(|part| {
        let mut fields = Vec::new();
        let mut digits = String::new();
        for c in part.trim_start_matches('P').chars() {
            if c.is_ascii_digit() || c == '.' {
                digits.push(c);
                continue;
            }
            // `BigInteger` and `BigDecimal`: no zeros before the number.
            let number = digits.trim_start_matches('0');
            let zero = if number.is_empty() || number.starts_with('.') { "0" } else { "" };
            fields.push((format!("{zero}{number}"), c));
            digits.clear();
        }
        fields
    })
}

/// Whether [`field`] finds fields in the type `local`: a duration, or one of the `g*` types.
fn has_fields(local: &str) -> bool {
    local.ends_with("uration") || local.starts_with('g')
}

/// The field `name` of `literal`, `YEAR` and so on, where it is a duration or of
/// one of the `g*` types: SPARQL has these functions of date-times, Jena of those
/// too (`XSDFuncOp.getYear`). A duration's are the numbers it is written with,
/// without its sign, and 0 where it has none, but for a timezone. `None` for a
/// field the type has not, and for any other type: that is `spareval`'s.
fn field(literal: &ox::Literal, name: &str) -> Option<ox::Literal> {
    let (source, lexical) = (xsd(literal)?, literal.value());
    let typed = |lexical: &str, local: &str| ox::Literal::new_typed_literal(lexical, ox::NamedNode::new_unchecked(format!("{XSD}{local}")));
    if source.ends_with("uration") && valid(source, lexical) {
        let [date, time] = duration_fields(lexical);
        let (fields, designator) = match name {
            "YEAR" => (date, 'Y'),
            "MONTH" => (date, 'M'),
            "DAY" => (date, 'D'),
            "HOURS" => (time, 'H'),
            "MINUTES" => (time, 'M'),
            "SECONDS" => (time, 'S'),
            _ => return None,
        };
        let number = fields.into_iter().find(|(_, c)| *c == designator).map_or_else(|| "0".to_owned(), |(n, _)| n);
        if name == "SECONDS" {
            return Some(typed(&super::numeric::Decimal::parse(&number)?.canonical(), "decimal"));
        }
        return Some(typed(&number, "integer"));
    }
    if !source.starts_with('g') || !valid(source, lexical) {
        return None;
    }
    let calendar = match crate::order::typed_value_of(literal.datatype().as_str(), lexical) {
        crate::order::Value::Instant(_, calendar) => calendar,
        _ => return None,
    };
    let (year, month, day) = calendar.date_fields();
    let text = lexical.trim();
    let zone = match text.len().checked_sub(6).and_then(|at| text.get(at..)) {
        _ if !calendar.has_timezone() => "",
        _ if text.ends_with('Z') => "Z",
        Some(zone) => zone,
        None => return None,
    };
    match name {
        "YEAR" => Some(typed(&year?.to_string(), "integer")),
        "MONTH" => Some(typed(&month?.to_string(), "integer")),
        "DAY" => Some(typed(&day?.to_string(), "integer")),
        "TZ" => Some(ox::Literal::new_simple_literal(zone)),
        "TIMEZONE" if zone == "Z" => Some(typed("PT0S", "dayTimeDuration")),
        "TIMEZONE" => {
            let sign = if zone.starts_with('-') { "-" } else { "" };
            let (hours, minutes) = zone.get(1..)?.split_once(':')?;
            let part = |digits: &str, designator: &str| match digits.trim_start_matches('0') {
                "" => String::new(),
                number => format!("{number}{designator}"),
            };
            let (hours, minutes) = (part(hours, "H"), part(minutes, "M"));
            let none = hours.is_empty() && minutes.is_empty();
            Some(typed(&if none { "PT0S".to_owned() } else { format!("{sign}PT{hours}{minutes}") }, "dayTimeDuration"))
        }
        _ => None,
    }
}

/// Whether `lexical` is an `xsd:anyURI`'s, as Jena's validator has it (Xerces'
/// `AnyURIDV` and `URI`, RFC 2396 with what that does not allow escaped first):
/// anything, but for a scheme that is none, or has nothing after it, a `%`
/// without two digits, a second `#`, and brackets in a path that are not an
/// address's.
fn valid_uri(lexical: &str) -> bool {
    let text = lexical.trim_matches([' ', '\t', '\n', '\r']);
    let b = text.as_bytes();
    let escaped = |at: usize| b.get(at + 1..at + 3).is_some_and(|d| d.iter().all(u8::is_ascii_hexdigit));
    if !(0..b.len()).all(|at| b[at] != b'%' || escaped(at)) || b.iter().filter(|&&c| c == b'#').count() > 1 {
        return false;
    }
    let before = &text[..text.find(['/', '?', '#']).unwrap_or(text.len())];
    let (scheme, rest) = match before.split_once(':') {
        Some((scheme, _)) => (Some(scheme), &text[scheme.len() + 1..]),
        None => (None, text),
    };
    if let Some(scheme) = scheme {
        let named = scheme.starts_with(|c: char| c.is_ascii_alphabetic())
            && scheme.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.'));
        if !named || rest.is_empty() || rest.starts_with('#') {
            return false;
        }
        if !rest.starts_with('/') {
            return true;
        }
    }
    let path = &rest[..rest.find(['?', '#']).unwrap_or(rest.len())];
    let path = match path.strip_prefix("//").map(|p| p.split_at(p.find('/').unwrap_or(p.len()))) {
        Some((authority, path)) if address(authority) => path,
        _ => path,
    };
    !path.contains(['[', ']'])
}

/// Whether `authority` is an IPv6 address in brackets, with a user before it or
/// a port after it, or neither.
fn address(authority: &str) -> bool {
    let host = authority.rsplit_once('@').map_or(authority, |(_, host)| host);
    let Some((address, port)) = host.strip_prefix('[').and_then(|h| h.split_once(']')) else { return false };
    let port = port.is_empty() || port.strip_prefix(':').is_some_and(|p| p.is_empty() || p.parse::<u16>().is_ok());
    port && address.parse::<std::net::Ipv6Addr>().is_ok()
}

/// The lexical form of Jena's cast of the duration `lexical` to
/// `xsd:yearMonthDuration`, if `months`, or to `xsd:dayTimeDuration`
/// (`castToDuration`): the fields of that type it has, as numbers, those of the other
/// left out; zero where it has none.
fn part_of_duration(lexical: &str, months: bool) -> String {
    let negative = lexical.trim().starts_with('-');
    let [dates, times] = duration_fields(lexical);
    let times = if months { Vec::new() } else { times };
    let dates: Vec<_> = dates.into_iter().filter(|(_, c)| matches!(c, 'Y' | 'M') == months).collect();
    if dates.is_empty() && times.is_empty() {
        return if months { "P0M" } else { "PT0S" }.to_owned();
    }
    let write = |fields: &[(String, char)]| fields.iter().map(|(n, c)| format!("{n}{c}")).collect::<String>();
    let nothing = dates.iter().chain(&times).all(|(n, _)| n.bytes().all(|b| matches!(b, b'0' | b'.')));
    let sign = if negative && !nothing { "-" } else { "" };
    format!("{sign}P{}{}{}", write(&dates), if times.is_empty() { "" } else { "T" }, write(&times))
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
        "anyURI" => valid_uri(lexical),
        local if temporal(local) => {
            plainly_dated(local, lexical)
                || !matches!(crate::order::typed_value_of(&format!("{XSD}{local}"), lexical), crate::order::Value::Unknown)
        }
        integer => number::parse_integer_of(integer, lexical).is_some(),
    }
}

/// Whether `lexical` is a date or a date-time of the type `local` in the plainest
/// form, `2020-01-31T10:00:00Z` with the `Z` or without, on a day every month has:
/// valid, as most are, and told so without reading its numbers.
fn plainly_dated(local: &str, lexical: &str) -> bool {
    let b = lexical.as_bytes();
    let two = |at: usize, least: u8, most: u8| match b.get(at..at + 2) {
        Some(&[a @ b'0'..=b'9', c @ b'0'..=b'9']) => (least..=most).contains(&((a - b'0') * 10 + (c - b'0'))),
        _ => false,
    };
    let is = |at: usize, c: u8| b.get(at) == Some(&c);
    let year = b.get(..4).is_some_and(|y| y.iter().all(u8::is_ascii_digit) && y != b"0000");
    if !(year && is(4, b'-') && two(5, 1, 12) && is(7, b'-') && two(8, 1, 28)) {
        return false;
    }
    let zone = match local {
        "date" => &b[10..],
        "dateTime" | "dateTimeStamp"
            if is(10, b'T') && two(11, 0, 23) && is(13, b':') && two(14, 0, 59) && is(16, b':') && two(17, 0, 59) =>
        {
            &b[19..]
        }
        _ => return false,
    };
    zone == b"Z" || (zone.is_empty() && local != "dateTimeStamp")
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

/// [`COUNT_DISTINCT`] and the `GROUP_CONCAT(DISTINCT ...)`s: the terms of a
/// group, each one once.
struct Distinct {
    /// Where a variable's term is read, `None` where the argument is another
    /// expression, which gives stand-ins.
    slot: Option<ExactSlot>,
    kept: Kept,
    seen: HashSet<ox::Term>,
    /// The strings of the terms so far, put together, and what goes between them;
    /// `None` where the terms are only counted.
    joined: Option<(String, String)>,
    /// Whether a term had no string: a sequence.
    error: bool,
}

impl AggregateFunctionAccumulator for Distinct {
    fn accumulate(&mut self, element: ox::Term) {
        if self.error || matches!(&element, ox::Term::Literal(l) if l.datatype().as_str() == NONE) {
            return;
        }
        let term = match &self.slot {
            Some(slot) => exact_term(slot, &element).unwrap_or(element),
            None => self.kept.given(&element),
        };
        let term = self.kept.spelled(term);
        if self.seen.contains(&term) {
            return;
        }
        if let Some((text, separator)) = &mut self.joined {
            // As it is: a stored `1.00` too, which a computed number is not written as.
            let Some(string) = lexical(&seq::term_of(&term)) else {
                self.error = true;
                return;
            };
            if !self.seen.is_empty() {
                text.push_str(separator);
            }
            text.push_str(&string);
        }
        self.seen.insert(term);
    }

    fn finish(&mut self) -> Option<ox::Term> {
        if self.error {
            return None;
        }
        Some(match self.joined.take() {
            Some((text, _)) => ox::Literal::new_simple_literal(text).into(),
            None => ox::Literal::from(i64::try_from(self.seen.len()).ok()?).into(),
        })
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

    /// The reference's answers.
    #[test]
    fn fields_of_what_is_no_date_time() {
        let all = |literal: &ox::Literal| {
            FIELDS.map(|name| field(literal, name).map_or_else(|| "-".to_owned(), |l| l.value().to_owned())).join(" ")
        };
        for (lexical, local, fields) in [
            ("P1Y2M3DT4H5M6.70S", "duration", "1 2 3 4 5 6.7 - -"),
            ("-P1Y2M3DT4H5M6.7S", "duration", "1 2 3 4 5 6.7 - -"),
            ("PT90M", "dayTimeDuration", "0 0 0 0 90 0.0 - -"),
            ("P14M", "yearMonthDuration", "0 14 0 0 0 0.0 - -"),
            ("2020", "gYear", "2020 - - - - - - "),
            ("-0044", "gYear", "-44 - - - - - - "),
            ("2020-05Z", "gYearMonth", "2020 5 - - - - PT0S Z"),
            ("--05-06+05:30", "gMonthDay", "- 5 6 - - - PT5H30M +05:30"),
            ("---06-05:00", "gDay", "- - 6 - - - -PT5H -05:00"),
            ("--05+00:00", "gMonth", "- 5 - - - - PT0S +00:00"),
            // `spareval`'s, and none's.
            ("2020-01-31T10:00:00Z", "dateTime", "- - - - - - - -"),
            ("2020-01-31", "date", "- - - - - - - -"),
            ("2020-13", "gYearMonth", "- - - - - - - -"),
            ("P1", "duration", "- - - - - - - -"),
            ("1", "integer", "- - - - - - - -"),
        ] {
            assert_eq!(all(&lit(lexical, local)), fields, "{lexical} as {local}");
        }
    }

    /// As `XSDDatatype.XSDanyURI.isValid` has it.
    #[test]
    fn uris_as_the_reference_validates_them() {
        for uri in [
            "",
            "a",
            "http://e/x",
            "a b",
            " http://e/x ",
            "é<>",
            "http://e/{x}",
            "x:y",
            "x:[",
            "a/b:c",
            "?a:b",
            "#a",
            "//h/p",
            "//[::1]:80/a",
            "//u@[::1]",
            "http://[::1]",
            "http://e?[",
            "http://e/%41",
            "a?b?c",
            "\u{1}",
        ] {
            assert!(valid_uri(uri), "{uri}");
        }
        for uri in
            ["::", ":a", "%zz", "a%4", "1a:b", "é:b", "a b:c", "x:", "x:#a", "a#b#c", "[", "http://e/[", "//[::1/", "//[x]/", "//[::1]:x/"]
        {
            assert!(!valid_uri(uri), "{uri}");
        }
        for (literal, target, expected) in [
            (lit("01", "integer"), "anyURI", Some("01")),
            (lit(" a b ", "string"), "anyURI", Some(" a b ")),
            (lit("%zz", "string"), "anyURI", None),
            (lit("a", "anyURI"), "anyURI", Some("a")),
            (lit("1", "anyURI"), "int", Some("1")),
            (lit("2020-01-01", "anyURI"), "date", None),
        ] {
            let made = cast_or_computed(&literal, &format!("{XSD}{target}")).expect("one of ours");
            assert_eq!(made, expected.map(|lexical| lit(lexical, target)), "{literal} to {target}");
        }
    }

    /// What is plainly a date is one, and the rest is left to be read.
    #[test]
    fn a_plain_date_is_a_valid_one() {
        for (local, lexical, plain) in [
            ("date", "2020-01-28", true),
            ("date", "0001-12-01Z", true),
            ("dateTime", "2020-01-28T23:59:59", true),
            ("dateTimeStamp", "2020-01-28T00:00:00Z", true),
            ("dateTimeStamp", "2020-01-28T00:00:00", false),
            ("date", "2020-01-31", false),
            ("date", "0000-01-01", false),
            ("date", "2020-13-01", false),
            ("date", "2020-00-01", false),
            ("date", "2020-01-00", false),
            ("date", "2020-01-01T00:00:00", false),
            ("date", "2020-01-01ZZ", false),
            ("date", "2020-1-01", false),
            ("dateTime", "2020-01-01", false),
            ("dateTime", "2020-01-01T24:00:00", false),
            ("dateTime", "2020-01-01T23:60:00", false),
            ("dateTime", "2020-01-01T23:00:60", false),
            ("dateTime", "2020-01-01T23:00", false),
            ("dateTime", "", false),
            ("gYear", "2020-01-01", false),
        ] {
            assert_eq!(plainly_dated(local, lexical), plain, "{lexical} as {local}");
            let read = !matches!(crate::order::typed_value_of(&format!("{XSD}{local}"), lexical), crate::order::Value::Unknown);
            assert!(read || !plain, "{lexical} as {local}");
        }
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
            (lit("x", "decimal"), "integer", None),
            (lit("true", "boolean"), "integer", Some("1")),
            (lit("1.99", "decimal"), "int", Some("1")),
            (lit("2147483648.0", "decimal"), "int", None),
            (lit("1500", "double"), "short", Some("1500")),
            (lit("-1", "float"), "unsignedShort", None),
            (lit("0", "boolean"), "positiveInteger", None),
            (lit("P1Y2M3DT4H", "duration"), "dayTimeDuration", Some("P3DT4H")),
            (lit("-P1Y2M3DT4H", "duration"), "yearMonthDuration", Some("-P1Y2M")),
            (lit("PT60M", "dayTimeDuration"), "yearMonthDuration", Some("P0M")),
            (lit("P14M", "yearMonthDuration"), "dayTimeDuration", Some("PT0S")),
            (lit("P1Y007DT01M01.50S", "duration"), "dayTimeDuration", Some("P7DT1M1.50S")),
            (lit("P1YT0.0S", "duration"), "dayTimeDuration", Some("PT0.0S")),
            (lit("-P0Y3D", "duration"), "yearMonthDuration", Some("P0Y")),
            (lit("-P1Y0D", "duration"), "dayTimeDuration", Some("P0D")),
            (lit("2020-01-31T24:00:00-00:00", "dateTime"), "date", Some("2020-01-31-00:00")),
            (lit("2020-01-31T10:00:00.5+02:00", "dateTime"), "date", Some("2020-01-31+02:00")),
            (lit("2020-01-31+14:00", "date"), "dateTime", Some("2020-01-31T00:00:00+14:00")),
            (lit("2020-01-31", "date"), "gMonthDay", Some("--01-31")),
            (lit("-0044-03-15Z", "date"), "gYearMonth", Some("-044-03")),
            (lit("12020-01-31T24:00:00Z", "dateTime"), "gYear", Some("12020")),
            (lit("2020-01-31", "date"), "time", None),
            (lit("12:00:00", "time"), "date", None),
            (lit("2020-02-30T00:00:00", "dateTime"), "date", None),
            (lit("2020-01-01T12:34:56.7890-00:00", "dateTime"), "time", Some("12:34:56.7890-00:00")),
            (lit("2020-01-01T24:00:00", "dateTime"), "time", Some("24:00:00")),
            (lit("1", "boolean"), "decimal", Some("1.0")),
            (lit("false", "boolean"), "decimal", Some("0.0")),
        ] {
            assert!(!keeps(&literal, target), "{literal} to {target}");
            let made = computed(&literal, &format!("{XSD}{target}")).unwrap_or_else(|| panic!("{literal} to {target} is not computed"));
            assert_eq!(made, expected.map(|lexical| lit(lexical, target)), "{literal} to {target}");
        }
    }
}
