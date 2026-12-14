//! Grouped counts over joins, on ids, in workers: the counting half of the
//! reference's `GroupOnIds`.
//!
//! A `GROUP BY` of plain variables (or none) whose aggregates are all counts,
//! `COUNT(*)`, `COUNT(?v)` and `COUNT(DISTINCT ?v)`, over a block of triple
//! patterns in the active graph, with `OPTIONAL` blocks of triple patterns
//! after them and filters that compare a variable of the block with a number
//! (`?v > 5`, `?v <= 2.5e0`, ... and their conjunctions), is answered here
//! rather than by the evaluator: the rows are read as the ids they are stored
//! as, joined by index lookups, filtered, and counted, and the groups found are
//! handed to the evaluator as one reserved pattern whose rows are the groups,
//! so that `HAVING`, `ORDER BY` and what is around the group run as before.
//!
//! - **The group** is found by the ids of the key variables; **the counts**
//!   are of rows, of rows where a variable is bound, and of a variable's
//!   distinct ids. No term is made but a filter's values, once each.
//! - **A filter** compares as the evaluator compares: the stored term made the
//!   expression term the dataset gives it (a decimal past 18 digits after the
//!   point rounded to 18), and the numbers compared in the type the two make,
//!   by `oxsdatatypes` as `spareval` does; anything not a number fails it.
//! - **Workers.** The rows of the first pattern are read in batches, each
//!   divided among the threads, every thread joining and counting its part
//!   with groups of its own; the parts are put together in the order of the
//!   rows, so that the groups come in the order one thread finds them, on any
//!   number of threads.
//!
//! The counts are a function of the set of rows, so this answers what the
//! evaluator answers. A sum, an average, a minimum or a maximum, a key that
//! is an expression, a `GRAPH`, a merged default graph, a pattern after an
//! `OPTIONAL`, a filter over what an `OPTIONAL` binds, a variable both
//! predicate and subject or object: the evaluator's, as before.

use std::cmp::Ordering;
use std::collections::{HashMap, HashSet};
use std::hash::BuildHasherDefault;
use std::rc::Rc;

use indexmap::IndexMap;
use oxrdf::{Literal, Variable};
use oxsdatatypes::{Decimal, Double, Float};
use spareval::ExpressionTerm;
use spargebra::algebra::{AggregateExpression, AggregateFunction, Expression, GraphPattern};
use spargebra::term::{NamedNodePattern, TermPattern, TriplePattern};

use super::XSD_DECIMAL;
use super::{Dataset, Node, node_of};
use crate::BeakGraph;
use crate::par::FastHasher;

type FastBuild = BuildHasherDefault<FastHasher>;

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

/// `?v op c`: the variable's slot, and the constant as the evaluator holds it.
#[derive(Clone)]
struct Test {
    slot: usize,
    op: Op,
    constant: ExpressionTerm,
}

/// A count.
#[derive(Clone, Copy, Debug)]
enum Count {
    /// `COUNT(*)`
    Rows,
    /// `COUNT(?v)`: the rows that bind the slot.
    Bound(usize),
    /// `COUNT(DISTINCT ?v)`
    Distinct(usize),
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
    counts: Vec<Count>,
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
    fn of(&mut self, pattern: &GraphPattern) -> bool {
        match pattern {
            GraphPattern::Bgp { patterns } => {
                // A pattern after an OPTIONAL is joined with its rows, not before them.
                if !self.optional.is_empty() {
                    return false;
                }
                self.required.extend(patterns.iter().cloned());
                true
            }
            GraphPattern::Join { left, right } => self.of(left) && self.of(right),
            GraphPattern::LeftJoin { left, right, expression: None } => {
                if !self.of(left) {
                    return false;
                }
                match right.as_ref() {
                    GraphPattern::Bgp { patterns } if !patterns.is_empty() => {
                        self.optional.push(patterns.clone());
                        true
                    }
                    _ => false,
                }
            }
            GraphPattern::Filter { expr, inner } => {
                if !self.of(inner) {
                    return false;
                }
                self.filters.push(expr.clone());
                true
            }
            _ => false,
        }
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
    let mut block = Block::default();
    if !block.of(inner) || block.required.is_empty() {
        return Ok(None);
    }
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
        if !conjunction(f, &mut |v, op, constant| {
            if !required_names.contains(v.as_str()) {
                return false;
            }
            let slot = slots.names[v.as_str()];
            if slots.predicate[slot] {
                return false;
            }
            tests.push(Test { slot, op, constant });
            true
        }) {
            return Ok(None);
        }
    }
    let keys: Vec<usize> = keys.iter().map(|k| slots.slot(k.as_str())).collect();
    let mut counts = Vec::new();
    for (_, aggregate) in aggregates {
        counts.push(match aggregate {
            AggregateExpression::CountSolutions { distinct: false } => Count::Rows,
            AggregateExpression::FunctionCall { name: AggregateFunction::Count, expr: Expression::Variable(v), distinct } => {
                let s = slots.slot(v.as_str());
                if *distinct { Count::Distinct(s) } else { Count::Bound(s) }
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
        counts,
    };
    if let Some(g) = plan.graph {
        plan.order(dataset.bg, g);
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

/// Calls `each` with each comparison of a variable and a number in the
/// conjunction `e`; false when `e` is something else, or `each` refused one.
fn conjunction(e: &Expression, each: &mut dyn FnMut(&Variable, Op, ExpressionTerm) -> bool) -> bool {
    let compare = |a: &Expression, b: &Expression, op: Op, flipped: Op| -> Option<(Variable, Op, ExpressionTerm)> {
        match (a, b) {
            (Expression::Variable(v), c) => Some((v.clone(), op, number(c)?)),
            (c, Expression::Variable(v)) => Some((v.clone(), flipped, number(c)?)),
            _ => None,
        }
    };
    let found = match e {
        Expression::And(a, b) => return conjunction(a, each) && conjunction(b, each),
        Expression::Less(a, b) => compare(a, b, Op::Lt, Op::Gt),
        Expression::LessOrEqual(a, b) => compare(a, b, Op::Le, Op::Ge),
        Expression::Greater(a, b) => compare(a, b, Op::Gt, Op::Lt),
        Expression::GreaterOrEqual(a, b) => compare(a, b, Op::Ge, Op::Le),
        _ => None,
    };
    match found {
        Some((v, op, c)) => each(&v, op, c),
        None => false,
    }
}

impl Plan {
    /// Orders the patterns to join: first the one of fewest rows, then each
    /// time one that shares a bound variable - its subject bound before its
    /// object, and fewer rows before more - and only then one that shares none.
    fn order(&mut self, bg: &BeakGraph, graph: u64) {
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
        sort(&mut self.required, &mut bound);
        for block in &mut self.optional {
            let mut within = bound.clone();
            sort(block, &mut within);
        }
    }

    /// The groups, each its keys' and its counts' values, in the order a
    /// thread reading the rows in order finds them.
    pub(super) fn rows(&self, dataset: &Dataset<'_>, cancel: Option<&super::Cancellation>) -> crate::Result<Vec<Rc<[Option<Node>]>>> {
        let bg = dataset.bg;
        let groups = crate::remote::caught(|| self.groups(bg, cancel))?;
        let mut numbers: HashMap<u64, Node> = HashMap::new();
        let mut number = |n: u64| -> crate::Result<Node> {
            if let Some(node) = numbers.get(&n) {
                return Ok(node.clone());
            }
            let node = node_of(bg, Literal::from(i64::try_from(n).unwrap_or(i64::MAX)).into())?;
            numbers.insert(n, node.clone());
            Ok(node)
        };
        let mut rows = Vec::with_capacity(groups.map.len());
        for (key, tallies) in groups.map {
            let mut values = Vec::with_capacity(key.len() + self.counts.len());
            for (i, id) in key.iter().enumerate() {
                values.push(match id {
                    None => None,
                    Some(id) if self.predicate_slot[self.keys[i]] => Some(dataset.predicate_node(*id)?),
                    Some(id) => Some(Node::Object(*id)),
                });
            }
            for (i, count) in self.counts.iter().enumerate() {
                let n = match count {
                    Count::Distinct(_) => tallies.distinct[i].len() as u64,
                    _ => tallies.counts[i],
                };
                values.push(Some(number(n)?));
            }
            rows.push(values.into());
        }
        Ok(rows)
    }

    /// The groups the rows make: the first pattern's rows read in batches,
    /// each divided among the threads, their groups put together in order.
    fn groups(&self, bg: &BeakGraph, cancel: Option<&super::Cancellation>) -> crate::Result<Groups> {
        let mut groups = Groups::new(self);
        if let Some(graph) = self.graph {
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
                type Job<'j> = Box<dyn FnOnce() -> crate::Result<Groups> + Send + 'j>;
                let jobs: Vec<Job<'_>> =
                    batch.chunks(size).map(|chunk| Box::new(move || self.work(bg, graph, chunk, cancel)) as Job<'_>).collect();
                for part in crate::par::run_all(threads, jobs) {
                    groups.merge(part?);
                }
                if batch.len() < BATCH {
                    break;
                }
            }
        }
        // Counts with no key are one group, of zero rows when there is none.
        if self.keys.is_empty() && groups.map.is_empty() {
            groups.map.insert(Box::from([]), Tallies::new(self));
        }
        Ok(groups)
    }

    /// The groups of the rows that begin with `first`, in order.
    fn work(&self, bg: &BeakGraph, graph: u64, first: &[[u64; 3]], cancel: Option<&super::Cancellation>) -> crate::Result<Groups> {
        let mut groups = Groups::new(self);
        let mut memo: Vec<HashMap<u64, bool, FastBuild>> = vec![HashMap::default(); self.tests.len()];
        let mut row = vec![None; self.slots];
        let mut join = Join { plan: self, bg, graph, memo: &mut memo, cancel, steps: 0 };
        for (n, ids) in first.iter().enumerate() {
            if n.is_multiple_of(4096) {
                cancelled(cancel)?;
            }
            let mut bound = Vec::new();
            if join.bind(&self.required[0], *ids, &mut row, &mut bound)? {
                join.required(1, &mut row, &mut |row| {
                    groups.add(self, row);
                })?;
            }
            for s in bound {
                row[s] = None;
            }
        }
        Ok(groups)
    }
}

/// An error when the query was cancelled: a stop between rows, as the evaluator stops.
fn cancelled(cancel: Option<&super::Cancellation>) -> crate::Result<()> {
    if cancel.is_some_and(super::Cancellation::is_cancelled) {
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
}

type Row = Vec<Option<u64>>;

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
                None => {
                    let v = holds(self.bg, test, id)?;
                    self.memo[i].insert(id, v);
                    v
                }
            };
            if !verdict {
                return Ok(false);
            }
        }
        Ok(true)
    }

    /// The rows of the required patterns from `k` on, each given to `emit` past the OPTIONALs.
    fn required(&mut self, k: usize, row: &mut Row, emit: &mut dyn FnMut(&Row)) -> crate::Result<()> {
        if k == self.plan.required.len() {
            return self.optionals(0, row, emit);
        }
        let t = self.plan.required[k];
        self.lookup(&t, row, &mut |join, row| join.required(k + 1, row, emit))
    }

    /// The rows of OPTIONAL blocks `i` and on: each block's matches, or the row as it is when there are none.
    fn optionals(&mut self, i: usize, row: &mut Row, emit: &mut dyn FnMut(&Row)) -> crate::Result<()> {
        if i == self.plan.optional.len() {
            emit(row);
            return Ok(());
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

/// Whether the stored term with object id `id` passes `test`, as the evaluator decides it.
fn holds(bg: &BeakGraph, test: &Test, id: u64) -> crate::Result<bool> {
    let term = bg.dictionary().term_raw(crate::dict::IdSpace::Object, id)?;
    let ox = match term.to_oxrdf() {
        Ok(t) => t,
        Err(_) => return Ok(false),
    };
    let value = match ExpressionTerm::from(ox) {
        // As the dataset gives it: a decimal past spareval's 18 digits after the point, rounded to them.
        ExpressionTerm::OtherTypedLiteral { value, datatype } if datatype.as_str() == XSD_DECIMAL => {
            match super::numeric::Decimal::parse(&value).and_then(|d| d.rounded(18).canonical().parse::<Decimal>().ok()) {
                Some(d) => ExpressionTerm::DecimalLiteral(d),
                None => return Ok(false),
            }
        }
        other => other,
    };
    let Some(order) = compare_numbers(&value, &test.constant) else { return Ok(false) };
    Ok(match test.op {
        Op::Lt => order == Ordering::Less,
        Op::Le => order != Ordering::Greater,
        Op::Gt => order == Ordering::Greater,
        Op::Ge => order != Ordering::Less,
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

/// A group's counts: of rows and bound values, and the distinct values.
#[derive(Clone)]
struct Tallies {
    counts: Vec<u64>,
    distinct: Vec<HashSet<u64, FastBuild>>,
}

impl Tallies {
    fn new(plan: &Plan) -> Self {
        Tallies { counts: vec![0; plan.counts.len()], distinct: vec![HashSet::default(); plan.counts.len()] }
    }
}

/// Groups by their keys' ids, in the order they were found.
struct Groups {
    map: IndexMap<Box<[Option<u64>]>, Tallies, FastBuild>,
    fresh: Tallies,
    key: Vec<Option<u64>>,
}

impl Groups {
    fn new(plan: &Plan) -> Self {
        Groups { map: IndexMap::default(), fresh: Tallies::new(plan), key: Vec::with_capacity(plan.keys.len()) }
    }

    fn add(&mut self, plan: &Plan, row: &Row) {
        self.key.clear();
        self.key.extend(plan.keys.iter().map(|&s| row[s]));
        let i = match self.map.get_index_of(self.key.as_slice()) {
            Some(i) => i,
            None => self.map.insert_full(self.key.as_slice().into(), self.fresh.clone()).0,
        };
        let tallies = &mut self.map[i];
        for (i, count) in plan.counts.iter().enumerate() {
            match *count {
                Count::Rows => tallies.counts[i] += 1,
                Count::Bound(s) => tallies.counts[i] += u64::from(row[s].is_some()),
                Count::Distinct(s) => {
                    if let Some(id) = row[s] {
                        tallies.distinct[i].insert(id);
                    }
                }
            }
        }
    }

    /// The groups of the rows after these: new keys after the old, counts added, sets put together.
    fn merge(&mut self, part: Groups) {
        for (key, tallies) in part.map {
            match self.map.get_mut(&key) {
                Some(t) => {
                    for (a, b) in t.counts.iter_mut().zip(&tallies.counts) {
                        *a += b;
                    }
                    for (a, b) in t.distinct.iter_mut().zip(tallies.distinct) {
                        if a.len() < b.len() {
                            let small = std::mem::replace(a, b);
                            a.extend(small);
                        } else {
                            a.extend(b);
                        }
                    }
                }
                None => {
                    self.map.insert(key, tallies);
                }
            }
        }
    }
}
