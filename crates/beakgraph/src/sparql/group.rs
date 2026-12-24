//! Aggregates over joins, on ids, in workers: the reference's `GroupOnIds`.
//!
//! A `GROUP BY` of plain variables (or none) whose aggregates are counts,
//! `COUNT(*)`, `COUNT(?v)` and `COUNT(DISTINCT ?v)`, `SUM`, `AVG`, `MIN`
//! and `MAX` of a variable, or `GROUP_CONCAT` of one, `DISTINCT` or not, over
//! a block of triple patterns in the active graph, with `OPTIONAL` blocks of
//! triple patterns after them and filters that compare a variable of the
//! block with a number (`?v > 5`, `?v <= 2.5e0`, ...) or ask that its string
//! begin with a constant's (`STRSTARTS(STR(?v), STR(<iri>))`), and their
//! conjunctions, is answered here rather than by the
//! evaluator: the rows are read as the ids they are stored as, joined by index
//! lookups, filtered, and aggregated, and the groups found are handed to the
//! evaluator as one reserved pattern whose rows are the groups, so that
//! `HAVING`, `ORDER BY` and what is around the group run as before.
//!
//! - **The group** is found by the ids of the key variables; **the counts**
//!   are of rows, of rows where a variable is bound, and of a variable's
//!   distinct ids.
//! - **`SUM` and `AVG`** are the evaluator's, Jena's `AccSum` and `AccAvg`
//!   (`numeric`): each value the number the accumulator would be given, the
//!   stored term made the expression term the dataset gives the evaluator;
//!   `SUM` of one value its stored term; the average Jena's division. Exact
//!   values (integers, decimals) are added in any order; from a group's first
//!   float or double on, the values are added one by one in the order of the
//!   rows.
//! - **`MIN` and `MAX`** are Jena's `AccMin` and `AccMax` (`stored`): the
//!   stored terms compared by `ORDER BY`'s order, the first of equals kept.
//! - **`GROUP_CONCAT`** is of `STR` of its values (`scope` makes it so, as
//!   Jena's `AccGroupConcat` reads them), the lexical form as stored
//!   (`EXACT_STR`): the strings joined in the order of the rows, those of
//!   `GROUP_CONCAT(DISTINCT STR(?v))` each once where first met, compared as
//!   strings, and those of `GROUP_CONCAT(DISTINCT ?v)` once for each term
//!   (`stored`), so that `1` and `"1"` are two. A blank node's string is
//!   the label it goes out with: where one is met, the evaluator answers.
//! - **A missing value**, or one `SUM` or `AVG` cannot read as a number,
//!   fails its aggregate, as it fails the evaluator's.
//! - **A filter** compares as the evaluator compares: the stored term made the
//!   expression term the dataset gives it, and the numbers compared in the
//!   type the two make, by `oxsdatatypes` as `spareval` does; anything not a
//!   number fails it.
//! - **Workers.** The rows of the first pattern are read in batches, each
//!   divided among the threads, every thread joining and aggregating its part
//!   with groups of its own; the parts are put together in the order of the
//!   rows. The patterns are joined in the order the planner chains them
//!   (`reorder`), so that the rows come in the order the evaluator's lookups
//!   give them: totals of doubles over a block's patterns are the evaluator's
//!   to the last digit (an `OPTIONAL`'s rows may come in another order than
//!   its left join gives them), and the groups come in the order one thread
//!   finds them, on any number of threads.
//!
//! Where the order of the rows could change an answer and the parts cannot be
//! put together as the rows would - a `MIN` or `MAX` of times, durations or
//! the `g` types, or of dates with a timezone and dates without, which Jena's
//! order does not order transitively (dates of one kind it does, and dates,
//! date-times and the rest by their value spaces); two distinct
//! terms equal in that order; exact values added after a double in a part
//! that was not the first - the query is left to the evaluator, as are a key
//! that is an expression, `DISTINCT` in an aggregate but a count or a
//! `GROUP_CONCAT`, a `GROUP_CONCAT` with an `OPTIONAL` (whose rows may come
//! in another order than its left join gives them), a `GRAPH`,
//! a `UNION`, a merged default graph, a pattern after an `OPTIONAL`, a filter
//! over what an `OPTIONAL` binds, a group within the block whose filter or
//! `OPTIONAL` names a variable only what is around it binds (it does not see
//! that one's values), and a variable both predicate and subject or object.

use std::cmp::Ordering;
use std::collections::{HashMap, HashSet};
use std::hash::BuildHasherDefault;
use std::rc::Rc;
use std::sync::Arc;

use indexmap::IndexMap;
use oxrdf::{Literal, Variable};
use oxsdatatypes::{Decimal, Double, Float};
use spareval::{ExpressionTerm, QueryableDataset};
use spargebra::algebra::{AggregateExpression, AggregateFunction, Expression, GraphPattern};
use spargebra::term::{NamedNodePattern, TermPattern, TriplePattern};

use super::XSD_DECIMAL;
use super::numeric::Number;
use super::order::Key;
use super::{Dataset, Node, node_of, walk};
use crate::BeakGraph;
use crate::par::FastHasher;

type FastBuild = BuildHasherDefault<FastHasher>;

const XSD_STRING: &str = "http://www.w3.org/2001/XMLSchema#string";

/// The rows of the first pattern read at once, then divided among the threads.
const BATCH: usize = 1 << 18;

/// The fewest rows a thread is given.
const CHUNK: usize = 1 << 12;

/// A place of a triple pattern: a constant's id, in the place's id space, or
/// a variable's slot in a row.
#[derive(Clone, Copy, Debug)]
enum At {
    Id(u64),
    Slot(usize),
}

/// A comparison of a filter.
#[derive(Clone, Copy, Debug)]
enum Op {
    Lt,
    Le,
    Gt,
    Ge,
}

/// A filter on a variable's slot.
#[derive(Clone)]
struct Test {
    slot: usize,
    check: Check,
}

/// What a filter asks of a value.
#[derive(Clone)]
enum Check {
    /// `?v op c`: the constant as the evaluator holds it.
    Compare { op: Op, constant: ExpressionTerm },
    /// `STRSTARTS(STR(?v), "c")`: the string `STR` makes of the value begins with `c`.
    Starts(String),
}

/// An aggregate, of a variable's slot.
#[derive(Clone, Copy, Debug)]
enum Agg {
    /// `COUNT(*)`
    Rows,
    /// `COUNT(?v)`: the rows that bind the slot.
    Bound(usize),
    /// `COUNT(DISTINCT ?v)`
    Distinct(usize),
    /// `SUM(?v)`, Jena's `AccSum` (`numeric`).
    Sum(usize),
    /// `AVG(?v)`, Jena's `AccAvg`.
    Avg(usize),
    /// `MIN(?v)`, Jena's `AccMin` (`stored`): the least, the first of equals.
    Min(usize),
    /// `MAX(?v)`
    Max(usize),
    /// `SAMPLE(?v)`, as `stored` makes it: the first value in the order of
    /// the rows, a row without one passed over.
    Sample(usize),
    /// `GROUP_CONCAT(STR(?v))`, `DISTINCT` or not, as the query's rewrite
    /// gives it (`scope`), or `GROUP_CONCAT(DISTINCT ?v)` (`stored`), with the
    /// plan's separator `sep`: the strings in the order of the rows, each
    /// distinct one, or each distinct term's, once in the order first met.
    Concat { slot: usize, distinct: Once, sep: usize },
}

/// What a `GROUP_CONCAT` has once.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Once {
    Not,
    Strings,
    Terms,
}

/// A grouped count over a join, planned: its graph, its patterns in the order
/// they are joined, its filters, keys and counts.
pub(super) struct Plan {
    /// The graph read; `None` when the pattern can have no row.
    graph: Option<u64>,
    slots: usize,
    /// For each slot, whether its ids are predicates'.
    predicate_slot: Vec<bool>,
    required: Vec<[At; 3]>,
    optional: Vec<Vec<[At; 3]>>,
    tests: Vec<Test>,
    keys: Vec<usize>,
    aggs: Vec<Agg>,
    /// The separators of the `GROUP_CONCAT`s.
    separators: Vec<String>,
    /// Rows that begin at given values of one slot rather than at the first
    /// pattern's rows: the slot, and its ids, sorted ([`seeded`]).
    seed: Option<(usize, Vec<u64>)>,
    /// The groups kept, by their keys' ids; all when `None`.
    allowed: Option<HashSet<Box<[Option<u64>]>, FastBuild>>,
}

/// The slots of a plan's variables, by name.
#[derive(Default)]
struct Slots {
    names: HashMap<String, usize>,
    predicate: Vec<bool>,
    other: Vec<bool>,
}

impl Slots {
    fn slot(&mut self, name: &str) -> usize {
        if let Some(&s) = self.names.get(name) {
            return s;
        }
        self.names.insert(name.to_owned(), self.predicate.len());
        self.predicate.push(false);
        self.other.push(false);
        self.predicate.len() - 1
    }
}

/// A block of the inner pattern: its triple patterns, its `OPTIONAL` blocks after them, its filters.
#[derive(Default)]
struct Block {
    required: Vec<TriplePattern>,
    optional: Vec<Vec<TriplePattern>>,
    filters: Vec<Expression>,
}

impl Block {
    /// The block `pattern` is; `None` where it is not one.
    fn of(pattern: &GraphPattern) -> Option<Block> {
        match pattern {
            GraphPattern::Bgp { patterns } => Some(Block { required: patterns.clone(), ..Block::default() }),
            GraphPattern::Join { left, right } => Block::of(left)?.joined(Block::of(right)?),
            GraphPattern::LeftJoin { left, right, expression: None } => {
                let mut block = Block::of(left)?;
                match right.as_ref() {
                    GraphPattern::Bgp { patterns } if !patterns.is_empty() => block.optional.push(patterns.clone()),
                    _ => return None,
                }
                Some(block)
            }
            GraphPattern::Filter { expr, inner } => {
                let mut block = Block::of(inner)?;
                block.filters.push(expr.clone());
                Some(block)
            }
            _ => None,
        }
    }

    /// The block of this one's rows joined with `right`'s; `None` where it is not one.
    fn joined(mut self, right: Block) -> Option<Block> {
        // A pattern after an OPTIONAL is joined with its rows, not before them.
        if !self.optional.is_empty() || self.is_changed_by(&right) || right.is_changed_by(&self) {
            return None;
        }
        self.required.extend(right.required);
        self.optional = right.optional;
        self.filters.extend(right.filters);
        Some(self)
    }

    /// Whether a filter or an `OPTIONAL` of this block would see, made one
    /// block with `other`, a variable that `other` binds and this block's own
    /// patterns do not. Each side of a join is a group of its own, evaluated
    /// before the join: in `{ ?x :p ?c { ?y :q ?x FILTER(?c < 9) } }` the
    /// filter's `?c` is unbound and there is no row, and in
    /// `{ ?x :p ?c { ?y :q ?x OPTIONAL { ?y :r ?c } } }` a row whose two `?c`
    /// differ is none.
    fn is_changed_by(&self, other: &Block) -> bool {
        let mut own: HashSet<Variable> = HashSet::new();
        let mut theirs: HashSet<Variable> = HashSet::new();
        self.required.iter().for_each(|t| walk::triple_variables(t, &mut |v| _ = own.insert(v.clone())));
        other.required.iter().chain(other.optional.iter().flatten()).for_each(|t| {
            walk::triple_variables(t, &mut |v| _ = theirs.insert(v.clone()));
        });
        let mut changed = false;
        let mut read = |v: &Variable| changed |= !own.contains(v) && theirs.contains(v);
        self.optional.iter().flatten().for_each(|t| walk::triple_variables(t, &mut read));
        self.filters.iter().for_each(|e| walk::expression_variables(e, &mut read));
        changed
    }
}

/// The name a pattern's variable or blank node has in a row; `None` for a term.
fn name_of(t: &TermPattern) -> Option<String> {
    match t {
        TermPattern::Variable(v) => Some(v.as_str().to_owned()),
        TermPattern::BlankNode(b) => Some(format!("_:{}", b.as_str())),
        _ => None,
    }
}

/// The plan of `GROUP BY keys` with `aggregates` over `inner`, when every
/// aggregate is a count and `inner` is a block this answers.
pub(super) fn plan(
    inner: &GraphPattern,
    keys: &[Variable],
    aggregates: &[(Variable, AggregateExpression)],
    dataset: &Dataset<'_>,
) -> crate::Result<Option<Plan>> {
    plan_from(inner, keys, aggregates, dataset, None)
}

/// The fewest times fewer values a group's rows must begin at than its
/// first pattern has rows, for [`seeded`] to begin there.
const SEEDED: u64 = 16;

/// The fewest rows a group's first pattern must have for [`seeded`] to look
/// at what it is joined with.
const SEEDED_FLOOR: u64 = 1 << 16;

/// The plan of `GROUP BY keys` with `aggregates` over `inner`, a group
/// joined on all its keys with `other`, which binds them in every row: only
/// the groups `other`'s rows join made, their rows begun at the values one
/// key takes in `other` rather than at the first pattern's rows (OKN's
/// `scales/booking-to-hearing` reads 2.2 million rows of 23 million). A
/// group's rows are the same, in another order, so only aggregates no order
/// changes are taken: the counts, and `MIN` and `MAX`, which leave to the
/// evaluator a choice the order would make. `None` when this does not answer
/// the group or `other`, or there are not [`SEEDED`] times fewer values to
/// begin at than rows of the first pattern.
pub(super) fn seeded(
    inner: &GraphPattern,
    keys: &[Variable],
    aggregates: &[(Variable, AggregateExpression)],
    other: &GraphPattern,
    dataset: &Dataset<'_>,
    cancel: Option<&super::Cancellation>,
) -> crate::Result<Option<Plan>> {
    let Some(whole) = plan(inner, keys, aggregates, dataset)? else { return Ok(None) };
    if keys.is_empty() || whole.aggs.iter().any(|a| matches!(a, Agg::Sum(_) | Agg::Avg(_) | Agg::Concat { .. } | Agg::Sample(_))) {
        return Ok(None);
    }
    let Some(graph) = whole.graph else { return Ok(None) };
    let first = whole.required[0];
    let id = |a: At| match a {
        At::Id(id) => Some(id),
        At::Slot(_) => None,
    };
    let scanned = dataset.bg.count_ids_raw(Some(graph), id(first[0]), id(first[1]), id(first[2]));
    if scanned < SEEDED_FLOOR {
        return Ok(None);
    }
    // The keys' values in `other`'s rows, on ids: no more of them than are worth beginning at.
    let Some(joined) = plan(other, keys, &[], dataset)? else { return Ok(None) };
    if joined.keys.iter().any(|&s| joined.predicate_slot[s]) {
        return Ok(None);
    }
    let cap = usize::try_from(scanned / SEEDED).unwrap_or(usize::MAX);
    let Some(groups) = crate::remote::caught(|| joined.groups(dataset.bg, cancel, Some(cap)))? else { return Ok(None) };
    // A key a row leaves unbound would join any value: no restriction then.
    let Some(rows) = groups.map.into_keys().map(|key| key.iter().copied().collect::<Option<Box<[u64]>>>()).collect::<Option<Vec<_>>>()
    else {
        return Ok(None);
    };
    // The key with the fewest values among them, of those the block's own patterns bind.
    let mut best: Option<(usize, Vec<u64>)> = None;
    for (k, &slot) in whole.keys.iter().enumerate() {
        let in_pattern =
            whole.required.iter().any(|t| matches!(t[0], At::Slot(s) if s == slot) || matches!(t[2], At::Slot(s) if s == slot));
        if !in_pattern || whole.predicate_slot[slot] {
            continue;
        }
        let mut ids: Vec<u64> = rows.iter().map(|row| row[k]).collect();
        ids.sort_unstable();
        ids.dedup();
        if best.as_ref().is_none_or(|(_, b)| ids.len() < b.len()) {
            best = Some((k, ids));
        }
    }
    let Some((k, ids)) = best else { return Ok(None) };
    if (ids.len() as u64).saturating_mul(SEEDED) >= scanned {
        return Ok(None);
    }
    let Some(mut plan) = plan_from(inner, keys, aggregates, dataset, Some(&keys[k]))? else { return Ok(None) };
    plan.seed = Some((plan.keys[k], ids));
    plan.allowed = Some(rows.iter().map(|row| row.iter().map(|&id| Some(id)).collect()).collect());
    Ok(Some(plan))
}

/// [`plan`], its rows begun at the values of `seed` when there is one.
fn plan_from(
    inner: &GraphPattern,
    keys: &[Variable],
    aggregates: &[(Variable, AggregateExpression)],
    dataset: &Dataset<'_>,
    seed: Option<&Variable>,
) -> crate::Result<Option<Plan>> {
    let Some(mut block) = Block::of(inner).filter(|b| !b.required.is_empty()) else { return Ok(None) };
    let graph = match dataset.state.default.as_slice() {
        [] => None,
        [g] => Some(*g),
        // A merge of several graphs, where a triple two of them hold is one row.
        _ => return Ok(None),
    };
    let mut slots = Slots::default();
    let mut empty = false;
    let mut triples = |patterns: &[TriplePattern], slots: &mut Slots, required: bool| -> crate::Result<Option<Vec<[At; 3]>>> {
        let mut out = Vec::with_capacity(patterns.len());
        let mut absent = false;
        for t in patterns {
            if matches!(t.subject, TermPattern::Triple(_) | TermPattern::Literal(_)) || matches!(t.object, TermPattern::Triple(_)) {
                return Ok(None);
            }
            // A place's slot or id; `None` for a term the store lacks.
            let at = |term: &TermPattern, slots: &mut Slots| -> crate::Result<Option<At>> {
                Ok(match name_of(term) {
                    Some(name) => {
                        let s = slots.slot(&name);
                        slots.other[s] = true;
                        Some(At::Slot(s))
                    }
                    None => {
                        let node = match term {
                            TermPattern::NamedNode(n) => node_of(dataset.bg, n.clone().into())?,
                            TermPattern::Literal(l) => node_of(dataset.bg, l.clone().into())?,
                            _ => unreachable!("a variable, a blank node or a term"),
                        };
                        match node {
                            Node::Object(id) => Some(At::Id(id)),
                            _ => None,
                        }
                    }
                })
            };
            let s = at(&t.subject, slots)?.unwrap_or_else(|| {
                absent = true;
                At::Id(0)
            });
            let p = match &t.predicate {
                NamedNodePattern::Variable(v) => {
                    let s = slots.slot(v.as_str());
                    slots.predicate[s] = true;
                    At::Slot(s)
                }
                NamedNodePattern::NamedNode(n) => {
                    if n.as_str().starts_with("urn:x-beakgraph:") {
                        return Ok(None);
                    }
                    match super::reorder::predicate_id(dataset, n)? {
                        Some(id) => At::Id(id),
                        None => {
                            absent = true;
                            At::Id(0)
                        }
                    }
                }
            };
            let o = at(&t.object, slots)?.unwrap_or_else(|| {
                absent = true;
                At::Id(0)
            });
            out.push([s, p, o]);
        }
        if absent {
            // A term the store lacks: no row, or an OPTIONAL that never matches.
            if required {
                empty = true;
            } else {
                return Ok(Some(Vec::new()));
            }
        }
        Ok(Some(out))
    };
    // The patterns in the order the planner chains them (`reorder`): the rows come in the
    // order the evaluator's lookups give them, which is the order totals are added in.
    if let Some(g) = graph {
        // The filters cut the pattern where they are placed, as the planner cuts it, unless an OPTIONAL is between.
        let filters: &[Expression] = if block.optional.is_empty() { &block.filters } else { &[] };
        let outer: HashSet<Variable> = seed.into_iter().cloned().collect();
        let order = super::reorder::order_of(dataset, &block.required, &[g], filters, &outer)?;
        block.required = order.into_iter().map(|i| block.required[i].clone()).collect();
    }
    let Some(required) = triples(&block.required, &mut slots, true)? else { return Ok(None) };
    let required_names: HashSet<String> = slots.names.keys().cloned().collect();
    let mut optional = Vec::new();
    for patterns in &block.optional {
        let Some(o) = triples(patterns, &mut slots, false)? else { return Ok(None) };
        if !o.is_empty() {
            optional.push(o);
        }
    }
    // A variable both predicate and subject or object: its ids are of two spaces.
    if slots.predicate.iter().zip(&slots.other).any(|(p, o)| *p && *o) {
        return Ok(None);
    }
    // The filters: conjunctions of comparisons of a variable the block's patterns bind with a number.
    let mut tests = Vec::new();
    for f in &block.filters {
        if !conjunction(f, &mut |v, check| {
            if !required_names.contains(v.as_str()) {
                return false;
            }
            let slot = slots.names[v.as_str()];
            if slots.predicate[slot] {
                return false;
            }
            tests.push(Test { slot, check });
            true
        }) {
            return Ok(None);
        }
    }
    let keys: Vec<usize> = keys.iter().map(|k| slots.slot(k.as_str())).collect();
    let mut aggs = Vec::new();
    let mut separators = Vec::new();
    for (_, aggregate) in aggregates {
        aggs.push(match aggregate {
            // In the order of the rows, which is the evaluator's but for an OPTIONAL's (see above).
            AggregateExpression::FunctionCall { name: AggregateFunction::GroupConcat { separator }, expr, distinct }
                if block.optional.is_empty() =>
            {
                let Some(v) = exact_str_of(expr) else { return Ok(None) };
                let slot = slots.slot(v.as_str());
                if slots.predicate[slot] {
                    return Ok(None);
                }
                separators.push(separator.clone().unwrap_or_else(|| " ".to_owned()));
                let distinct = if *distinct { Once::Strings } else { Once::Not };
                Agg::Concat { slot, distinct, sep: separators.len() - 1 }
            }
            // GROUP_CONCAT(DISTINCT ?v), as `stored` makes it: of the terms, not of their strings.
            AggregateExpression::FunctionCall { name: AggregateFunction::Custom(f), expr: Expression::Variable(v), distinct: false }
                if block.optional.is_empty() && super::stored::concat_separator(f.as_str()).is_some() =>
            {
                let slot = slots.slot(v.as_str());
                if slots.predicate[slot] {
                    return Ok(None);
                }
                separators.extend(super::stored::concat_separator(f.as_str()));
                Agg::Concat { slot, distinct: Once::Terms, sep: separators.len() - 1 }
            }
            // SAMPLE, the first of the values in the order of the rows: no OPTIONAL's, as above.
            AggregateExpression::FunctionCall { name: AggregateFunction::Custom(f), expr, distinct: false }
                if f.as_str() == super::stored::SAMPLE && block.optional.is_empty() =>
            {
                let Some(v) = super::stored::sampled(expr) else { return Ok(None) };
                let s = slots.slot(v.as_str());
                if slots.predicate[s] {
                    return Ok(None);
                }
                Agg::Sample(s)
            }
            AggregateExpression::CountSolutions { distinct: false } => Agg::Rows,
            AggregateExpression::FunctionCall { name: AggregateFunction::Count, expr: Expression::Variable(v), distinct } => {
                let s = slots.slot(v.as_str());
                if *distinct { Agg::Distinct(s) } else { Agg::Bound(s) }
            }
            // SUM, AVG, MIN and MAX of a variable, as `numeric` and `stored` made them aggregates of their own.
            AggregateExpression::FunctionCall { name: AggregateFunction::Custom(f), expr: Expression::Variable(v), distinct: false } => {
                let s = slots.slot(v.as_str());
                if slots.predicate[s] {
                    return Ok(None);
                }
                match f.as_str() {
                    super::numeric::SUM => Agg::Sum(s),
                    super::numeric::AVG => Agg::Avg(s),
                    super::stored::MIN => Agg::Min(s),
                    super::stored::MAX => Agg::Max(s),
                    _ => return Ok(None),
                }
            }
            _ => return Ok(None),
        });
    }
    let n = slots.predicate.len();
    let mut plan = Plan {
        graph: if empty { None } else { graph },
        slots: n,
        predicate_slot: slots.predicate,
        required,
        optional,
        tests,
        keys,
        aggs,
        separators,
        seed: None,
        allowed: None,
    };
    if let Some(g) = plan.graph {
        plan.order_optional(dataset.bg, g);
    }
    Ok(Some(plan))
}

/// A number written in a query - a literal, under unary `-` and `+` - as the
/// evaluator computes it; `None` for anything else.
fn number(e: &Expression) -> Option<ExpressionTerm> {
    use ExpressionTerm::{DecimalLiteral as Dec, DoubleLiteral as Dbl, FloatLiteral as Flt, IntegerLiteral as Int};
    match e {
        Expression::Literal(c) => match ExpressionTerm::from(oxrdf::Term::from(c.clone())) {
            n @ (Int(_) | Dec(_) | Flt(_) | Dbl(_)) => Some(n),
            _ => None,
        },
        Expression::UnaryPlus(inner) => number(inner),
        Expression::UnaryMinus(inner) => Some(match number(inner)? {
            Int(v) => Int(v.checked_neg()?),
            Dec(v) => Dec(v.checked_neg()?),
            Flt(v) => Flt(-v),
            Dbl(v) => Dbl(-v),
            _ => return None,
        }),
        _ => None,
    }
}

/// The string a constant is to a string function: `STR` of an IRI, a
/// literal of `xsd:string`; `None` for anything else.
fn constant_string(e: &Expression) -> Option<String> {
    match e {
        Expression::Literal(l) if l.datatype().as_str() == XSD_STRING => Some(l.value().to_owned()),
        Expression::FunctionCall(spargebra::algebra::Function::Str, args) => match args.as_slice() {
            [Expression::NamedNode(n)] => Some(n.as_str().to_owned()),
            [Expression::Literal(l)] if l.language().is_none() => Some(l.value().to_owned()),
            _ => None,
        },
        _ => None,
    }
}

/// `?v` of `STR(?v)` as the query's rewrites leave it: the stored lexical
/// form's [`super::EXACT_STR`].
fn exact_str_of(e: &Expression) -> Option<&Variable> {
    match e {
        Expression::FunctionCall(spargebra::algebra::Function::Custom(f), args) if f.as_str() == super::EXACT_STR => {
            match args.as_slice() {
                [Expression::Variable(v)] => Some(v),
                _ => None,
            }
        }
        _ => None,
    }
}

/// Calls `each` with each comparison of a variable and a number, and each
/// `STRSTARTS(STR(?v), c)`, in the conjunction `e`; false when `e` is
/// something else, or `each` refused one.
fn conjunction(e: &Expression, each: &mut dyn FnMut(&Variable, Check) -> bool) -> bool {
    let compare = |a: &Expression, b: &Expression, op: Op, flipped: Op| -> Option<(Variable, Check)> {
        match (a, b) {
            (Expression::Variable(v), c) => Some((v.clone(), Check::Compare { op, constant: number(c)? })),
            (c, Expression::Variable(v)) => Some((v.clone(), Check::Compare { op: flipped, constant: number(c)? })),
            _ => None,
        }
    };
    let found = match e {
        Expression::And(a, b) => return conjunction(a, each) && conjunction(b, each),
        Expression::Less(a, b) => compare(a, b, Op::Lt, Op::Gt),
        Expression::LessOrEqual(a, b) => compare(a, b, Op::Le, Op::Ge),
        Expression::Greater(a, b) => compare(a, b, Op::Gt, Op::Lt),
        Expression::GreaterOrEqual(a, b) => compare(a, b, Op::Ge, Op::Le),
        Expression::FunctionCall(spargebra::algebra::Function::StrStarts, args) => match args.as_slice() {
            [of, prefix] => match (exact_str_of(of), constant_string(prefix)) {
                (Some(v), Some(prefix)) => Some((v.clone(), Check::Starts(prefix))),
                _ => None,
            },
            _ => None,
        },
        _ => None,
    };
    match found {
        Some((v, check)) => each(&v, check),
        None => false,
    }
}

impl Plan {
    /// Orders each `OPTIONAL` block's patterns: each time one that shares a
    /// bound variable - its subject bound before its object, and fewer rows
    /// before more - and only then one that shares none.
    fn order_optional(&mut self, bg: &BeakGraph, graph: u64) {
        let rows = |t: &[At; 3]| {
            let id = |a: At| match a {
                At::Id(id) => Some(id),
                At::Slot(_) => None,
            };
            bg.count_ids_raw(Some(graph), id(t[0]), id(t[1]), id(t[2]))
        };
        let mut bound = vec![false; self.slots];
        let sort = |patterns: &mut Vec<[At; 3]>, bound: &mut Vec<bool>| {
            let mut left = std::mem::take(patterns);
            while !left.is_empty() {
                let is_bound = |a: At| matches!(a, At::Slot(s) if bound[s]);
                let rank = |t: &[At; 3]| {
                    let place = if is_bound(t[0]) {
                        0
                    } else if is_bound(t[2]) {
                        1
                    } else if is_bound(t[1]) {
                        2
                    } else {
                        3
                    };
                    (place, rows(t))
                };
                let best = (0..left.len()).min_by_key(|&i| rank(&left[i])).expect("one left");
                let t = left.remove(best);
                for a in t {
                    if let At::Slot(s) = a {
                        bound[s] = true;
                    }
                }
                patterns.push(t);
            }
        };
        for t in &self.required {
            for a in t {
                if let At::Slot(s) = *a {
                    bound[s] = true;
                }
            }
        }
        for block in &mut self.optional {
            let mut within = bound.clone();
            sort(block, &mut within);
        }
    }

    /// The groups, each its keys' and its aggregates' values, in the order a
    /// thread reading the rows in order finds them; `None` when the evaluator
    /// must answer after all (see [`Values::refused`]).
    pub(super) fn rows(&self, dataset: &Dataset<'_>, cancel: Option<&super::Cancellation>) -> crate::Result<Option<Vec<GroupRow>>> {
        let bg = dataset.bg;
        let Some(groups) = crate::remote::caught(|| self.groups(bg, cancel, None))? else { return Ok(None) };
        let mut numbers: HashMap<u64, Node> = HashMap::new();
        let mut number = |n: u64| -> crate::Result<Node> {
            if let Some(node) = numbers.get(&n) {
                return Ok(node.clone());
            }
            let node = node_of(bg, Literal::from(i64::try_from(n).unwrap_or(i64::MAX)).into())?;
            numbers.insert(n, node.clone());
            Ok(node)
        };
        // A value an aggregate computed, bound as the evaluator binds what its accumulator gives.
        let computed = |literal: Literal| dataset.internalize_expression_term(ExpressionTerm::from(oxrdf::Term::from(literal)));
        let mut rows = Vec::with_capacity(groups.map.len());
        for (key, tallies) in groups.map {
            let mut values = Vec::with_capacity(key.len() + self.aggs.len());
            for (i, id) in key.iter().enumerate() {
                values.push(match id {
                    None => None,
                    Some(id) if self.predicate_slot[self.keys[i]] => Some(dataset.predicate_node(*id)?),
                    Some(id) => Some(Node::Object(*id)),
                });
            }
            for (agg, tally) in self.aggs.iter().zip(tallies) {
                values.push(match (agg, tally) {
                    (_, Tally::Count(n)) => Some(number(n)?),
                    (_, Tally::Distinct(set)) => Some(number(set.len() as u64)?),
                    (_, Tally::Total { error: true, .. } | Tally::Pick { error: true, .. }) => None,
                    // No value: 0, as Jena's AccSum and AccAvg finish.
                    (_, Tally::Total { total: None, .. }) => Some(computed(Literal::from(0))?),
                    // SUM of one value is its term.
                    (Agg::Sum(_), Tally::Total { count: 1, first: Some(id), .. }) => Some(Node::Object(id)),
                    (Agg::Sum(_), Tally::Total { total: Some(total), .. }) => Some(computed(total.literal())?),
                    (_, Tally::Total { total: Some(total), count, .. }) => match super::numeric::average(total, count) {
                        Some(average) => Some(computed(average.literal())?),
                        None => None,
                    },
                    (_, Tally::Pick { best, .. }) => best.map(Node::Object),
                    (_, Tally::Joined { error: true, .. }) => None,
                    (_, Tally::Joined { text, .. }) => Some(computed(Literal::new_simple_literal(text))?),
                    (_, Tally::Sum { .. } | Tally::Concat { .. }) => unreachable!("a worker's tally is put together before"),
                });
            }
            rows.push(values.into());
        }
        Ok(Some(rows))
    }

    /// The groups the rows make: the first pattern's rows read in batches,
    /// each divided among the threads, their groups put together in order;
    /// `None` when the evaluator must answer after all, or there are more
    /// groups than `cap`.
    fn groups(&self, bg: &BeakGraph, cancel: Option<&super::Cancellation>, cap: Option<usize>) -> crate::Result<Option<Groups>> {
        let over = |groups: &Groups| cap.is_some_and(|cap| groups.map.len() > cap);
        let mut groups = Groups::new(self, true);
        let mut values = Values::new(bg);
        if let (Some(graph), Some((slot, seeds))) = (self.graph, &self.seed) {
            let threads = crate::par::threads(0);
            // Each value begins many rows: parts small enough that the threads end together.
            let size = seeds.len().div_ceil(threads * 8).max(64);
            type Job<'j> = Box<dyn FnOnce() -> crate::Result<Option<Groups>> + Send + 'j>;
            let jobs: Vec<Job<'_>> = seeds
                .chunks(size)
                .map(|chunk| Box::new(move || self.work(bg, graph, First::Seeds(*slot, chunk), cancel)) as Job<'_>)
                .collect();
            for part in crate::par::run_all(threads, jobs) {
                let Some(part) = part? else { return Ok(None) };
                groups.merge(self, part, &mut values)?;
                if values.refused || over(&groups) {
                    return Ok(None);
                }
            }
        } else if let Some(graph) = self.graph {
            let first = self.required[0];
            let id = |a: At| match a {
                At::Id(id) => Some(id),
                At::Slot(_) => None,
            };
            let mut scan = bg.quad_ids_raw(graph, id(first[0]), id(first[1]), id(first[2]));
            let threads = crate::par::threads(0);
            loop {
                cancelled(cancel)?;
                let batch: Vec<[u64; 3]> = scan.by_ref().take(BATCH).map(|q| [q.subject, q.predicate, q.object]).collect();
                if batch.is_empty() {
                    break;
                }
                let size = batch.len().div_ceil(threads).max(CHUNK);
                type Job<'j> = Box<dyn FnOnce() -> crate::Result<Option<Groups>> + Send + 'j>;
                let jobs: Vec<Job<'_>> =
                    batch.chunks(size).map(|chunk| Box::new(move || self.work(bg, graph, First::Rows(chunk), cancel)) as Job<'_>).collect();
                for part in crate::par::run_all(threads, jobs) {
                    let Some(part) = part? else { return Ok(None) };
                    groups.merge(self, part, &mut values)?;
                    if values.refused || over(&groups) {
                        return Ok(None);
                    }
                }
                if batch.len() < BATCH {
                    break;
                }
            }
        }
        // Aggregates with no key are one group, of no row when there is none.
        if self.keys.is_empty() && groups.map.is_empty() {
            groups.map.insert(Box::from([]), Tally::fresh(self, true));
        }
        Ok(Some(groups))
    }

    /// The groups of the rows that begin at `first`, in order; `None` when
    /// the evaluator must answer after all.
    fn work(&self, bg: &BeakGraph, graph: u64, first: First<'_>, cancel: Option<&super::Cancellation>) -> crate::Result<Option<Groups>> {
        let mut groups = Groups::new(self, false);
        let mut values = Values::new(bg);
        let mut memo: Vec<HashMap<u64, bool, FastBuild>> = vec![HashMap::default(); self.tests.len()];
        let mut row = vec![None; self.slots];
        let mut join = Join { plan: self, bg, graph, memo: &mut memo, cancel, steps: 0, refused: false };
        let mut key: Vec<Option<u64>> = Vec::with_capacity(self.keys.len());
        // Set once an aggregate meets what it cannot put together: the rows are no longer needed.
        let refused = std::cell::Cell::new(false);
        // A row to its group, if its group is one kept.
        let mut emit = |row: &Row| -> crate::Result<()> {
            if refused.get() {
                return Ok(());
            }
            if let Some(allowed) = &self.allowed {
                key.clear();
                key.extend(self.keys.iter().map(|&s| row[s]));
                if !allowed.contains(key.as_slice()) {
                    return Ok(());
                }
            }
            groups.add(self, row, &mut values)?;
            refused.set(values.refused);
            Ok(())
        };
        let count = match first {
            First::Rows(rows) => rows.len(),
            First::Seeds(_, ids) => ids.len(),
        };
        for n in 0..count {
            if n.is_multiple_of(4096) {
                cancelled(cancel)?;
                if join.refused || refused.get() {
                    return Ok(None);
                }
            }
            match first {
                First::Rows(rows) => {
                    let mut bound = Vec::new();
                    if join.bind(&self.required[0], rows[n], &mut row, &mut bound)? {
                        join.required(1, &mut row, &mut emit)?;
                    }
                    for s in bound {
                        row[s] = None;
                    }
                }
                First::Seeds(slot, ids) => {
                    row[slot] = Some(ids[n]);
                    if join.passes(slot, ids[n])? {
                        join.required(0, &mut row, &mut emit)?;
                    }
                    row[slot] = None;
                }
            }
        }
        Ok((!join.refused && !refused.get()).then_some(groups))
    }
}

/// Where a worker's rows begin: rows of the first pattern, or values of a slot.
#[derive(Clone, Copy)]
enum First<'a> {
    Rows(&'a [[u64; 3]]),
    Seeds(usize, &'a [u64]),
}

/// An error when the query was cancelled: a stop between rows, as the evaluator stops.
fn cancelled(cancel: Option<&super::Cancellation>) -> crate::Result<()> {
    if cancel.is_some_and(|c| c.is_cancelled() || c.check()) {
        return Err(crate::Error::Query("the query was cancelled".into()));
    }
    Ok(())
}

/// The join of one thread: its plan, store, graph, and the filters' verdicts so far.
struct Join<'p> {
    plan: &'p Plan,
    bg: &'p BeakGraph,
    graph: u64,
    memo: &'p mut Vec<HashMap<u64, bool, FastBuild>>,
    cancel: Option<&'p super::Cancellation>,
    /// The rows looked at, which a cancelled query stops between.
    steps: u64,
    /// Set when a filter meets a value it does not judge as the evaluator
    /// would: the evaluator answers the query.
    refused: bool,
}

type Row = Vec<Option<u64>>;

/// A group as the evaluator is given it: its keys' and its aggregates' values, `None` unbound.
pub(super) type GroupRow = Rc<[Option<Node>]>;

impl Join<'_> {
    /// Binds the unbound slots of `t` to `ids`; false when a bound slot, or a
    /// slot met twice, holds another id, or a filter rejects a value. The slots
    /// bound are pushed on `bound`, to be unbound by the caller.
    fn bind(&mut self, t: &[At; 3], ids: [u64; 3], row: &mut Row, bound: &mut Vec<usize>) -> crate::Result<bool> {
        for (a, id) in t.iter().zip(ids) {
            match *a {
                At::Id(c) => {
                    if c != id {
                        return Ok(false);
                    }
                }
                At::Slot(s) => match row[s] {
                    Some(v) if v != id => return Ok(false),
                    Some(_) => {}
                    None => {
                        row[s] = Some(id);
                        bound.push(s);
                        if !self.passes(s, id)? {
                            return Ok(false);
                        }
                    }
                },
            }
        }
        Ok(true)
    }

    /// Whether the filters on slot `s` keep the value `id`.
    fn passes(&mut self, s: usize, id: u64) -> crate::Result<bool> {
        for (i, test) in self.plan.tests.iter().enumerate() {
            if test.slot != s {
                continue;
            }
            let verdict = match self.memo[i].get(&id) {
                Some(v) => *v,
                None => match holds(self.bg, test, id)? {
                    Some(v) => {
                        self.memo[i].insert(id, v);
                        v
                    }
                    None => {
                        self.refused = true;
                        false
                    }
                },
            };
            if !verdict {
                return Ok(false);
            }
        }
        Ok(true)
    }

    /// The rows of the required patterns from `k` on, each given to `emit` past the OPTIONALs.
    fn required(&mut self, k: usize, row: &mut Row, emit: &mut dyn FnMut(&Row) -> crate::Result<()>) -> crate::Result<()> {
        if k == self.plan.required.len() {
            return self.optionals(0, row, emit);
        }
        let t = self.plan.required[k];
        self.lookup(&t, row, &mut |join, row| join.required(k + 1, row, emit))
    }

    /// The rows of OPTIONAL blocks `i` and on: each block's matches, or the row as it is when there are none.
    fn optionals(&mut self, i: usize, row: &mut Row, emit: &mut dyn FnMut(&Row) -> crate::Result<()>) -> crate::Result<()> {
        if i == self.plan.optional.len() {
            return emit(row);
        }
        let mut any = false;
        self.block(i, 0, row, &mut |join, row| {
            any = true;
            join.optionals(i + 1, row, emit)
        })?;
        if !any {
            self.optionals(i + 1, row, emit)?;
        }
        Ok(())
    }

    /// The matches of OPTIONAL block `i` from its pattern `k` on.
    fn block(
        &mut self,
        i: usize,
        k: usize,
        row: &mut Row,
        each: &mut dyn FnMut(&mut Self, &mut Row) -> crate::Result<()>,
    ) -> crate::Result<()> {
        let patterns = &self.plan.optional[i];
        if k == patterns.len() {
            return each(self, row);
        }
        let t = patterns[k];
        self.lookup(&t, row, &mut |join, row| join.block(i, k + 1, row, each))
    }

    /// Each row of `t` with what `row` binds, `row` extended by it.
    fn lookup(&mut self, t: &[At; 3], row: &mut Row, each: &mut dyn FnMut(&mut Self, &mut Row) -> crate::Result<()>) -> crate::Result<()> {
        let value = |a: At| match a {
            At::Id(id) => Some(id),
            At::Slot(s) => row[s],
        };
        let (s, p, o) = (value(t[0]), value(t[1]), value(t[2]));
        let bg = self.bg;
        for q in bg.quad_ids_raw(self.graph, s, p, o) {
            self.steps += 1;
            if self.steps.is_multiple_of(65_536) {
                cancelled(self.cancel)?;
            }
            let ids = [q.subject, q.predicate, q.object];
            let mut bound = Vec::new();
            if self.bind(t, ids, row, &mut bound)? {
                each(self, row)?;
            }
            for slot in bound {
                row[slot] = None;
            }
        }
        Ok(())
    }
}

/// Whether the stored term with object id `id` passes `test`, as the
/// evaluator decides it; `None` when it is not known to decide so.
fn holds(bg: &BeakGraph, test: &Test, id: u64) -> crate::Result<Option<bool>> {
    let (op, constant) = match &test.check {
        Check::Compare { op, constant } => (*op, constant),
        Check::Starts(prefix) => {
            return Ok(str_of(bg, id)?.map(|text| text.starts_with(prefix.as_str())));
        }
    };
    let term = bg.dictionary().term_raw(crate::dict::IdSpace::Object, id)?;
    let ox = match term.to_oxrdf() {
        Ok(t) => t,
        Err(_) => return Ok(Some(false)),
    };
    let value = match ExpressionTerm::from(ox) {
        // As the dataset gives it: a decimal past spareval's 18 digits after the point, rounded to them.
        ExpressionTerm::OtherTypedLiteral { value, datatype } if datatype.as_str() == XSD_DECIMAL => {
            match super::numeric::Decimal::parse(&value).and_then(|d| d.rounded(18).canonical().parse::<Decimal>().ok()) {
                Some(d) => ExpressionTerm::DecimalLiteral(d),
                None => return Ok(Some(false)),
            }
        }
        other => other,
    };
    let Some(order) = compare_numbers(&value, constant) else { return Ok(Some(false)) };
    Ok(Some(match op {
        Op::Lt => order == Ordering::Less,
        Op::Le => order != Ordering::Greater,
        Op::Gt => order == Ordering::Greater,
        Op::Ge => order != Ordering::Less,
    }))
}

/// `STR` of the stored term with object id `id`, as the query's rewrite of
/// it reads it ([`super::EXACT_STR`]): an IRI's own, resolved against the
/// base, a literal's lexical form as stored. `None` for what is left to the
/// evaluator: a blank node, whose string is the label it is given out with,
/// a sequence, a triple term.
fn str_of(bg: &BeakGraph, id: u64) -> crate::Result<Option<String>> {
    let term = bg.to_absolute(bg.dictionary().term_raw(crate::dict::IdSpace::Object, id)?);
    if matches!(term, crate::Term::Sequence(_)) {
        return Ok(None);
    }
    let Ok(ox) = term.to_oxrdf_with(crate::interop::Mode::AsJena) else { return Ok(None) };
    Ok(match ox {
        oxrdf::Term::NamedNode(n) => Some(n.into_string()),
        oxrdf::Term::Literal(l) => Some(l.destruct().0),
        _ => None,
    })
}

/// `spareval`'s comparison of two numbers (`partial_cmp_literals`), in the
/// type the two make; `None` when either is no number, or one is NaN.
fn compare_numbers(a: &ExpressionTerm, b: &ExpressionTerm) -> Option<Ordering> {
    use ExpressionTerm::{DecimalLiteral as Dec, DoubleLiteral as Dbl, FloatLiteral as Flt, IntegerLiteral as Int};
    match (a, b) {
        (Flt(a), Flt(b)) => a.partial_cmp(b),
        (Flt(a), Dbl(b)) => Double::from(*a).partial_cmp(b),
        (Flt(a), Int(b)) => a.partial_cmp(&Float::from(*b)),
        (Flt(a), Dec(b)) => a.partial_cmp(&Float::from(*b)),
        (Dbl(a), Flt(b)) => a.partial_cmp(&Double::from(*b)),
        (Dbl(a), Dbl(b)) => a.partial_cmp(b),
        (Dbl(a), Int(b)) => a.partial_cmp(&Double::from(*b)),
        (Dbl(a), Dec(b)) => a.partial_cmp(&Double::from(*b)),
        (Int(a), Flt(b)) => Float::from(*a).partial_cmp(b),
        (Int(a), Dbl(b)) => Double::from(*a).partial_cmp(b),
        (Int(a), Int(b)) => a.partial_cmp(b),
        (Int(a), Dec(b)) => Decimal::from(*a).partial_cmp(b),
        (Dec(a), Flt(b)) => Float::from(*a).partial_cmp(b),
        (Dec(a), Dbl(b)) => Double::from(*a).partial_cmp(b),
        (Dec(a), Int(b)) => a.partial_cmp(&Decimal::from(*b)),
        (Dec(a), Dec(b)) => a.partial_cmp(b),
        _ => None,
    }
}

/// What one aggregate of one group has so far.
#[derive(Clone)]
enum Tally {
    /// `COUNT(*)`, `COUNT(?v)`
    Count(u64),
    /// `COUNT(DISTINCT ?v)`: the values.
    Distinct(HashSet<u64, FastBuild>),
    /// `SUM` or `AVG` in a worker: the exact values met before the first float
    /// or double, added (the order of exact additions does not matter); the
    /// values from that one on, in order, to be added one after another; the
    /// first value; whether a value was missing or no number.
    Sum { error: bool, exact: Option<Number>, exact_count: u64, first: Option<u64>, then: Vec<u64> },
    /// `SUM` or `AVG` put together: the total, the values added, the first.
    Total { error: bool, total: Option<Number>, count: u64, first: Option<u64> },
    /// `MIN` or `MAX`: the value chosen so far; whether a value was missing.
    Pick { error: bool, best: Option<u64> },
    /// `GROUP_CONCAT` in a worker: the values in the order of the rows, each
    /// once if `DISTINCT` (`seen`); whether a value was missing.
    Concat { error: bool, ids: Vec<u64>, seen: HashSet<u64, FastBuild> },
    /// `GROUP_CONCAT` put together: the text so far, the strings or the terms in
    /// it if `DISTINCT`; whether a value was missing.
    Joined { error: bool, text: String, seen: HashSet<Arc<str>, FastBuild>, terms: HashSet<u64, FastBuild>, empty: bool },
}

impl Tally {
    /// A group's tallies before its first row: a worker's (`global` false) or the whole's.
    fn fresh(plan: &Plan, global: bool) -> Vec<Tally> {
        plan.aggs
            .iter()
            .map(|agg| match agg {
                Agg::Rows | Agg::Bound(_) => Tally::Count(0),
                Agg::Distinct(_) => Tally::Distinct(HashSet::default()),
                Agg::Sum(_) | Agg::Avg(_) if global => Tally::Total { error: false, total: None, count: 0, first: None },
                Agg::Sum(_) | Agg::Avg(_) => Tally::Sum { error: false, exact: None, exact_count: 0, first: None, then: Vec::new() },
                Agg::Min(_) | Agg::Max(_) | Agg::Sample(_) => Tally::Pick { error: false, best: None },
                Agg::Concat { .. } if global => {
                    Tally::Joined { error: false, text: String::new(), seen: HashSet::default(), terms: HashSet::default(), empty: true }
                }
                Agg::Concat { .. } => Tally::Concat { error: false, ids: Vec::new(), seen: HashSet::default() },
            })
            .collect()
    }
}

/// The values aggregates read, made once each: a number as `SUM` and `AVG`
/// read it, a term and its key in Jena's order as `MIN` and `MAX` compare it.
struct Values<'b> {
    bg: &'b BeakGraph,
    numbers: HashMap<u64, Option<Number>, FastBuild>,
    terms: HashMap<u64, Rc<(Key, oxrdf::Term, Kind)>, FastBuild>,
    /// `STR` of a value, for `GROUP_CONCAT`: `None` for one left to the evaluator.
    strings: HashMap<u64, Option<Arc<str>>, FastBuild>,
    /// Set when an aggregate meets what it cannot put together exactly: the
    /// evaluator answers the query, as before.
    refused: bool,
}

impl<'b> Values<'b> {
    fn new(bg: &'b BeakGraph) -> Self {
        Values { bg, numbers: HashMap::default(), terms: HashMap::default(), strings: HashMap::default(), refused: false }
    }

    /// The number the value `id` is to `SUM` and `AVG`: the stored term made
    /// the expression term the dataset gives the evaluator, and that term the
    /// one the accumulator is given; `None` for no number.
    fn number(&mut self, id: u64) -> crate::Result<Option<Number>> {
        if let Some(n) = self.numbers.get(&id) {
            return Ok(n.clone());
        }
        let n = match expression_term(self.bg, id)? {
            Some(e) => Number::of(&oxrdf::Term::from(e)),
            None => None,
        };
        self.numbers.insert(id, n.clone());
        Ok(n)
    }

    /// `STR` of the value `id`, as `GROUP_CONCAT` is given it ([`str_of`]);
    /// `None`, and the query left to the evaluator, for what it is not.
    fn string(&mut self, id: u64) -> crate::Result<Option<Arc<str>>> {
        if let Some(s) = self.strings.get(&id) {
            return Ok(s.clone());
        }
        let s = str_of(self.bg, id)?.map(Arc::from);
        self.refused |= s.is_none();
        self.strings.insert(id, s.clone());
        Ok(s)
    }

    /// The term `MIN` and `MAX` compare, as the dataset gives it, its key and its kind.
    fn term(&mut self, id: u64) -> crate::Result<Rc<(Key, oxrdf::Term, Kind)>> {
        if let Some(t) = self.terms.get(&id) {
            return Ok(Rc::clone(t));
        }
        let term = self.bg.to_absolute(self.bg.dictionary().term_raw(crate::dict::IdSpace::Object, id)?);
        let ox = super::seq::spelled(&term)?;
        let kind = match &ox {
            oxrdf::Term::Literal(l) if is_temporal(l.datatype().as_str()) => Kind::of(l),
            _ => Some(Kind::Other),
        };
        // Jena's order of times, durations and the `g` types is not transitive, nor that of
        // dates with a timezone and dates without: which of two is kept may depend on the order
        // of the rows, which is the evaluator's.
        let Some(kind) = kind.filter(|_| !matches!(term, crate::Term::Sequence(_))) else {
            self.refused = true;
            return Ok(Rc::new((Key::of(&ox), ox, Kind::Other)));
        };
        let t = Rc::new((Key::of(&ox), ox, kind));
        self.terms.insert(id, Rc::clone(&t));
        Ok(t)
    }

    /// The value of `candidate` against `best` for `MIN` (`least`) or `MAX`:
    /// whether it is chosen instead, as `AccMin` and `AccMax` choose.
    fn better(&mut self, best: u64, candidate: u64, least: bool) -> crate::Result<bool> {
        if best == candidate {
            return Ok(false);
        }
        let (b, c) = (self.term(best)?, self.term(candidate)?);
        // A date with a timezone and one without, or so two date-times: an order that may not be
        // transitive. Values of two value spaces Jena orders by their spaces, a date-time before
        // a date (`ValueSpace`): so the kept value is of the first space among a group's, and two
        // kinds of it - the only order that may not be transitive and matter - meet somewhere.
        if b.2 != c.2 && b.2.space() == c.2.space() {
            self.refused = true;
        }
        let order = b.0.compare(&b.1, &c.0, &c.1);
        if order == Ordering::Equal {
            // Two terms equal in the order: the one kept would be the first in the rows' order.
            self.refused = true;
        }
        Ok(if least { order == Ordering::Greater } else { order == Ordering::Less })
    }
}

/// What `MIN` and `MAX` compare a value as: a date or a date and time, with
/// a timezone or without (`xsd:dateTimeStamp` is an `xsd:dateTime` with
/// one), or anything else. Jena orders the values of one kind by their place
/// on the time line, a total order; a date with a timezone and one without
/// may be neither less, nor equal, nor greater.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Kind {
    Date { zoned: bool },
    DateTime { zoned: bool },
    Other,
}

impl Kind {
    /// Its value space: dates, date-times, the rest.
    fn space(self) -> u8 {
        match self {
            Kind::Date { .. } => 0,
            Kind::DateTime { .. } => 1,
            Kind::Other => 2,
        }
    }

    /// The kind of the temporal literal `l`; `None` for a time, a duration, a
    /// `g` type, or a lexical form that is not one.
    fn of(l: &oxrdf::Literal) -> Option<Kind> {
        let local = l.datatype().as_str().strip_prefix("http://www.w3.org/2001/XMLSchema#")?;
        match local {
            "date" => l.value().parse::<oxsdatatypes::Date>().ok().map(|d| Kind::Date { zoned: d.timezone_offset().is_some() }),
            "dateTime" | "dateTimeStamp" => {
                l.value().parse::<oxsdatatypes::DateTime>().ok().map(|d| Kind::DateTime { zoned: d.timezone_offset().is_some() })
            }
            _ => None,
        }
    }
}

/// Whether `datatype` is one of the XSD dates, times and durations.
fn is_temporal(datatype: &str) -> bool {
    datatype.strip_prefix("http://www.w3.org/2001/XMLSchema#").is_some_and(|local| {
        matches!(
            local,
            "date"
                | "dateTime"
                | "dateTimeStamp"
                | "time"
                | "gYear"
                | "gYearMonth"
                | "gMonth"
                | "gMonthDay"
                | "gDay"
                | "duration"
                | "dayTimeDuration"
                | "yearMonthDuration"
        )
    })
}

/// The expression term the dataset gives the evaluator for the stored term
/// `id`: a decimal past 18 digits after the point rounded to them.
fn expression_term(bg: &BeakGraph, id: u64) -> crate::Result<Option<ExpressionTerm>> {
    let term = bg.dictionary().term_raw(crate::dict::IdSpace::Object, id)?;
    let Ok(ox) = term.to_oxrdf() else { return Ok(None) };
    Ok(Some(super::numeric::read(ox)))
}

/// Groups by their keys' ids, in the order they were found.
struct Groups {
    map: IndexMap<Box<[Option<u64>]>, Vec<Tally>, FastBuild>,
    fresh: Vec<Tally>,
    key: Vec<Option<u64>>,
}

impl Groups {
    fn new(plan: &Plan, global: bool) -> Self {
        Groups { map: IndexMap::default(), fresh: Tally::fresh(plan, global), key: Vec::with_capacity(plan.keys.len()) }
    }

    /// A row of the join, to its group.
    fn add(&mut self, plan: &Plan, row: &Row, values: &mut Values<'_>) -> crate::Result<()> {
        self.key.clear();
        self.key.extend(plan.keys.iter().map(|&s| row[s]));
        let i = match self.map.get_index_of(self.key.as_slice()) {
            Some(i) => i,
            None => self.map.insert_full(self.key.as_slice().into(), self.fresh.clone()).0,
        };
        let tallies = &mut self.map[i];
        for (agg, tally) in plan.aggs.iter().zip(tallies.iter_mut()) {
            match (*agg, tally) {
                (Agg::Rows, Tally::Count(n)) => *n += 1,
                (Agg::Bound(s), Tally::Count(n)) => *n += u64::from(row[s].is_some()),
                (Agg::Distinct(s), Tally::Distinct(set)) => {
                    if let Some(id) = row[s] {
                        set.insert(id);
                    }
                }
                (Agg::Sum(s) | Agg::Avg(s), Tally::Sum { error, exact, exact_count, first, then }) => {
                    if *error {
                        continue;
                    }
                    // A value missing, or no number, fails the aggregate, as it fails the evaluator's.
                    let Some(id) = row[s] else {
                        *error = true;
                        continue;
                    };
                    let Some(n) = values.number(id)? else {
                        *error = true;
                        continue;
                    };
                    first.get_or_insert(id);
                    if then.is_empty() && n.is_exact() {
                        *exact = Some(match exact.take() {
                            None => n,
                            Some(total) => super::numeric::add(n, total),
                        });
                        *exact_count += 1;
                    } else {
                        then.push(id);
                    }
                }
                (Agg::Min(s) | Agg::Max(s), Tally::Pick { error, best }) => {
                    if *error {
                        continue;
                    }
                    let Some(id) = row[s] else {
                        *error = true;
                        continue;
                    };
                    let least = matches!(agg, Agg::Min(_));
                    *best = Some(match *best {
                        None => {
                            values.term(id)?;
                            id
                        }
                        Some(b) if values.better(b, id, least)? => id,
                        Some(b) => b,
                    });
                }
                (Agg::Sample(s), Tally::Pick { best, .. }) => {
                    if best.is_none()
                        && let Some(id) = row[s]
                    {
                        values.term(id)?;
                        *best = Some(id);
                    }
                }
                (Agg::Concat { slot, distinct, .. }, Tally::Concat { error, ids, seen }) => {
                    if *error {
                        continue;
                    }
                    // A value missing fails `STR`, and so the aggregate.
                    let Some(id) = row[slot] else {
                        *error = true;
                        continue;
                    };
                    if distinct == Once::Not || seen.insert(id) {
                        ids.push(id);
                    }
                }
                _ => unreachable!("a tally of its aggregate's kind"),
            }
        }
        Ok(())
    }

    /// The groups a worker found in the rows after these, put together with
    /// them: new keys after the old, counts added, sets put together, totals
    /// added as the rows would have added them, the chosen chosen between.
    fn merge(&mut self, plan: &Plan, part: Groups, values: &mut Values<'_>) -> crate::Result<()> {
        for (key, tallies) in part.map {
            let i = match self.map.get_index_of(&key) {
                Some(i) => i,
                None => self.map.insert_full(key, self.fresh.clone()).0,
            };
            for ((agg, into), from) in plan.aggs.iter().zip(self.map[i].iter_mut()).zip(tallies) {
                match (into, from) {
                    (Tally::Count(a), Tally::Count(b)) => *a += b,
                    (Tally::Distinct(a), Tally::Distinct(b)) => {
                        if a.len() < b.len() {
                            let small = std::mem::replace(a, b);
                            a.extend(small);
                        } else {
                            a.extend(b);
                        }
                    }
                    (Tally::Total { error, total, count, first }, Tally::Sum { error: e, exact, exact_count, first: f, then }) => {
                        if *error || e {
                            *error = true;
                            continue;
                        }
                        if first.is_none() {
                            *first = f;
                        }
                        if let Some(sum) = exact {
                            match total.take() {
                                None => *total = Some(sum),
                                Some(t) if t.is_exact() => *total = Some(super::numeric::add(sum, t)),
                                // After a float or a double, exact values are added one by one;
                                // a worker's were added together.
                                Some(t) if exact_count == 1 => *total = Some(super::numeric::add(sum, t)),
                                Some(_) => {
                                    values.refused = true;
                                    return Ok(());
                                }
                            }
                            *count += exact_count;
                        }
                        for id in then {
                            let n = values.number(id)?.expect("a number, as the worker read it");
                            *total = Some(match total.take() {
                                None => n,
                                Some(t) => super::numeric::add(n, t),
                            });
                            *count += 1;
                        }
                    }
                    (Tally::Pick { error, best }, Tally::Pick { error: e, best: b }) => {
                        if *error || e {
                            *error = true;
                            continue;
                        }
                        let least = matches!(agg, Agg::Min(_));
                        *best = match (*best, b) {
                            (None, b) => b,
                            (a, None) => a,
                            // The first, from the rows before.
                            (a, Some(_)) if matches!(agg, Agg::Sample(_)) => a,
                            (Some(a), Some(b)) if values.better(a, b, least)? => Some(b),
                            (a, Some(_)) => a,
                        };
                    }
                    (Tally::Joined { error, text, seen, terms, empty }, Tally::Concat { error: e, ids, .. }) => {
                        if *error || e {
                            *error = true;
                            continue;
                        }
                        let Agg::Concat { distinct, sep, .. } = *agg else { unreachable!("a concat's tally") };
                        for id in ids {
                            if distinct == Once::Terms && !terms.insert(id) {
                                continue;
                            }
                            let Some(string) = values.string(id)? else { return Ok(()) };
                            // Distinct strings, as the evaluator's `DISTINCT` compares `STR`'s values.
                            if distinct == Once::Strings && !seen.insert(Arc::clone(&string)) {
                                continue;
                            }
                            if !*empty {
                                text.push_str(&plan.separators[sep]);
                            }
                            *empty = false;
                            text.push_str(&string);
                        }
                    }
                    _ => unreachable!("a tally of its aggregate's kind"),
                }
            }
        }
        Ok(())
    }
}
