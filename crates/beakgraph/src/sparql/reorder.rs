//! The order of a basic graph pattern's triples, as the reference orders
//! them, and its evaluation in that order by index lookups.
//!
//! A pattern of several triples is given to the evaluator as a chain of
//! `LATERAL` joins in the order chosen, so that each triple is read once a
//! row, its variables bound so far filled in: an index lookup a row, as the
//! reference evaluates a pattern. Its solutions then come in the reference's
//! order, and what is built from them - a `CONSTRUCT`'s graph, framed JSON-LD
//! - is written in its order.
//!
//! The reference orders a pattern by one of two rules
//! (`BeakGraph.buildReorderTransform`):
//!
//! - in a store with VoID statistics (`-void`, `-voidsketch`), by what an
//!   order costs (`BGReorderTransform`): a triple turns each row it is handed
//!   into its fan-out of rows, at the cost of a lookup, and the figures are
//!   the graphs' own, read graph by graph (`PredicateFigures`) - a
//!   predicate's rows and distinct objects from `GPOS`, its distinct subjects
//!   counted up to 65,536 rows or estimated from a sample of the graph's
//!   (subject, predicate) pairs, a predicate and object's exact count. Every
//!   triple is tried first, the rest chosen greedily - the triple adding
//!   least, a cross product only when nothing joined is left - and the
//!   cheapest order wins; on a tie, the order as written;
//! - in a store without them, its default build, by Jena's fixed weights
//!   (`ReorderLib.fixed()`): the triple of least weight first, by which of
//!   its positions are set, `rdf:type` weighed apart.
//!
//! Either way the pattern is first what Jena's optimizer makes of it: two
//! patterns joined are one (`TransformMergeBGPs`); a filter over a pattern
//! cuts it, in the order written, after the triple that binds the last of a
//! conjunct's variables, and each piece is ordered alone
//! (`TransformFilterPlacement`); a variable a conjunct equates with an IRI or
//! a string is that term (`TransformFilterEquality`); and a pattern evaluated
//! once a row of what comes before it - after a `BIND` or `VALUES`, inside an
//! `OPTIONAL`, after `LATERAL` - is ordered with that row's variables set, as
//! the reference orders it against the first row (`OpExecutorBG.reorder`;
//! Jena's `JoinClassifier` and `LeftJoinClassifier` say when, of the joins
//! as written, before any filter is placed into them).

use std::collections::{HashMap, HashSet};
use std::ops::Range;

use oxrdf::{NamedNode, Variable};
use spargebra::Query;
use spargebra::algebra::{AggregateExpression, Expression, Function, GraphPattern, OrderExpression};
use spargebra::term::{GroundTerm, NamedNodePattern, TermPattern, TriplePattern};

use super::{Dataset, Node, node_of, walk};
use crate::BeakGraph;
use crate::dict::IdSpace;
use crate::index::Bound;
use crate::term::Term;

/// Costs equal within this relative margin keep the earlier order, so that rounding never reorders.
const TIE: f64 = 1e-9;
/// The most of its rows a check of a class or of a joined object is trusted to remove.
const CHECK: f64 = 0.5;
/// Rows and costs are capped here.
const CAP: f64 = 1e200;
/// Up to this many rows in a graph, a predicate's distinct subjects are counted.
const EXACT_SUBJECTS: u64 = 1 << 16;
/// The (subject, predicate) pairs a graph's sample reads.
const SAMPLE: u64 = 1 << 14;
/// The runs of consecutive pairs a sample reads (`IndexCounts.SAMPLE_RUN`).
const SAMPLE_RUN: u64 = 64;
const RDF_TYPE: &str = "http://www.w3.org/1999/02/22-rdf-syntax-ns#type";
const XSD_STRING: &str = "http://www.w3.org/2001/XMLSchema#string";
const VOID_PROPERTY: &str = "http://rdfs.org/ns/void#property";
const VOID_TRIPLES: &str = "http://rdfs.org/ns/void#triples";

/// What runs a pattern as far as its first row: that row's values.
pub(super) type Probe<'p> = &'p dyn Fn(&GraphPattern) -> Option<HashMap<Variable, oxrdf::Term>>;

/// What counts a pattern's rows up to a number within a time: `None` when it
/// does not get through them all.
pub(super) type Count<'p> = &'p dyn Fn(&GraphPattern, usize, std::time::Duration) -> Option<usize>;

/// What runs a pattern on its own to its last row, as the query runs it: the
/// `VALUES` of its rows, in their order; `None` when they cannot be kept.
pub(super) type Keep<'p> = &'p dyn Fn(&GraphPattern) -> Option<GraphPattern>;

/// What evaluates a `GROUP BY` that runs once, its rows from workers: the
/// `VALUES` of its rows, in their order; `None` when it is not split.
pub(super) type Grouped<'p> = &'p dyn Fn(&GraphPattern) -> Option<GraphPattern>;

/// The rows of what is before a `UNION`, a subquery or a group in a sequence
/// from which, the order of the answer free, a hash join may be cheaper than
/// running it once a row of them: counted for up to [`LEFT_TIME`].
const LEFT_ROWS: usize = 100_000;
const LEFT_TIME: std::time::Duration = std::time::Duration::from_secs(1);
/// What the rest of the sequence, run on its own, must get through within
/// [`RIGHT_TIME`] to be hashed instead.
const RIGHT_ROWS: usize = 2_000_000;
const RIGHT_TIME: std::time::Duration = std::time::Duration::from_secs(2);
/// How long a pattern is run to find it has no row at all ([`Planner::empty`]).
const EMPTY_TIME: std::time::Duration = std::time::Duration::from_secs(1);
/// How many `OPTIONAL`s of a query are asked for a row ([`Planner::has_row`]).
const ASKED: usize = 4;

/// Rewrites every basic graph pattern of `query` of more than one triple
/// into a chain of `LATERAL` joins in the reference's order, a pattern run
/// once a row of what is before it ordered against the first such row,
/// which `probe` finds.
pub(super) fn query(
    query: &mut Query,
    dataset: &Dataset<'_>,
    probe: Probe<'_>,
    count: Count<'_>,
    keep: Keep<'_>,
    grouped: Grouped<'_>,
    sorting: Option<super::Sorting>,
) -> crate::Result<()> {
    let mut planner = Planner::new(dataset, Some(probe))?;
    planner.count = Some(count);
    planner.keep = Some(keep);
    planner.grouped = Some(grouped);
    planner.free = sorting.is_some() || free_order(query);
    let (existence, top) = existence_only(query, sorting.is_some_and(|s| s.distinct_first));
    planner.existence = existence;
    planner.top = top;
    let default = dataset.state.default.clone();
    let pattern = walk::pattern_of(query);
    planner.begun(pattern);
    prepare(pattern);
    let planned = planner.pattern(pattern, &default, &HashSet::new());
    let mut kept = dataset.bg.planning().counts.lock().unwrap_or_else(|e| e.into_inner());
    if kept.len() < MEMO_GRAPH_SETS {
        for (graphs, counts) in planner.counts {
            kept.insert(graphs, counts);
        }
    }
    planned
}

/// Whether `p`'s first row comes only once all its rows are made: a group or
/// a sort under the modifiers, projections and assignments over it.
fn last_first(p: &GraphPattern) -> bool {
    match p {
        GraphPattern::Group { .. } | GraphPattern::OrderBy { .. } => true,
        GraphPattern::Project { inner, .. }
        | GraphPattern::Distinct { inner }
        | GraphPattern::Reduced { inner }
        | GraphPattern::Slice { inner, .. }
        | GraphPattern::Extend { inner, .. }
        | GraphPattern::Filter { inner, .. } => last_first(inner),
        _ => false,
    }
}

/// The variables of `query` that matter only by whether the one triple
/// that has them has a match, and how many projections its top scope has:
/// with duplicates removed from its answer - `DISTINCT` at its top, or
/// before its sort (`distinct_first`) - a variable it neither selects nor
/// mentions anywhere but in one triple multiplies the rows it makes, never
/// the answer, nor its order (the first of equal rows keeps its place). OKN's
/// `scales/jail-population` read every register entry of each case only to
/// keep the case, 4.1 million rows for 311,197.
fn existence_only(query: &Query, distinct_first: bool) -> (HashSet<Variable>, usize) {
    let Query::Select { pattern, .. } = query else { return (HashSet::new(), 0) };
    let mut p = pattern;
    if let GraphPattern::Slice { inner, .. } = p {
        p = inner;
    }
    let distinct = match p {
        GraphPattern::Distinct { inner } => {
            p = inner;
            true
        }
        _ => distinct_first,
    };
    let GraphPattern::Project { variables, .. } = p else { return (HashSet::new(), 0) };
    if !distinct {
        return (HashSet::new(), 1);
    }
    let mut counts: HashMap<Variable, usize> = HashMap::new();
    walk::variables(pattern, &mut |v| *counts.entry(v.clone()).or_default() += 1);
    let existence = counts.into_iter().filter(|(v, n)| *n == 1 && !variables.contains(v)).map(|(v, _)| v).collect();
    (existence, 1)
}

/// Whether `query` - planned as it is, its `ORDER BY` in it (`explain`) -
/// has the top `ORDER BY` that is sorted after it is evaluated, as Jena sorts,
/// every condition tied broken by the other variables (`order::take`): its
/// answer comes in that order whatever the order of the rows it sorts.
fn free_order(query: &Query) -> bool {
    let Query::Select { pattern, .. } = query else { return false };
    let mut p = pattern;
    if let GraphPattern::Slice { inner, .. } = p {
        p = inner;
    }
    if let GraphPattern::Distinct { inner } | GraphPattern::Reduced { inner } = p {
        p = inner;
    }
    if let GraphPattern::Project { inner, .. } = p {
        p = inner;
    }
    matches!(p, GraphPattern::OrderBy { .. })
}

/// Whether `p` is what a sequence may be cut before to hash it: a `UNION`, a
/// subquery, a group, a `MINUS` (under filters and a `GRAPH`).
fn complex(p: &GraphPattern) -> bool {
    match p {
        GraphPattern::Union { .. }
        | GraphPattern::Group { .. }
        | GraphPattern::Project { .. }
        | GraphPattern::Distinct { .. }
        | GraphPattern::Reduced { .. }
        | GraphPattern::Slice { .. }
        | GraphPattern::OrderBy { .. }
        | GraphPattern::Minus { .. } => true,
        GraphPattern::Filter { inner, .. } | GraphPattern::Graph { inner, .. } => complex(inner),
        _ => false,
    }
}

/// What Jena's optimizer has made of `p` by the time it places filters, in
/// its order (`OptimizerStd`): two patterns of triples joined are one
/// (`TransformMergeBGPs`); a join it runs once a row of its left side is a
/// sequence (`TransformJoinStrategy`) - here a `LATERAL` - decided on the
/// patterns as written, before a filter is placed into them; a disjunction
/// of equalities is the pattern once a term (`TransformFilterDisjunction`).
/// A `LATERAL` already there - the query's own, or one a rewrite before made
/// - is marked ([`mark`]) apart from the sequences.
fn prepare(p: &mut GraphPattern) {
    walk::patterns(p, &mut |q| {
        if let GraphPattern::Lateral { right, .. } = q {
            mark(right);
        }
    });
    walk::patterns(p, &mut merge_bgps);
    // A `MINUS` that shares no variable takes no row away (SPARQL 1.1 §18.5). Run once a row
    // of another pattern, or in a `GRAPH ?g`, its sides would share what that gives both.
    walk::patterns(p, &mut |q| {
        if let GraphPattern::Minus { left, right } = q
            && visible(left).is_disjoint(&visible(right))
        {
            *q = std::mem::take(left);
        }
    });
    walk::patterns(p, &mut |q| {
        let GraphPattern::Join { left, right } = q else { return };
        if !linear_join(left, right) {
            return;
        }
        // A table on the right first.
        if matches!(**right, GraphPattern::Values { .. }) && linear_join(right, left) {
            std::mem::swap(left, right);
        }
        let (left, right) = (std::mem::take(left), std::mem::take(right));
        *q = GraphPattern::Lateral { left, right };
    });
    walk::patterns(p, &mut split);
}

/// A filter of `q` that Jena splits into the pattern once a term
/// ([`disjunction`]), split: what is left of it again, if it splits too.
fn split(q: &mut GraphPattern) {
    let GraphPattern::Filter { expr, inner } = q else { return };
    merge_bgps(inner);
    let Some(mut branches) = disjunction(expr, inner) else { return };
    if let GraphPattern::Lateral { right, .. } = &mut branches {
        split(right);
        mark(right);
    }
    *q = branches;
}

/// The right side of a `LATERAL` that is not a sequence the planner made of a
/// join, marked as one: joined to the empty pattern, which changes none of
/// its rows. Jena runs it as it is, and places no filter into it
/// (`TransformFilterPlacement` passes an `OpLateral` by).
fn mark(right: &mut GraphPattern) {
    let inner = std::mem::take(right);
    *right = GraphPattern::Join { left: Box::default(), right: Box::new(inner) };
}

/// Whether `right`, a `LATERAL`'s right side, is [`mark`]ed.
fn marked(right: &GraphPattern) -> bool {
    matches!(right, GraphPattern::Join { left, .. } if matches!(&**left, GraphPattern::Bgp { patterns } if patterns.is_empty()))
}

/// Whether `p` is a `LATERAL` that is not a sequence ([`mark`]).
fn opaque(p: &GraphPattern) -> bool {
    matches!(p, GraphPattern::Lateral { right, .. } if marked(right))
}

/// The order a block of `triples` over `graphs` under the filters `filters`
/// is joined in, the variables in `outer` set before it: the chain of
/// lookups [`query`] makes of them, as indexes into `triples`.
pub(super) fn order_of(
    dataset: &Dataset<'_>,
    triples: &[TriplePattern],
    graphs: &[u64],
    filters: &[Expression],
    outer: &HashSet<Variable>,
) -> crate::Result<Vec<usize>> {
    if triples.len() < 2 {
        return Ok((0..triples.len()).collect());
    }
    let mut planner = Planner::new(dataset, None)?;
    let mut triples = triples.to_vec();
    planner.name_blank_nodes(&mut triples);
    let mut conjuncts = Vec::new();
    filters.iter().for_each(|f| conjuncts_of(f, &mut conjuncts));
    Ok(planner.order(&triples, graphs, outer, &conjuncts)?.0)
}

/// Sets of graphs whose counts a store keeps.
const MEMO_GRAPH_SETS: usize = 256;

/// What the planner read of a store: its counts by the set of graphs read,
/// and its VoID statistics' triples - kept for the store's later queries,
/// since a store does not change while it is open.
#[derive(Default)]
pub(crate) struct Planning {
    counts: std::sync::Mutex<HashMap<Vec<u64>, Counts>>,
    statistics: std::sync::OnceLock<i64>,
}

impl std::fmt::Debug for Planning {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Planning")
    }
}

/// The triples of the store's VoID statistics, as the reference reads them
/// (`VoidStats.load`): in its statistics graph, the `void:triples` of each
/// resource that is a `void:property` partition, a literal read as a whole
/// number. More than none, and the reference plans by counts (`usable`).
fn statistics(bg: &BeakGraph) -> crate::Result<i64> {
    if let Some(total) = bg.planning().statistics.get() {
        return Ok(*total);
    }
    let d = bg.dictionary();
    let total = match (
        d.locate(IdSpace::Entity, &Term::iri(crate::export::VOID_GRAPH))?,
        d.locate(IdSpace::Predicate, &Term::iri(VOID_PROPERTY))?,
        d.locate(IdSpace::Predicate, &Term::iri(VOID_TRIPLES))?,
    ) {
        (Some(g), Some(property), Some(triples)) => {
            let partitions: HashSet<u64> = bg.quad_ids_raw(g, None, Some(property), None).map(|q| q.subject).collect();
            // A resource's last value, as a map's put keeps it; one that is not a whole number is none.
            let mut values: HashMap<u64, i64> = HashMap::new();
            for q in bg.quad_ids_raw(g, None, Some(triples), None) {
                if let Term::Literal(l) = bg.quad(q)?.object {
                    // Java's `Long.parseLong` of the lexical form, trimmed as `String.trim` trims.
                    match l.lexical().trim_matches(|c: char| c <= ' ').parse::<i64>() {
                        Ok(n) if n >= 0 => values.insert(q.subject, n),
                        _ => values.remove(&q.subject),
                    };
                }
            }
            values.iter().filter(|(r, _)| partitions.contains(r)).fold(0i64, |sum, (_, n)| sum.wrapping_add(*n))
        }
        _ => 0,
    };
    let _ = bg.planning().statistics.set(total);
    Ok(total)
}

struct Planner<'d, 'a> {
    dataset: &'d Dataset<'a>,
    /// The counts of each set of graphs a pattern reads.
    counts: HashMap<Vec<u64>, Counts>,
    fresh: usize,
    /// The store's VoID statistics' triples: none, and Jena's fixed weights order a pattern.
    statistics: i64,
    /// What finds the first row of what is before a pattern, if anything does.
    probe: Option<Probe<'d>>,
    /// What is before the pattern being planned, already planned: the patterns whose rows
    /// it runs once a row of, joined in turn - each in the `GRAPH` it is in.
    before: Vec<GraphPattern>,
    /// The variables those rows may have a value for, though not every row has: to set one
    /// of these is to join with what the row has.
    perhaps: HashSet<Variable>,
    /// The `GRAPH` the pattern being planned is in.
    graph: Option<NamedNodePattern>,
    /// What counts a pattern's rows, if anything does.
    count: Option<Count<'d>>,
    /// Whether the answer's order is its `ORDER BY`'s whatever the order of the rows before it
    /// ([`free_order`]), in the query's top scope: a sequence may be hashed there ([`Planner::hashed`]).
    free: bool,
    /// The variables a triple of the query's top scope binds that matter only by whether it has a
    /// match ([`existence_only`]); none outside that scope.
    existence: HashSet<Variable>,
    /// The projections of the query's top scope still to be met, going in.
    top: usize,
    /// What keeps a pattern's rows, if anything does ([`Planner::kept`]).
    keep: Option<Keep<'d>>,
    /// What evaluates a group that runs once from workers, if anything does.
    grouped: Option<Grouped<'d>>,
    /// Whether the pattern being planned runs once in the query, nothing set before it: not
    /// once a row of what is before it, nor in an `EXISTS`.
    once: bool,
    /// The patterns asked for a row so far ([`Planner::has_row`]).
    asked: usize,
}

impl<'d, 'a> Planner<'d, 'a> {
    fn new(dataset: &'d Dataset<'a>, probe: Option<Probe<'d>>) -> crate::Result<Self> {
        let statistics = statistics(dataset.bg)?;
        Ok(Planner {
            dataset,
            counts: HashMap::new(),
            fresh: 0,
            statistics,
            probe,
            before: Vec::new(),
            perhaps: HashSet::new(),
            graph: None,
            count: None,
            free: false,
            existence: HashSet::new(),
            top: 0,
            keep: None,
            grouped: None,
            once: true,
            asked: 0,
        })
    }

    /// Whether a pattern's order depends on the values of the row it runs
    /// against: in a store with statistics, which counts them, when the
    /// first such row can be found. Fixed weights see only that a variable
    /// is set.
    fn probing(&self) -> bool {
        self.statistics > 0 && self.probe.is_some()
    }

    /// `p` in the `GRAPH` being planned in.
    fn in_graph(&self, p: GraphPattern) -> GraphPattern {
        match &self.graph {
            Some(name) => GraphPattern::Graph { name: name.clone(), inner: Box::new(p) },
            None => p,
        }
    }

    /// `f`, planning what runs once a row of `before`.
    fn after(&mut self, before: &GraphPattern, f: impl FnOnce(&mut Self) -> crate::Result<()>) -> crate::Result<()> {
        let once = std::mem::replace(&mut self.once, false);
        let mut perhaps = visible(before);
        perhaps.extend(self.perhaps.iter().cloned());
        let perhaps = std::mem::replace(&mut self.perhaps, perhaps);
        let done = if self.probing() {
            let before = self.in_graph(before.clone());
            self.before.push(before);
            let done = f(self);
            self.before.pop();
            done
        } else {
            f(self)
        };
        self.once = once;
        self.perhaps = perhaps;
        done
    }

    /// `p`, the left of a sequence, made into the `VALUES` of its rows where
    /// it runs once with nothing before it and its first row comes only with
    /// the last - a group, a sort: the rows the planner runs it for, to order
    /// what is after it against the first, are then the query's too. OKN's
    /// `sockg/avg_soc_stock_by_state` ran its subquery three times, twice to
    /// plan the triples after it.
    fn kept(&mut self, p: &mut GraphPattern) {
        let Some(keep) = self.keep else { return };
        if !self.once || !self.before.is_empty() || !self.probing() || !last_first(p) {
            return;
        }
        // A subquery under `GRAPH ?g` runs in each named graph.
        if matches!(self.graph, Some(NamedNodePattern::Variable(_))) {
            return;
        }
        if let Some(rows) = keep(&self.in_graph(p.clone())) {
            *p = rows;
        }
    }

    /// `f`, planning outside the query's top scope: a subquery, a group, the
    /// right of a `MINUS`, an `EXISTS`, where how many rows a triple makes may
    /// matter, and their order - a `GROUP_CONCAT`'s, a `SAMPLE`'s, which rows a
    /// `LIMIT` keeps - whatever the top `ORDER BY` does with the rows after.
    fn outside(&mut self, f: impl FnOnce(&mut Self) -> crate::Result<()>) -> crate::Result<()> {
        let existence = std::mem::take(&mut self.existence);
        let free = std::mem::replace(&mut self.free, false);
        let done = f(self);
        self.existence = existence;
        self.free = free;
        done
    }

    /// Whether `p`, run on its own at the top of the query, is found to have
    /// no row within [`EMPTY_TIME`]: a `MINUS` from it then has none either,
    /// whatever its right side (OKN's
    /// `spoke-genelab/spaceflight-vs-ground-control-60day-deg` built the right
    /// side of a `MINUS` whose left had no row, 7 million lookups).
    fn empty(&self, p: &GraphPattern) -> bool {
        let Some(count) = self.count else { return false };
        self.before.is_empty() && count(&self.in_graph(p.clone()), 1, EMPTY_TIME) == Some(0)
    }

    /// `f`, planning what runs on its own, once.
    fn alone(&mut self, f: impl FnOnce(&mut Self) -> crate::Result<()>) -> crate::Result<()> {
        let before = std::mem::take(&mut self.before);
        let perhaps = std::mem::take(&mut self.perhaps);
        let done = f(self);
        self.before = before;
        self.perhaps = perhaps;
        done
    }

    /// The first row of what is before, and then of `then` (a pattern of the
    /// one being planned, under the filters its variables are bound for).
    fn first_row(&self, then: Option<GraphPattern>) -> Option<HashMap<Variable, oxrdf::Term>> {
        let probe = self.probe?;
        let mut parts = self.before.iter().cloned().chain(then.map(|p| self.in_graph(p)));
        let first = parts.next()?;
        probe(&parts.fold(first, |left, right| GraphPattern::Lateral { left: Box::new(left), right: Box::new(right) }))
    }

    /// Plans `pattern`, read over `graphs`, its variables in `outer` set before it.
    fn pattern(&mut self, pattern: &mut GraphPattern, graphs: &[u64], outer: &HashSet<Variable>) -> crate::Result<()> {
        super::limits::step();
        merge_bgps(pattern);
        if let Some(joined) = self.hashed(pattern, graphs, outer)? {
            *pattern = joined;
            return Ok(());
        }
        match pattern {
            GraphPattern::Bgp { patterns } => {
                if patterns.len() > 1 {
                    let triples = std::mem::take(patterns);
                    *pattern = self.chain(triples, graphs, outer, &[])?;
                }
                Ok(())
            }
            GraphPattern::Path { .. } | GraphPattern::Values { .. } | GraphPattern::Service { .. } => Ok(()),
            GraphPattern::Graph { name, inner } => {
                let graphs = self.graphs_of(name)?;
                let graph = self.graph.replace(name.clone());
                let done = self.pattern(inner, &graphs, outer);
                self.graph = graph;
                done
            }
            // A join Jena runs as a sequence is a `LATERAL` by now ([`prepare`]).
            GraphPattern::Join { left, right } => {
                if let Some(before) = minus_join(left, right) {
                    // `A` without a row, the whole without one: `A` alone, `B` and `C` never built.
                    let a = minus_left(left);
                    if self.empty(&a) {
                        *pattern = a;
                        return self.pattern(pattern, graphs, outer);
                    }
                    // The reference's `MinusJoin`: `(minus (join A C) B)`, a sequence when it can be one.
                    let (sequence, set) = (before.is_some(), before.map(|a| with_fixed(outer, a)).unwrap_or_default());
                    if let Some(b) = take_minus_right(left) {
                        // `B` a check once a row of `A`, before `C`: `C` still ordered against `A`'s first row.
                        self.pattern(left, graphs, outer)?;
                        let mut check = not_exists(b);
                        let checked = with_fixed(outer, left);
                        self.after(left, |p| p.expression(&mut check, graphs, &checked))?;
                        if sequence {
                            self.after(left, |p| p.pattern(right, graphs, &set))?;
                        } else {
                            self.alone(|p| p.pattern(right, graphs, &set))?;
                        }
                        let mut a = Box::new(GraphPattern::Filter { expr: check, inner: std::mem::take(left) });
                        *pattern = if sequence {
                            GraphPattern::Lateral { left: a, right: std::mem::take(right) }
                        } else {
                            self.hash_join(&mut a);
                            self.hash_join(right);
                            GraphPattern::Join { left: a, right: std::mem::take(right) }
                        };
                        return Ok(());
                    }
                    self.pattern(left, graphs, outer)?;
                    if sequence {
                        self.after(&minus_left(left), |p| p.pattern(right, graphs, &set))?;
                    } else {
                        self.alone(|p| p.pattern(right, graphs, &set))?;
                    }
                    *pattern = self.minus_joined(*std::mem::take(left), std::mem::take(right), sequence);
                    return Ok(());
                }
                // Joined on its own: a hash join, each side run once.
                self.pattern(left, graphs, outer)?;
                self.alone(|p| p.pattern(right, graphs, &HashSet::new()))?;
                self.hash_join(left);
                self.hash_join(right);
                Ok(())
            }
            // A sequence: the right side runs once a row of the left, that row's values set in it.
            GraphPattern::Lateral { left, right } => {
                if marked(right)
                    && let GraphPattern::Join { right: inner, .. } = &mut **right
                {
                    let inner = std::mem::take(&mut **inner);
                    **right = inner;
                }
                self.pattern(left, graphs, outer)?;
                let set = with_fixed(outer, left);
                self.kept(left);
                self.after(left, |p| p.pattern(right, graphs, &set))
            }
            GraphPattern::Union { left, right } => {
                self.pattern(left, graphs, outer)?;
                self.pattern(right, graphs, outer)
            }
            GraphPattern::Minus { left, right } => {
                if minus_as_not_exists(left, right) {
                    // The same rows as `FILTER NOT EXISTS`: the right side looked up once a row of
                    // the left, not built whole.
                    self.pattern(left, graphs, outer)?;
                    let mut check = not_exists(std::mem::take(right));
                    let set = with_fixed(outer, left);
                    self.after(left, |p| p.expression(&mut check, graphs, &set))?;
                    *pattern = GraphPattern::Filter { expr: check, inner: std::mem::take(left) };
                    return Ok(());
                }
                self.pattern(left, graphs, outer)?;
                self.outside(|p| p.alone(|p| p.pattern(right, graphs, &HashSet::new())))
            }
            GraphPattern::LeftJoin { left, right, expression } => {
                merge_bgps(left);
                merge_bgps(right);
                if linear_left_join(left, right) && takes(right, &visible(left)) {
                    // Once a row of the left side (`OpConditional`), the condition a filter on the pattern.
                    let set = with_fixed(outer, left);
                    self.pattern(left, graphs, outer)?;
                    let mut conjuncts = Vec::new();
                    if let Some(e) = expression {
                        conjuncts_of(e, &mut conjuncts);
                    }
                    self.after(left, |p| {
                        match &mut **right {
                            GraphPattern::Bgp { patterns } if patterns.len() > 1 || (!patterns.is_empty() && !conjuncts.is_empty()) => {
                                let triples = std::mem::take(patterns);
                                **right = p.chain(triples, graphs, &set, &conjuncts)?;
                            }
                            other => p.pattern(other, graphs, &set)?,
                        }
                        match expression {
                            Some(e) => p.expression(e, graphs, &with_fixed(&set, right)),
                            None => Ok(()),
                        }
                    })?;
                    // A row of the left, then the right's rows with its values set, or the row alone.
                    let (left, right, expression) = (std::mem::take(left), std::mem::take(right), expression.take());
                    let optional = GraphPattern::LeftJoin { left: Box::default(), right, expression };
                    *pattern = GraphPattern::Lateral { left, right: Box::new(optional) };
                    Ok(())
                } else {
                    self.pattern(left, graphs, outer)?;
                    self.alone(|p| p.pattern(right, graphs, &HashSet::new()))?;
                    self.hash_join(right);
                    let mut set = with_fixed(outer, left);
                    fixed(right, &mut set);
                    expression.as_mut().map_or(Ok(()), |e| self.expression(e, graphs, &set))
                }
            }
            GraphPattern::Filter { expr, inner } => {
                merge_bgps(inner);
                if !matches!(**inner, GraphPattern::Bgp { .. }) {
                    // The conjuncts where Jena's `TransformFilterPlacement` puts them, the
                    // rest over the pattern: with them one that has to wait for all of it.
                    let mut conjuncts = Vec::new();
                    conjuncts_of(expr, &mut conjuncts);
                    let late = bound_late(inner);
                    // One that reads a variable that may have no value where Jena places it is of
                    // the whole group's rows; there, it leaves out the rows that have one it is not
                    // true of, which no later part changes.
                    let (mut waiting, mut early) = (Vec::new(), Vec::new());
                    let conjuncts = conjuncts
                        .into_iter()
                        .filter_map(|e| {
                            let mut read = HashSet::new();
                            expression_vars(&e, true, &mut read);
                            let mut unsure: Vec<Variable> = read.intersection(&late).cloned().collect();
                            if unsure.is_empty() {
                                return Some(e);
                            }
                            waiting.push(e.clone());
                            let mut matches = false;
                            walk::exists(&mut e.clone(), &mut |_| matches = true);
                            if matches || !stable(&e) {
                                return None;
                            }
                            unsure.sort_unstable_by(|a, b| a.as_str().cmp(b.as_str()));
                            let e = unsure.into_iter().fold(e, |e, v| {
                                let unbound = Expression::Not(Box::new(Expression::Bound(v)));
                                Expression::Or(Box::new(unbound), Box::new(e))
                            });
                            early.push(e.clone());
                            Some(e)
                        })
                        .collect();
                    let (placed, mut unplaced) = place(conjuncts, std::mem::take(&mut **inner));
                    unplaced.retain(|e| !early.contains(e));
                    unplaced.extend(waiting);
                    // What stays here: the conjuncts not placed, and those placed over the
                    // pattern itself (over a `BIND`, a `VALUES`), placed already.
                    let (here, below) = match placed {
                        GraphPattern::Filter { expr, inner } => (Some(expr), *inner),
                        placed => (None, placed),
                    };
                    match here.into_iter().chain(unplaced).reduce(|a, b| Expression::And(Box::new(a), Box::new(b))) {
                        Some(rest) => {
                            *expr = rest;
                            **inner = below;
                        }
                        None => {
                            *pattern = below;
                            return self.pattern(pattern, graphs, outer);
                        }
                    }
                }
                let set = with_fixed(outer, inner);
                match &mut **inner {
                    GraphPattern::Bgp { patterns } if !patterns.is_empty() => {
                        let mut conjuncts = Vec::new();
                        conjuncts_of(expr, &mut conjuncts);
                        let triples = std::mem::take(patterns);
                        **inner = self.chain(triples, graphs, outer, &conjuncts)?;
                    }
                    other => self.pattern(other, graphs, outer)?,
                }
                self.after(inner, |p| p.expression(expr, graphs, &set))
            }
            GraphPattern::Extend { inner, expression, .. } => {
                self.pattern(inner, graphs, outer)?;
                let set = with_fixed(outer, inner);
                self.after(inner, |p| p.expression(expression, graphs, &set))
            }
            GraphPattern::OrderBy { inner, expression } => {
                self.pattern(inner, graphs, outer)?;
                let set = with_fixed(outer, inner);
                self.after(inner, |p| {
                    for o in expression {
                        match o {
                            OrderExpression::Asc(e) | OrderExpression::Desc(e) => p.expression(e, graphs, &set)?,
                        }
                    }
                    Ok(())
                })
            }
            GraphPattern::Group { .. } => {
                // Run once, nothing set before it, in no `GRAPH`: its rows may come from workers.
                let alone = self.once && self.before.is_empty() && self.graph.is_none();
                let GraphPattern::Group { inner, aggregates, .. } = &mut *pattern else { unreachable!("a group") };
                self.outside(|p| {
                    p.alone(|p| {
                        p.pattern(inner, graphs, &HashSet::new())?;
                        let set = with_fixed(&HashSet::new(), inner);
                        p.after(inner, |p| {
                            for (_, a) in aggregates {
                                if let AggregateExpression::FunctionCall { expr, .. } = a {
                                    p.expression(expr, graphs, &set)?;
                                }
                            }
                            Ok(())
                        })
                    })
                })?;
                if let (true, Some(grouped)) = (alone, self.grouped)
                    && let Some(rows) = grouped(pattern)
                {
                    *pattern = rows;
                }
                Ok(())
            }
            GraphPattern::Project { inner, variables } => {
                let set: HashSet<Variable> = variables.iter().filter(|v| outer.contains(*v)).cloned().collect();
                if self.top > 0 {
                    // The query's own projection: its scope goes on below.
                    self.top -= 1;
                    return self.pattern(inner, graphs, &set);
                }
                let within = variables.iter().filter(|v| self.perhaps.contains(*v)).cloned().collect();
                let perhaps = std::mem::replace(&mut self.perhaps, within);
                let done = self.outside(|p| p.pattern(inner, graphs, &set));
                self.perhaps = perhaps;
                done
            }
            GraphPattern::Distinct { inner } | GraphPattern::Reduced { inner } | GraphPattern::Slice { inner, .. } => {
                self.pattern(inner, graphs, outer)
            }
        }
    }

    /// A sequence of `pattern`, at the top of a query whose answer's order its
    /// `ORDER BY` fixes, planned cut before its first `UNION`, subquery or
    /// group: a hash join of the two parts where that is cheaper - what is
    /// before, planned, has [`LEFT_ROWS`] rows or more, and the rest, planned
    /// on its own, gets through its rows within [`RIGHT_TIME`] - and the rest
    /// run once a row of what is before otherwise, as Jena runs it (OKN's
    /// `prokn/lincs_kinase_perturbations` ran it once each of 583,124 rows,
    /// 112 s; on its own it takes 0.6 s). `None` when it is not such a sequence.
    fn hashed(&mut self, pattern: &GraphPattern, graphs: &[u64], outer: &HashSet<Variable>) -> crate::Result<Option<GraphPattern>> {
        let Some(count) = self.count else { return Ok(None) };
        if !self.free || !self.before.is_empty() || !matches!(pattern, GraphPattern::Lateral { right, .. } if !marked(right)) {
            return Ok(None);
        }
        let mut parts = Vec::new();
        sequence_parts(pattern.clone(), &mut parts);
        let Some(k) = (1..parts.len()).find(|&k| complex(&parts[k])) else { return Ok(None) };
        let chain = |ps: &[GraphPattern]| {
            ps.iter().cloned().reduce(|l, r| GraphPattern::Lateral { left: Box::new(l), right: Box::new(r) }).expect("parts")
        };
        let (mut left, mut right) = (chain(&parts[..k]), chain(&parts[k..]));
        self.pattern(&mut left, graphs, outer)?;
        let set = with_fixed(outer, &left);
        self.kept(&mut left);
        if count(&self.in_graph(left.clone()), LEFT_ROWS, LEFT_TIME).is_none() {
            let mut alone = right.clone();
            self.alone(|p| p.pattern(&mut alone, graphs, &HashSet::new()))?;
            if count(&self.in_graph(alone.clone()), RIGHT_ROWS, RIGHT_TIME).is_some() {
                self.hash_join(&mut left);
                self.hash_join(&mut alone);
                return Ok(Some(GraphPattern::Join { left: Box::new(left), right: Box::new(alone) }));
            }
        }
        self.after(&left, |p| p.pattern(&mut right, graphs, &set))?;
        Ok(Some(GraphPattern::Lateral { left: Box::new(left), right: Box::new(right) }))
    }

    /// Plans the patterns of the `EXISTS` in `e`, run once a row whose variables in `outer` are set.
    fn expression(&mut self, e: &mut Expression, graphs: &[u64], outer: &HashSet<Variable>) -> crate::Result<()> {
        match e {
            Expression::Exists(p) => {
                let once = std::mem::replace(&mut self.once, false);
                let done = self.outside(|planner| planner.pattern(p, graphs, outer));
                self.once = once;
                done
            }
            Expression::Or(a, b)
            | Expression::And(a, b)
            | Expression::Equal(a, b)
            | Expression::SameTerm(a, b)
            | Expression::Greater(a, b)
            | Expression::GreaterOrEqual(a, b)
            | Expression::Less(a, b)
            | Expression::LessOrEqual(a, b)
            | Expression::Add(a, b)
            | Expression::Subtract(a, b)
            | Expression::Multiply(a, b)
            | Expression::Divide(a, b) => {
                self.expression(a, graphs, outer)?;
                self.expression(b, graphs, outer)
            }
            Expression::In(a, list) => {
                self.expression(a, graphs, outer)?;
                list.iter_mut().try_for_each(|e| self.expression(e, graphs, outer))
            }
            Expression::UnaryPlus(a) | Expression::UnaryMinus(a) | Expression::Not(a) => self.expression(a, graphs, outer),
            Expression::If(a, b, c) => {
                self.expression(a, graphs, outer)?;
                self.expression(b, graphs, outer)?;
                self.expression(c, graphs, outer)
            }
            Expression::Coalesce(list) | Expression::FunctionCall(_, list) => {
                list.iter_mut().try_for_each(|e| self.expression(e, graphs, outer))
            }
            Expression::NamedNode(_) | Expression::Literal(_) | Expression::Variable(_) | Expression::Bound(_) => Ok(()),
        }
    }

    /// `triples` as a chain of `LATERAL` joins in their order.
    fn chain(
        &mut self,
        mut triples: Vec<TriplePattern>,
        graphs: &[u64],
        outer: &HashSet<Variable>,
        conjuncts: &[Expression],
    ) -> crate::Result<GraphPattern> {
        // A blank node is a variable of the pattern (Jena's parser makes it one).
        self.name_blank_nodes(&mut triples);
        let (order, equal) = self.order(&triples, graphs, outer, conjuncts)?;
        // A variable a filter equates with a term is the term in its triples, and bound
        // to it after them (`TransformFilterEquality`): the lookup the reference makes.
        // One that may have a value by then, from the row or the graph, is joined with the
        // term: a `BIND` would set it whatever it has.
        for e in &equal {
            for &i in &e.triples {
                triples[i] = substitute(&triples[i], &[(e.variable.clone(), e.term.clone())]);
            }
        }
        // A triple whose variables are set but for those only its match matters by
        // ([`existence_only`]): whether it has one, not each.
        let graph_set = match &self.graph {
            Some(NamedNodePattern::Variable(g)) => outer.contains(g),
            _ => true,
        };
        if let Some(parts) = self.apart(&triples, &order, outer, &equal)? {
            return Ok(parts);
        }
        let mut set = outer.clone();
        let mut chain: Option<GraphPattern> = None;
        for (k, i) in order.into_iter().enumerate() {
            let next = GraphPattern::Bgp { patterns: vec![triples[i].clone()] };
            let mut vars = Vec::new();
            variables(&triples[i], &mut vars);
            let exists = graph_set
                && vars.iter().any(|v| self.existence.contains(v))
                && vars.iter().all(|v| set.contains(v) || self.existence.contains(v));
            set.extend(vars);
            let mut done = match (chain, exists) {
                (None, false) => next,
                (Some(left), false) => GraphPattern::Lateral { left: Box::new(left), right: Box::new(next) },
                (left, true) => {
                    GraphPattern::Filter { expr: Expression::Exists(Box::new(next)), inner: Box::new(left.unwrap_or_default()) }
                }
            };
            for e in equal.iter().filter(|e| e.after == k + 1) {
                let named = matches!(&self.graph, Some(NamedNodePattern::Variable(g)) if *g == e.variable);
                let (inner, variable) = (Box::new(done), e.variable.clone());
                done = if named || self.perhaps.contains(&variable) || set.contains(&variable) {
                    let bindings = vec![vec![Some(ground_term(&e.term).expect("an equality is with an IRI or a literal"))]];
                    let term = GraphPattern::Values { variables: vec![variable], bindings };
                    GraphPattern::Lateral { left: inner, right: Box::new(term) }
                } else {
                    let expression = match &e.term {
                        TermPattern::NamedNode(n) => Expression::NamedNode(n.clone()),
                        TermPattern::Literal(l) => Expression::Literal(l.clone()),
                        _ => unreachable!("an equality is with an IRI or a literal"),
                    };
                    GraphPattern::Extend { inner, variable, expression }
                };
            }
            chain = Some(done);
        }
        Ok(chain.expect("a triple"))
    }

    /// `triples` in `order` as chains of their own, hash-joined, where the
    /// order is cut by a cross product - a triple that shares no variable
    /// with those before it, which the order takes only once none that does
    /// is left: what is after the cut run once rather than once a row of
    /// what is before it (OKN's `prokn/lincs_kinase_perturbations` looked its
    /// 248,928 compounds up again for each of 68 perturbations, 17 million
    /// lookups). Only where the order of the answer is free, the pattern runs
    /// once with nothing set before it, what is before a cut has more than
    /// one row and what is after it gets through its rows within
    /// [`RIGHT_TIME`]; `None` otherwise.
    fn apart(
        &self,
        triples: &[TriplePattern],
        order: &[usize],
        outer: &HashSet<Variable>,
        equal: &[Equal],
    ) -> crate::Result<Option<GraphPattern>> {
        let Some(count) = self.count else { return Ok(None) };
        if !self.free || !self.once || !self.before.is_empty() || !outer.is_empty() || !equal.is_empty() || self.graph.is_some() {
            return Ok(None);
        }
        // The runs of the order, each joined to none before it.
        let mut runs: Vec<Vec<usize>> = Vec::new();
        let mut set: HashSet<Variable> = HashSet::new();
        for &i in order {
            let mut vars = Vec::new();
            variables(&triples[i], &mut vars);
            if runs.is_empty() || !vars.iter().any(|v| set.contains(v)) {
                runs.push(Vec::new());
            }
            runs.last_mut().expect("a run").push(i);
            set.extend(vars);
        }
        if runs.len() < 2 {
            return Ok(None);
        }
        let chained = |run: &[usize]| {
            run.iter()
                .map(|&i| GraphPattern::Bgp { patterns: vec![triples[i].clone()] })
                .reduce(|l, r| GraphPattern::Lateral { left: Box::new(l), right: Box::new(r) })
                .expect("a triple")
        };
        let runs: Vec<GraphPattern> = runs.iter().map(|r| chained(r)).collect();
        // Worth it: more than one row before the cut, and what is after it run whole in time.
        if count(&self.in_graph(runs[0].clone()), 2, LEFT_TIME).is_some_and(|n| n < 2) {
            return Ok(None);
        }
        for run in &runs[1..] {
            if count(&self.in_graph(run.clone()), RIGHT_ROWS, RIGHT_TIME).is_none() {
                return Ok(None);
            }
        }
        let joined = runs
            .into_iter()
            .map(|mut run| {
                self.hash_join(&mut run);
                run
            })
            .reduce(|l, r| {
                let mut l = l;
                self.hash_join(&mut l);
                GraphPattern::Join { left: Box::new(l), right: Box::new(r) }
            })
            .expect("two runs");
        Ok(Some(joined))
    }

    /// `p`, a side of a join Jena hashes - each side run once, on its own - as
    /// spareval's planner hashes it too: a projection of all its variables,
    /// which it never runs once a row of the other side. It would otherwise
    /// make the join a loop over the side it estimates smaller, the other run
    /// once a row of it in the order planned for once. In a `GRAPH ?g` each side
    /// shows `?g`: the graph its rows are of, which a row of the other is of too.
    fn hash_join(&self, p: &mut GraphPattern) {
        if matches!(p, GraphPattern::Project { .. }) {
            return;
        }
        let mut variables: Vec<Variable> = Vec::new();
        p.on_in_scope_variable(|v| {
            if !variables.contains(v) {
                variables.push(v.clone());
            }
        });
        if let Some(NamedNodePattern::Variable(g)) = &self.graph
            && !variables.contains(g)
        {
            variables.push(g.clone());
        }
        let inner = Box::new(std::mem::take(p));
        *p = GraphPattern::Project { inner, variables };
    }

    /// `(minus (join (filter F A) C) B)` of `left`, `(filter F (minus A B))`,
    /// and `right`, `C`; the join a sequence (`LATERAL`) when `sequence`.
    fn minus_joined(&self, left: GraphPattern, right: Box<GraphPattern>, sequence: bool) -> GraphPattern {
        let mut filters = Vec::new();
        let mut l = left;
        while let GraphPattern::Filter { expr, inner } = l {
            filters.push(expr);
            l = *inner;
        }
        let GraphPattern::Minus { left: a, right: b } = l else { unreachable!("minus_join found a MINUS") };
        let mut a = *a;
        for expr in filters.into_iter().rev() {
            a = GraphPattern::Filter { expr, inner: Box::new(a) };
        }
        let joined = if sequence {
            GraphPattern::Lateral { left: Box::new(a), right }
        } else {
            let (mut a, mut right) = (Box::new(a), right);
            self.hash_join(&mut a);
            self.hash_join(&mut right);
            GraphPattern::Join { left: a, right }
        };
        GraphPattern::Minus { left: Box::new(joined), right: b }
    }

    /// Opens the `OPTIONAL`s ([`Planner::open`]) of a group or an `OPTIONAL` of
    /// `p` that [`takes`] would keep from running once a row of what it is
    /// joined with: on a pattern of a few rows it would read all of the store
    /// that the first `OPTIONAL` of the group matches.
    fn begun(&mut self, p: &mut GraphPattern) {
        self.inside(p, Self::begun);
        match p {
            GraphPattern::Join { left, right } => {
                let (l, r) = (visible(left), visible(right));
                if !takes(left, &r) {
                    self.open(left);
                }
                if !takes(right, &l) {
                    self.open(right);
                }
            }
            GraphPattern::LeftJoin { left, right, .. } if !takes(right, &visible(left)) => self.open(right),
            _ => {}
        }
    }

    /// Makes each `OPTIONAL` in `p` with nothing before it in its group what it
    /// is in this store: its pattern when that has a row, and nothing when it
    /// has none. One that neither is found of in time stays as it is, and one
    /// with an expression in it, which is compared as the query does only in
    /// the query.
    fn open(&mut self, p: &mut GraphPattern) {
        fn plain(p: &GraphPattern) -> bool {
            match p {
                GraphPattern::Bgp { .. } | GraphPattern::Path { .. } | GraphPattern::Values { .. } => true,
                GraphPattern::Join { left, right }
                | GraphPattern::Union { left, right }
                | GraphPattern::Minus { left, right }
                | GraphPattern::LeftJoin { left, right, expression: None } => plain(left) && plain(right),
                GraphPattern::Graph { inner, .. } => plain(inner),
                _ => false,
            }
        }
        self.inside(p, Self::open);
        if let GraphPattern::LeftJoin { left, right, expression: None } = p
            && matches!(&**left, GraphPattern::Bgp { patterns } if patterns.is_empty())
            && plain(right)
            && let Some(some) = self.has_row(right)
        {
            *p = std::mem::take(if some { &mut **right } else { &mut **left });
        }
    }

    /// Calls `f` on each pattern `p` is made of that is matched on its own, in
    /// the `GRAPH` it is in: not one in an `EXISTS` or after a `LATERAL`, which
    /// has the values of a row.
    fn inside(&mut self, p: &mut GraphPattern, f: fn(&mut Self, &mut GraphPattern)) {
        super::limits::step();
        match p {
            GraphPattern::Join { left, right }
            | GraphPattern::Union { left, right }
            | GraphPattern::Minus { left, right }
            | GraphPattern::LeftJoin { left, right, .. } => {
                f(self, left);
                f(self, right);
            }
            GraphPattern::Graph { name, inner } => {
                let graph = self.graph.replace(name.clone());
                f(self, inner);
                self.graph = graph;
            }
            GraphPattern::Lateral { left: inner, .. }
            | GraphPattern::Filter { inner, .. }
            | GraphPattern::Extend { inner, .. }
            | GraphPattern::OrderBy { inner, .. }
            | GraphPattern::Group { inner, .. }
            | GraphPattern::Project { inner, .. }
            | GraphPattern::Distinct { inner }
            | GraphPattern::Reduced { inner }
            | GraphPattern::Slice { inner, .. } => f(self, inner),
            GraphPattern::Bgp { .. } | GraphPattern::Path { .. } | GraphPattern::Values { .. } | GraphPattern::Service { .. } => {}
        }
    }

    /// Whether `p`, run on its own, has a row: `None` when neither is found in
    /// time, in a `GRAPH ?g`, where each graph has its own answer, and after
    /// [`ASKED`] of them.
    fn has_row(&mut self, p: &GraphPattern) -> Option<bool> {
        if self.asked == ASKED || matches!(self.graph, Some(NamedNodePattern::Variable(_))) {
            return None;
        }
        self.asked += 1;
        let p = self.in_graph(p.clone());
        if self.probe?(&p).is_some() {
            return Some(true);
        }
        (self.count?(&p, 1, EMPTY_TIME) == Some(0)).then_some(false)
    }

    /// The stored graphs `GRAPH name { }` reads.
    fn graphs_of(&self, name: &NamedNodePattern) -> crate::Result<Vec<u64>> {
        let state = &self.dataset.state;
        let all = || state.named.iter().map(|(_, g)| *g).collect();
        Ok(match name {
            NamedNodePattern::Variable(_) => all(),
            NamedNodePattern::NamedNode(n) => {
                let node = node_of(self.dataset.bg, n.clone().into())?;
                if node == state.union_name {
                    all()
                } else if state.default_names.contains(&node) {
                    state.default.clone()
                } else {
                    state.named_ids.get(&node).map(|g| vec![*g]).unwrap_or_default()
                }
            }
        })
    }

    /// Blank nodes made variables: one pattern is about to become several,
    /// and a blank node joins them as a variable does. The names cannot be a
    /// query's own (`-` is not in a SPARQL variable name).
    fn name_blank_nodes(&mut self, triples: &mut [TriplePattern]) {
        fn term(t: &mut TermPattern, names: &mut HashMap<String, Variable>, fresh: &mut usize) {
            match t {
                TermPattern::BlankNode(b) => {
                    let v = names.entry(b.as_str().to_owned()).or_insert_with(|| {
                        *fresh += 1;
                        Variable::new_unchecked(format!("bnode-{fresh}"))
                    });
                    *t = TermPattern::Variable(v.clone());
                }
                TermPattern::Triple(inner) => {
                    term(&mut inner.subject, names, fresh);
                    term(&mut inner.object, names, fresh);
                }
                _ => {}
            }
        }
        let mut names = HashMap::new();
        for t in triples {
            term(&mut t.subject, &mut names, &mut self.fresh);
            term(&mut t.object, &mut names, &mut self.fresh);
        }
    }

    /// The order of `triples`, as indexes into it, under the filter
    /// `conjuncts`, the variables in `outer` set before them: a seeded
    /// `geof:sfIntersects` pattern first, as the reference seeds the rows the
    /// pattern it ordered reads (`PatternMatchBG`); then each piece the
    /// filter cuts the rest into, in turn, ordered with what the pieces
    /// before it bind set.
    fn order(
        &mut self,
        triples: &[TriplePattern],
        graphs: &[u64],
        outer: &HashSet<Variable>,
        conjuncts: &[Expression],
    ) -> crate::Result<(Vec<usize>, Vec<Equal>)> {
        let seeded =
            |t: &TriplePattern| matches!(&t.predicate, NamedNodePattern::NamedNode(n) if n.as_str().starts_with(super::spatial::NS));
        let (mut order, rest): (Vec<usize>, Vec<usize>) = (0..triples.len()).partition(|&i| seeded(&triples[i]));
        let rest_triples: Vec<TriplePattern> = rest.iter().map(|&i| triples[i].clone()).collect();
        let mut set = outer.clone();
        let mut constants = Vec::new();
        let mut rewrites = Vec::new();
        for (piece, equal) in placement(&rest_triples, conjuncts) {
            for (variable, term) in &equal {
                let here: Vec<usize> = rest[piece.clone()].iter().copied().filter(|&i| mentions(&triples[i], variable)).collect();
                // Not a variable a row sets already, nor a term a triple cannot hold where the variable is.
                if !outer.contains(variable) && here.iter().all(|&i| holds(&triples[i], variable, term)) {
                    rewrites.push(Equal {
                        after: order.len() + piece.len(),
                        triples: here,
                        variable: variable.clone(),
                        term: term.clone(),
                    });
                }
            }
            constants.extend(equal);
            let part: Vec<TriplePattern> = rest_triples[piece.clone()].iter().map(|t| substitute(t, &constants)).collect();
            let within = if part.len() < 2 {
                (0..part.len()).collect()
            } else if self.statistics <= 0 {
                fixed_order(&part, &set)
            } else {
                // Against the first row it runs once of, that row's values set in it, as the
                // reference orders each pattern it runs (`OpExecutorBG.reorder`); else by
                // what is known: which of its variables are set.
                let equal: Vec<Constant> = rewrites.iter().map(|e| (e.variable.clone(), e.term.clone())).collect();
                match self.against_first_row(&part, &set, triples, &order, conjuncts, &equal) {
                    Some((part, set)) => self.counted(&part, graphs, &set)?,
                    None => self.counted(&part, graphs, &set)?,
                }
            };
            order.extend(within.into_iter().map(|k| rest[piece.start + k]));
            rest_triples[piece].iter().for_each(|t| bind_all(t, &mut set));
        }
        // A triple of a `GRAPH ?g` binds `?g` until one has: none is a check before that.
        let graph_set = match &self.graph {
            Some(NamedNodePattern::Variable(g)) => outer.contains(g),
            _ => true,
        };
        if rewrites.is_empty() && graph_set {
            let seeds = triples.iter().filter(|t| seeded(t)).count();
            order = checks_first(triples, order, seeds, outer, &self.existence);
        }
        Ok((order, rewrites))
    }

    /// The cheapest order of `triples` found by the counts, as indexes into it.
    /// `part`, the triples of a pattern whose variables in `set` are set
    /// before it, with the values the first such row gives them - found by
    /// running what is before the pattern, and then the triples of `done`
    /// (the pattern's pieces before this one, as indexes into `triples`,
    /// the terms of `equal` in place of their variables and bound after
    /// them, as they are run) under the `conjuncts` they bind the variables
    /// of - and the variables
    /// still set: those whose value no triple can hold. A variable that row
    /// leaves unbound is none (`Substitute.substitute`). `None` when there is
    /// no such row, or it is not looked for.
    fn against_first_row(
        &self,
        part: &[TriplePattern],
        set: &HashSet<Variable>,
        triples: &[TriplePattern],
        done: &[usize],
        conjuncts: &[Expression],
        equal: &[Constant],
    ) -> Option<(Vec<TriplePattern>, HashSet<Variable>)> {
        if !self.probing() || !part.iter().any(|t| set.iter().any(|v| mentions(t, v))) {
            return None;
        }
        let then = done
            .iter()
            .map(|&i| GraphPattern::Bgp { patterns: vec![substitute(&triples[i], equal)] })
            .reduce(|left, right| GraphPattern::Lateral { left: Box::new(left), right: Box::new(right) });
        let then = then.map(|mut chain| {
            for (variable, term) in equal {
                let expression = match term {
                    TermPattern::NamedNode(n) => Expression::NamedNode(n.clone()),
                    TermPattern::Literal(l) => Expression::Literal(l.clone()),
                    _ => continue,
                };
                chain = GraphPattern::Extend { inner: Box::new(chain), variable: variable.clone(), expression };
            }
            let applies = |c: &&Expression| {
                let mut bound = true;
                walk::expression_variables(c, &mut |v| bound &= set.contains(v));
                bound
            };
            match conjuncts.iter().filter(applies).cloned().reduce(|a, b| Expression::And(Box::new(a), Box::new(b))) {
                Some(expr) => GraphPattern::Filter { expr, inner: Box::new(chain) },
                None => chain,
            }
        });
        let row = self.first_row(then)?;
        let (mut constants, mut still) = (Vec::new(), HashSet::new());
        for v in set {
            match row.get(v) {
                Some(oxrdf::Term::NamedNode(n)) => constants.push((v.clone(), TermPattern::NamedNode(n.clone()))),
                Some(oxrdf::Term::Literal(l)) => constants.push((v.clone(), TermPattern::Literal(l.clone()))),
                Some(_) => {
                    still.insert(v.clone());
                }
                None => {}
            }
        }
        Some((part.iter().map(|t| substitute(t, &constants)).collect(), still))
    }

    fn counted(&mut self, triples: &[TriplePattern], graphs: &[u64], outer: &HashSet<Variable>) -> crate::Result<Vec<usize>> {
        if !self.counts.contains_key(graphs) {
            let kept = self.dataset.bg.planning().counts.lock().unwrap_or_else(|e| e.into_inner()).get(graphs).cloned();
            let counts = match kept {
                Some(counts) => counts,
                None => Counts::new(self.dataset, graphs, self.statistics)?,
            };
            self.counts.insert(graphs.to_vec(), counts);
        }
        let counts = self.counts.get_mut(graphs).expect("inserted");
        let totals = counts.totals;
        let mut shapes = Vec::with_capacity(triples.len());
        for t in triples {
            shapes.push(counts.shape(self.dataset, t, outer)?);
        }
        let n = triples.len();
        let mut best: Vec<usize> = (0..n).collect();
        let mut best_cost = f64::INFINITY;
        for start in 0..n {
            let (order, cost) = greedy(triples, &shapes, &totals, start, outer);
            if start == 0 || cost < best_cost * (1.0 - TIE) {
                best = order;
                best_cost = cost;
            }
        }
        Ok(best)
    }
}

/// A variable a filter equates with a term, put in its place: in `triples`,
/// and bound to the term after the first `after` triples of the order.
struct Equal {
    after: usize,
    triples: Vec<usize>,
    variable: Variable,
    term: TermPattern,
}

/// Whether `t` can hold `term` wherever it has `variable`: an IRI anywhere,
/// a literal only as an object.
fn holds(t: &TriplePattern, variable: &Variable, term: &TermPattern) -> bool {
    fn at(t: &TermPattern, variable: &Variable, term: &TermPattern, subject: bool) -> bool {
        match t {
            TermPattern::Variable(v) if v == variable => !subject || matches!(term, TermPattern::NamedNode(_)),
            TermPattern::Triple(inner) => holds(inner, variable, term),
            _ => true,
        }
    }
    let predicate = match &t.predicate {
        NamedNodePattern::Variable(v) if v == variable => matches!(term, TermPattern::NamedNode(_)),
        _ => true,
    };
    predicate && at(&t.subject, variable, term, true) && at(&t.object, variable, term, false)
}

/// The reference's `MinusJoin`: Jena's `(join (minus A B) C)` - `C` after a
/// `MINUS`, a filter perhaps over it - is `(minus (join A C) B)` when every
/// variable `B` and `C` share, and every variable of the filter that `C`
/// binds, is bound in every row of `A`. `None` when it is not; else `A` when
/// `C` then runs once a row of it, and none when it is joined on its own.
fn minus_join<'p>(left: &'p GraphPattern, right: &GraphPattern) -> Option<Option<&'p GraphPattern>> {
    let mut l = left;
    let mut filters = Vec::new();
    while let GraphPattern::Filter { expr, inner } = l {
        filters.push(expr);
        l = inner;
    }
    let GraphPattern::Minus { left: a, right: b } = l else { return None };
    if filters.iter().any(|f| has_exists(f)) {
        return None;
    }
    let mut bound = HashSet::new();
    certain(a, &mut bound);
    let in_c = visible(right);
    let mut safe = visible(b).iter().all(|v| !in_c.contains(v) || bound.contains(v));
    for f in &filters {
        walk::expression_variables(f, &mut |v| safe &= !in_c.contains(v) || bound.contains(v));
    }
    if !safe {
        return None;
    }
    Some(linear_join(a, right).then_some(&**a))
}

/// Whether `(minus A B)` has the rows of `(filter (not (exists B)) A)`, so
/// that `B` may be looked up once a row of `A` rather than built whole
/// (OKN's `spoke-genelab/spaceflight-vs-ground-control-60day-deg` built 7
/// million rows of it for a few of `A`'s). In spareval both sides of a
/// `MINUS` start from the row it is handed and an `EXISTS` from the row it
/// checks, which `A`'s row extends; the two agree when some variable is bound
/// in every row of both sides - never disjoint, a row of `B` compatible with
/// one of `A` exactly when it is a row of `B` from it - and every variable of
/// `A` that `B` names is bound in every row of `B`, by the pattern under each
/// filter that reads it ([`settled`]): what `A` sets in `B` then only narrows
/// `B` to its compatible rows.
fn minus_as_not_exists(a: &GraphPattern, b: &GraphPattern) -> bool {
    let (mut in_a, mut in_b) = (HashSet::new(), HashSet::new());
    certain(a, &mut in_a);
    certain(b, &mut in_b);
    if !in_a.iter().any(|v| in_b.contains(v)) {
        return false;
    }
    let shown = visible(a);
    let mut named = true;
    walk::variables(b, &mut |v| named &= !shown.contains(v) || in_b.contains(v));
    named && settled(b, &shown)
}

/// Whether `p` is triples, paths, joins, unions and graphs under filters
/// each of which reads, of the variables in `shown`, only those bound in
/// every row of the pattern it is over.
fn settled(p: &GraphPattern, shown: &HashSet<Variable>) -> bool {
    match p {
        GraphPattern::Bgp { .. } | GraphPattern::Path { .. } => true,
        GraphPattern::Join { left, right } | GraphPattern::Lateral { left, right } | GraphPattern::Union { left, right } => {
            settled(left, shown) && settled(right, shown)
        }
        GraphPattern::Graph { inner, .. } => settled(inner, shown),
        GraphPattern::Filter { expr, inner } => {
            let mut bound = HashSet::new();
            certain(inner, &mut bound);
            let mut read = true;
            walk::expression_variables(expr, &mut |v| read &= !shown.contains(v) || bound.contains(v));
            read && settled(inner, shown)
        }
        _ => false,
    }
}

/// `NOT EXISTS { p }`.
fn not_exists(p: GraphPattern) -> Expression {
    Expression::Not(Box::new(Expression::Exists(Box::new(p))))
}

/// `left`, `(filter F (minus A B))` of a [`minus_join`], made
/// `(filter F A)` when the `MINUS` is a `NOT EXISTS` ([`minus_as_not_exists`]):
/// its `B`, else `None` and `left` as it was.
fn take_minus_right(left: &mut GraphPattern) -> Option<GraphPattern> {
    match left {
        GraphPattern::Filter { inner, .. } => take_minus_right(inner),
        GraphPattern::Minus { left: a, right: b } if minus_as_not_exists(a, b) => {
            let b = std::mem::take(&mut **b);
            *left = std::mem::take(&mut **a);
            Some(b)
        }
        _ => None,
    }
}

/// `(filter F A)` of `left`, `(filter F (minus A B))`: what a pattern the
/// reference's `MinusJoin` puts after `A` runs once a row of.
fn minus_left(left: &GraphPattern) -> GraphPattern {
    match left {
        GraphPattern::Filter { expr, inner } => GraphPattern::Filter { expr: expr.clone(), inner: Box::new(minus_left(inner)) },
        GraphPattern::Minus { left, .. } => (**left).clone(),
        other => other.clone(),
    }
}

/// Jena's `TransformFilterPlacement` of the filter `conjuncts` into `p`, as
/// it places them after `TransformJoinStrategy` (a sequence is a `LATERAL`
/// by then, a join one it hashes): `p` with each pushed down as far as Jena pushes it, and
/// those it leaves over `p`. Into a pattern of triples, those it binds the
/// variables of (the planner cuts it there); along a sequence, each before
/// the first part once the parts before it bind its variables, else into a
/// part; into each side of another join that binds them all; into the left
/// of an `OPTIONAL`; into a `BIND`'s pattern, or over the `BIND` once it
/// binds them; into each branch of a `UNION`; into a subquery that projects
/// them; over a `VALUES` that binds them. Past anything else, none.
fn place(conjuncts: Vec<Expression>, p: GraphPattern) -> (GraphPattern, Vec<Expression>) {
    if conjuncts.is_empty() {
        return (p, conjuncts);
    }
    let vars = |e: &Expression| {
        let mut out = HashSet::new();
        expression_vars(e, true, &mut out);
        out
    };
    let covered = |e: &Expression, set: &HashSet<Variable>| vars(e).iter().all(|v| set.contains(v));
    match p {
        GraphPattern::Bgp { patterns } if !patterns.is_empty() => {
            let mut set = HashSet::new();
            patterns.iter().for_each(|t| bind_all(t, &mut set));
            let (inside, unplaced): (Vec<Expression>, Vec<Expression>) = conjuncts.into_iter().partition(|e| covered(e, &set));
            (filter_by(inside, GraphPattern::Bgp { patterns }), unplaced)
        }
        GraphPattern::Lateral { left, right } if !marked(&right) => {
            // A sequence: its parts in order.
            let mut parts = Vec::new();
            sequence_parts(*left, &mut parts);
            sequence_parts(*right, &mut parts);
            let (mut remaining, mut scope, mut done) = (conjuncts, HashSet::new(), None::<GraphPattern>);
            for part in parts {
                if let Some(before) = done.take() {
                    let (now, later): (Vec<Expression>, Vec<Expression>) = remaining.into_iter().partition(|e| covered(e, &scope));
                    remaining = later;
                    done = Some(filter_by(now, before));
                }
                let (part, unplaced) = place(remaining, part);
                remaining = unplaced;
                fixed(&part, &mut scope);
                done = Some(match done {
                    Some(before) => GraphPattern::Lateral { left: Box::new(before), right: Box::new(part) },
                    None => part,
                });
            }
            (done.expect("a sequence has parts"), remaining)
        }
        GraphPattern::Join { left, right } => {
            let (l, r) = (with_fixed(&HashSet::new(), &left), with_fixed(&HashSet::new(), &right));
            let (mut to_left, mut to_right, mut unplaced) = (Vec::new(), Vec::new(), Vec::new());
            for e in conjuncts {
                let (in_left, in_right) = (covered(&e, &l), covered(&e, &r));
                if in_left {
                    to_left.push(e.clone());
                }
                if in_right {
                    to_right.push(e.clone());
                }
                if !in_left && !in_right {
                    unplaced.push(e);
                }
            }
            let left = if to_left.is_empty() { *left } else { placed_always(to_left, *left) };
            let right = if to_right.is_empty() { *right } else { placed_always(to_right, *right) };
            (GraphPattern::Join { left: Box::new(left), right: Box::new(right) }, unplaced)
        }
        GraphPattern::LeftJoin { left, right, expression } => {
            let (left, unplaced) = place(conjuncts, *left);
            (GraphPattern::LeftJoin { left: Box::new(left), right, expression }, unplaced)
        }
        GraphPattern::Filter { expr, inner } => {
            let (inner, unplaced) = place(conjuncts, *inner);
            (GraphPattern::Filter { expr, inner: Box::new(inner) }, unplaced)
        }
        GraphPattern::Extend { inner, variable, expression } => {
            let (inner, remaining) = place(conjuncts, *inner);
            let mut set = with_fixed(&HashSet::new(), &inner);
            set.insert(variable.clone());
            let (wrap, unplaced): (Vec<Expression>, Vec<Expression>) = remaining.into_iter().partition(|e| covered(e, &set));
            (filter_by(wrap, GraphPattern::Extend { inner: Box::new(inner), variable, expression }), unplaced)
        }
        GraphPattern::Union { left, right } => {
            let (left, from_left) = place(conjuncts.clone(), *left);
            let (right, from_right) = place(conjuncts.clone(), *right);
            let unplaced = conjuncts.into_iter().filter(|e| from_left.contains(e) || from_right.contains(e)).collect();
            (GraphPattern::Union { left: Box::new(left), right: Box::new(right) }, unplaced)
        }
        GraphPattern::Project { inner, variables } => {
            let projected: HashSet<Variable> = variables.iter().cloned().collect();
            let (pushed, unplaced): (Vec<Expression>, Vec<Expression>) = conjuncts.into_iter().partition(|e| covered(e, &projected));
            if pushed.is_empty() {
                return (GraphPattern::Project { inner, variables }, unplaced);
            }
            (GraphPattern::Project { inner: Box::new(placed_always(pushed, *inner)), variables }, unplaced)
        }
        GraphPattern::Distinct { inner } => {
            let (inner, unplaced) = place(conjuncts, *inner);
            (GraphPattern::Distinct { inner: Box::new(inner) }, unplaced)
        }
        GraphPattern::Reduced { inner } => {
            let (inner, unplaced) = place(conjuncts, *inner);
            (GraphPattern::Reduced { inner: Box::new(inner) }, unplaced)
        }
        GraphPattern::Values { variables, bindings } => {
            let set: HashSet<Variable> = variables.iter().cloned().collect();
            let (over, unplaced): (Vec<Expression>, Vec<Expression>) = conjuncts.into_iter().partition(|e| covered(e, &set));
            (filter_by(over, GraphPattern::Values { variables, bindings }), unplaced)
        }
        other => (other, conjuncts),
    }
}

/// Whether a `BIND` of `e` gives its variable a value in every row, each of
/// which has one for the variables in `bound`. An expression that may be an
/// error does not, nor what may be an empty slot of a sequence.
fn sure(e: &Expression, bound: &HashSet<Variable>) -> bool {
    match e {
        Expression::NamedNode(_) | Expression::Literal(_) | Expression::Bound(_) | Expression::Exists(_) => true,
        Expression::Variable(v) => bound.contains(v),
        Expression::Coalesce(list) => list.iter().any(|e| sure(e, bound)),
        _ => false,
    }
}

/// The variables a part of `p` may leave unbound where Jena takes them for
/// bound, and another part of `p` binds: an empty slot, an `UNDEF` in a
/// `VALUES`, a `BIND` of an error, what a subquery selects or groups by and
/// does not bind. A filter that reads one is of the row all of `p` gives
/// (rdf-undef §3): placed after the part that leaves it so, it would read the
/// variable unbound.
fn bound_late(p: &GraphPattern) -> HashSet<Variable> {
    /// How many parts of `p` bind each variable seen outside it, and whether one may leave it unbound.
    fn count(p: &GraphPattern, parts: &mut HashMap<Variable, (u32, bool)>) {
        super::limits::step();
        let mut one = |v: &Variable| parts.entry(v.clone()).or_default().0 += 1;
        match p {
            GraphPattern::Bgp { patterns } => {
                let mut bound = HashSet::new();
                patterns.iter().for_each(|t| bind_all(t, &mut bound));
                bound.iter().for_each(one);
            }
            GraphPattern::Path { .. } => with_fixed(&HashSet::new(), p).iter().for_each(one),
            GraphPattern::Values { variables, bindings } => {
                for (i, v) in variables.iter().enumerate() {
                    let part = parts.entry(v.clone()).or_default();
                    *part = (part.0 + 1, part.1 || bindings.iter().any(|row| row[i].is_none()));
                }
            }
            GraphPattern::Join { left, right }
            | GraphPattern::Lateral { left, right }
            | GraphPattern::Union { left, right }
            | GraphPattern::LeftJoin { left, right, .. } => {
                count(left, parts);
                count(right, parts);
            }
            GraphPattern::Minus { left, .. } => count(left, parts),
            GraphPattern::Filter { inner, .. }
            | GraphPattern::Distinct { inner }
            | GraphPattern::Reduced { inner }
            | GraphPattern::Slice { inner, .. }
            | GraphPattern::OrderBy { inner, .. }
            | GraphPattern::Service { inner, .. } => count(inner, parts),
            GraphPattern::Graph { name, inner } => {
                if let NamedNodePattern::Variable(v) = name {
                    one(v);
                }
                count(inner, parts);
            }
            GraphPattern::Extend { inner, variable, expression } => {
                let mut bound = HashSet::new();
                if !matches!(expression, Expression::NamedNode(_) | Expression::Literal(_)) {
                    certain(inner, &mut bound);
                }
                let part = parts.entry(variable.clone()).or_default();
                *part = (part.0 + 1, part.1 || !sure(expression, &bound));
                count(inner, parts);
            }
            GraphPattern::Project { inner, variables } => {
                let (mut within, mut bound) = (HashMap::new(), HashSet::new());
                count(inner, &mut within);
                certain(inner, &mut bound);
                for v in variables {
                    let (n, unsure) = within.remove(v).unwrap_or((1, true));
                    let whole = parts.entry(v.clone()).or_default();
                    *whole = (whole.0 + n, whole.1 || unsure || !bound.contains(v));
                }
            }
            GraphPattern::Group { inner, variables, aggregates } => {
                let mut bound = HashSet::new();
                certain(inner, &mut bound);
                for v in variables.iter().chain(aggregates.iter().map(|(v, _)| v)) {
                    let part = parts.entry(v.clone()).or_default();
                    *part = (part.0 + 1, part.1 || !bound.contains(v));
                }
            }
        }
    }
    let mut parts = HashMap::new();
    count(p, &mut parts);
    parts.into_iter().filter(|(_, (n, unsure))| *n > 1 && *unsure).map(|(v, _)| v).collect()
}

/// `p` with `conjuncts` placed into it, and those left over around it
/// (`transformOpAlways`).
fn placed_always(conjuncts: Vec<Expression>, p: GraphPattern) -> GraphPattern {
    let (p, unplaced) = place(conjuncts, p);
    filter_by(unplaced, p)
}

/// `p` under a filter of `conjuncts`, if there are any.
fn filter_by(conjuncts: Vec<Expression>, p: GraphPattern) -> GraphPattern {
    match conjuncts.into_iter().reduce(|a, b| Expression::And(Box::new(a), Box::new(b))) {
        Some(expr) => match p {
            // Filters over a filter are one (`OpFilter.filterBy`), its own conjuncts first.
            GraphPattern::Filter { expr: inner_expr, inner } => {
                GraphPattern::Filter { expr: Expression::And(Box::new(inner_expr), Box::new(expr)), inner }
            }
            p => GraphPattern::Filter { expr, inner: Box::new(p) },
        },
        None => p,
    }
}

/// The parts of a sequence: `p`'s, if it is one (`OpSequence.create`
/// flattens one into another), else `p`.
fn sequence_parts(p: GraphPattern, out: &mut Vec<GraphPattern>) {
    match p {
        GraphPattern::Lateral { left, right } if !marked(&right) => {
            sequence_parts(*left, out);
            sequence_parts(*right, out);
        }
        other => out.push(other),
    }
}

pub(super) fn has_exists(e: &Expression) -> bool {
    match e {
        Expression::Exists(_) => true,
        Expression::Or(a, b)
        | Expression::And(a, b)
        | Expression::Equal(a, b)
        | Expression::SameTerm(a, b)
        | Expression::Greater(a, b)
        | Expression::GreaterOrEqual(a, b)
        | Expression::Less(a, b)
        | Expression::LessOrEqual(a, b)
        | Expression::Add(a, b)
        | Expression::Subtract(a, b)
        | Expression::Multiply(a, b)
        | Expression::Divide(a, b) => has_exists(a) || has_exists(b),
        Expression::In(a, list) => has_exists(a) || list.iter().any(has_exists),
        Expression::UnaryPlus(a) | Expression::UnaryMinus(a) | Expression::Not(a) => has_exists(a),
        Expression::If(a, b, c) => has_exists(a) || has_exists(b) || has_exists(c),
        Expression::Coalesce(list) | Expression::FunctionCall(_, list) => list.iter().any(has_exists),
        Expression::NamedNode(_) | Expression::Literal(_) | Expression::Variable(_) | Expression::Bound(_) => false,
    }
}

/// The variables in scope in `p`.
pub(super) fn visible(p: &GraphPattern) -> HashSet<Variable> {
    let mut out = HashSet::new();
    p.on_in_scope_variable(|v| {
        out.insert(v.clone());
    });
    out
}

/// The variables bound in every row of `p`, as far as can be told without
/// running it (the reference's `MinusJoin.boundVars`): not a `BIND`'s, which
/// an error leaves unbound, nor a `VALUES` variable some row leaves undefined.
pub(super) fn certain(p: &GraphPattern, out: &mut HashSet<Variable>) {
    match p {
        GraphPattern::Bgp { .. } | GraphPattern::Path { .. } => fixed(p, out),
        GraphPattern::Join { left, right } | GraphPattern::Lateral { left, right } => {
            certain(left, out);
            certain(right, out);
        }
        GraphPattern::LeftJoin { left, .. } | GraphPattern::Minus { left, .. } => certain(left, out),
        GraphPattern::Union { left, right } => {
            let (mut a, mut b) = (HashSet::new(), HashSet::new());
            certain(left, &mut a);
            certain(right, &mut b);
            out.extend(a.intersection(&b).cloned());
        }
        GraphPattern::Graph { name, inner } => {
            certain(inner, out);
            if let NamedNodePattern::Variable(v) = name {
                out.insert(v.clone());
            }
        }
        GraphPattern::Project { inner, variables } => {
            let mut all = HashSet::new();
            certain(inner, &mut all);
            out.extend(variables.iter().filter(|v| all.contains(*v)).cloned());
        }
        GraphPattern::Group { inner, variables, .. } => {
            let mut all = HashSet::new();
            certain(inner, &mut all);
            out.extend(variables.iter().filter(|v| all.contains(*v)).cloned());
        }
        GraphPattern::Values { variables, bindings } => {
            out.extend(
                variables
                    .iter()
                    .enumerate()
                    .filter(|(i, _)| !bindings.is_empty() && bindings.iter().all(|row| row[*i].is_some()))
                    .map(|(_, v)| v.clone()),
            );
        }
        GraphPattern::Filter { inner, .. }
        | GraphPattern::Extend { inner, .. }
        | GraphPattern::Distinct { inner }
        | GraphPattern::Reduced { inner }
        | GraphPattern::Slice { inner, .. }
        | GraphPattern::OrderBy { inner, .. } => certain(inner, out),
        GraphPattern::Service { .. } => {}
    }
}

/// Jena's `TransformMergeBGPs`: patterns of triples joined are one pattern.
/// So are two that only a filter stood between, after something else of the
/// group - `(join (join X t1) t2)` - as Jena's algebra makes them, the
/// group's filters taken out first (`AlgebraGenerator.prepareGroup`).
fn merge_bgps(p: &mut GraphPattern) {
    if let GraphPattern::Join { left, right } = p {
        merge_bgps(left);
        merge_bgps(right);
        let GraphPattern::Bgp { patterns: r } = &mut **right else { return };
        match &mut **left {
            GraphPattern::Bgp { patterns: l } => {
                let mut patterns = std::mem::take(l);
                patterns.append(r);
                *p = GraphPattern::Bgp { patterns };
            }
            GraphPattern::Join { right: before, .. } if matches!(**before, GraphPattern::Bgp { .. }) => {
                if let GraphPattern::Bgp { patterns: l } = &mut **before {
                    l.append(r);
                }
                *p = std::mem::take(&mut **left);
            }
            _ => {}
        }
    }
}

/// `p` below the modifiers that let a row through to it (Jena's `effectiveOp`).
fn effective(mut p: &GraphPattern) -> &GraphPattern {
    loop {
        match p {
            GraphPattern::Project { inner, .. }
            | GraphPattern::Distinct { inner }
            | GraphPattern::Reduced { inner }
            | GraphPattern::Graph { inner, .. }
            | GraphPattern::Service { inner, .. } => p = inner,
            other => return other,
        }
    }
}

/// Whether Jena runs `right` once a row of `left` (`JoinClassifier.isLinear`):
/// neither side holds a `MINUS`; `right`, below the modifiers that let a row
/// through, is not a `BIND`, a group, a slice, an order or a `LATERAL` (not a
/// sequence: [`opaque`]); the two are not both tables; and what `right`
/// leaves unbound, filters on or binds by an expression is not what `left`
/// binds. Asked of the patterns as written ([`prepare`]): a filter placed
/// later changes none of Jena's answers.
fn linear_join(left: &GraphPattern, right: &GraphPattern) -> bool {
    let (left, right) = (effective(left), effective(right));
    if has_minus(left) || has_minus(right) {
        return false;
    }
    if matches!(right, GraphPattern::Extend { .. } | GraphPattern::Group { .. } | GraphPattern::Slice { .. } | GraphPattern::OrderBy { .. })
        || opaque(right)
    {
        return false;
    }
    if is_table(left) && is_table(right) {
        return false;
    }
    let (l, r) = (Usage::of(left), Usage::of(right));
    if r.filter_only.iter().any(|v| l.defines.contains(v) || l.opt.contains(v)) {
        return false;
    }
    let left_opt: HashSet<&Variable> = l.opt.iter().filter(|v| !l.defines.contains(*v)).collect();
    let right_only = |set: &HashSet<Variable>| set.iter().filter(|v| !r.defines.contains(*v)).cloned().collect::<Vec<_>>();
    let unfixed_opt = right_only(&r.opt);
    if unfixed_opt.iter().any(|v| l.defines.contains(v) || left_opt.contains(v)) {
        return false;
    }
    if right_only(&r.filter).iter().any(|v| l.defines.contains(v)) {
        return false;
    }
    !right_only(&r.assign).iter().any(|v| l.defines.contains(v)) && takes(right, &visible(left))
}

/// Whether `p`, run once a row that has values for variables of `given`, gives
/// the rows it has on its own that agree with that row, as a join does. Jena's
/// classifiers do not ask it. An `OPTIONAL` whose left side may leave such a
/// variable to its right finds no match for the row's value, and gives a row
/// where on its own it has a match, with another. The sides of a `MINUS` have
/// the row's values both, and share a variable where on their own they may not.
/// A `BIND` sets its variable, whatever the row has for it, but that of a
/// member of a sequence ([`super::seq::GET`]), which is compared with it, and
/// reads the row's value for a variable that has none yet where it is.
fn takes(p: &GraphPattern, given: &HashSet<Variable>) -> bool {
    super::limits::step();
    if given.is_empty() {
        return true;
    }
    // Whether every variable of `given` that `right` and `e` mention is one each row of `left` binds.
    let bound_by = |left: &GraphPattern, right: &GraphPattern, e: Option<&Expression>| {
        let mut bound = HashSet::new();
        certain(left, &mut bound);
        let mut all = true;
        let mut read = |v: &Variable| all &= !given.contains(v) || bound.contains(v);
        walk::variables(right, &mut read);
        if let Some(e) = e {
            walk::expression_variables(e, &mut read);
        }
        all
    };
    match p {
        GraphPattern::Bgp { .. } | GraphPattern::Path { .. } | GraphPattern::Values { .. } => true,
        GraphPattern::Join { left, right } | GraphPattern::Union { left, right } => takes(left, given) && takes(right, given),
        // The right side has what each row of the left binds from that row.
        GraphPattern::Lateral { left, right } => {
            let mut bound = HashSet::new();
            certain(left, &mut bound);
            takes(left, given) && takes(right, &given.difference(&bound).cloned().collect())
        }
        GraphPattern::LeftJoin { left, right, expression } => {
            takes(left, given) && takes(right, given) && bound_by(left, right, expression.as_ref())
        }
        GraphPattern::Minus { left, right } => {
            let (mut a, mut b) = (HashSet::new(), HashSet::new());
            certain(left, &mut a);
            certain(right, &mut b);
            !a.is_disjoint(&b) && takes(left, given) && takes(right, given) && bound_by(left, right, None)
        }
        GraphPattern::Project { inner, variables } => {
            let within = variables.iter().filter(|v| given.contains(*v)).cloned().collect();
            takes(inner, &within)
        }
        GraphPattern::Extend { inner, variable, expression } => {
            let member = matches!(expression, Expression::FunctionCall(Function::Custom(f), _) if f.as_str() == super::seq::GET);
            let own = bound_by(inner, &GraphPattern::default(), Some(expression));
            own && (member || !given.contains(variable)) && takes(inner, given)
        }
        GraphPattern::Filter { inner, .. }
        | GraphPattern::Graph { inner, .. }
        | GraphPattern::Group { inner, .. }
        | GraphPattern::Distinct { inner }
        | GraphPattern::Reduced { inner }
        | GraphPattern::Slice { inner, .. }
        | GraphPattern::OrderBy { inner, .. }
        | GraphPattern::Service { inner, .. } => takes(inner, given),
    }
}

/// Whether Jena runs `OPTIONAL { right }` once a row of `left`
/// (`LeftJoinClassifier.isLinear`): `right` is not a subquery's modifier
/// (a projection, `DISTINCT`, a slice, an order) or a `LATERAL`; it filters
/// on no variable it does not bind; and none of `left`'s variables is one
/// `right` may leave unbound or filters on, nor does `right` bind one by an
/// expression of what it does not bind.
fn linear_left_join(left: &GraphPattern, right: &GraphPattern) -> bool {
    linear_left_join_of(left, right, &Usage::of(right))
}

/// [`linear_left_join`], how `right` uses its variables found already: found
/// again at each level, as [`Usage::visit`] asks at each, an `OPTIONAL` in an
/// `OPTIONAL` took twice as long to plan for each one around it.
fn linear_left_join_of(left: &GraphPattern, right: &GraphPattern, r: &Usage) -> bool {
    if matches!(
        right,
        GraphPattern::Project { .. }
            | GraphPattern::Distinct { .. }
            | GraphPattern::Reduced { .. }
            | GraphPattern::Slice { .. }
            | GraphPattern::OrderBy { .. }
    ) || opaque(right)
    {
        return false;
    }
    if !r.filter_only.is_empty() {
        return false;
    }
    let seen = visible(left);
    if r.opt.iter().chain(&r.filter).any(|v| seen.contains(v)) {
        return false;
    }
    r.assign.iter().all(|v| r.defines.contains(v))
}

/// Whether `p` is a table to Jena (`JoinClassifier.getBasis`): a `VALUES`,
/// an empty group (Jena's unit table), or what is made of tables only.
fn is_table(p: &GraphPattern) -> bool {
    match p {
        GraphPattern::Values { .. } => true,
        GraphPattern::Bgp { patterns } => patterns.is_empty(),
        GraphPattern::Path { .. } => false,
        GraphPattern::Join { left, right }
        | GraphPattern::LeftJoin { left, right, .. }
        | GraphPattern::Union { left, right }
        | GraphPattern::Minus { left, right }
        | GraphPattern::Lateral { left, right } => is_table(left) && is_table(right),
        GraphPattern::Filter { inner, .. }
        | GraphPattern::Extend { inner, .. }
        | GraphPattern::Graph { inner, .. }
        | GraphPattern::Project { inner, .. }
        | GraphPattern::Distinct { inner }
        | GraphPattern::Reduced { inner }
        | GraphPattern::Slice { inner, .. }
        | GraphPattern::OrderBy { inner, .. }
        | GraphPattern::Group { inner, .. }
        | GraphPattern::Service { inner, .. } => is_table(inner),
    }
}

/// How a pattern uses its variables, as Jena's `VarFinder` tells it to the
/// join classifiers: those every solution binds, those some may leave
/// unbound, those its filters mention (and of them, those nothing in it
/// binds), and those its `BIND` expressions read.
#[derive(Default)]
struct Usage {
    defines: HashSet<Variable>,
    opt: HashSet<Variable>,
    filter: HashSet<Variable>,
    filter_only: HashSet<Variable>,
    assign: HashSet<Variable>,
}

impl Usage {
    fn of(p: &GraphPattern) -> Usage {
        let mut u = Usage::default();
        u.visit(p);
        u
    }

    fn add(&mut self, u: Usage) {
        self.defines.extend(u.defines);
        self.opt.extend(u.opt);
        self.filter.extend(u.filter);
        self.filter_only.extend(u.filter_only);
        self.assign.extend(u.assign);
    }

    fn visit(&mut self, p: &GraphPattern) {
        super::limits::step();
        match p {
            // Every variable of a triple is bound by it.
            GraphPattern::Bgp { patterns } => patterns.iter().for_each(|t| bind_all(t, &mut self.defines)),
            GraphPattern::Path { subject, object, .. } => {
                for t in [subject, object] {
                    match t {
                        TermPattern::Variable(v) => {
                            self.defines.insert(v.clone());
                        }
                        TermPattern::Triple(t) => bind_all(t, &mut self.defines),
                        _ => {}
                    }
                }
            }
            GraphPattern::Join { left, right } | GraphPattern::Lateral { left, right } => {
                self.add(Usage::of(left));
                self.add(Usage::of(right));
            }
            GraphPattern::LeftJoin { left, right, expression } => {
                let mut r = Usage::of(right);
                if linear_left_join_of(left, right, &r) {
                    // Jena has made it an `OpConditional` by then, its condition a filter on the right.
                    if let Some(e) = expression {
                        r.expression(e, None);
                    }
                    self.left_join(Usage::of(left), r, None);
                } else {
                    self.left_join(Usage::of(left), r, expression.as_ref());
                }
            }
            GraphPattern::Minus { left, right } => {
                self.add(Usage::of(left));
                let r = Usage::of(right);
                for v in r.filter_only {
                    if !self.defines.contains(&v) {
                        self.filter_only.insert(v);
                    }
                }
                self.filter.extend(r.defines);
                self.filter.extend(r.opt);
                self.filter.extend(r.filter);
                self.filter.extend(r.assign);
            }
            GraphPattern::Union { left, right } => {
                let (a, b) = (Usage::of(left), Usage::of(right));
                self.defines.extend(a.defines.intersection(&b.defines).cloned());
                self.opt.extend(a.defines.symmetric_difference(&b.defines).cloned());
                for u in [a, b] {
                    self.opt.extend(u.opt);
                    self.filter.extend(u.filter);
                    self.filter_only.extend(u.filter_only);
                    self.assign.extend(u.assign);
                }
            }
            GraphPattern::Graph { name, inner } => {
                if let NamedNodePattern::Variable(v) = name {
                    self.defines.insert(v.clone());
                }
                self.visit(inner);
            }
            GraphPattern::Filter { expr, inner } => {
                self.visit(inner);
                self.expression(expr, None);
            }
            GraphPattern::Extend { inner, variable, expression } => {
                self.visit(inner);
                if self.likely(expression) {
                    self.defines.insert(variable.clone());
                } else {
                    self.opt.insert(variable.clone());
                }
                expression_vars(expression, false, &mut self.assign);
            }
            GraphPattern::Values { variables, bindings } => {
                for (i, v) in variables.iter().enumerate() {
                    if bindings.iter().all(|row| row[i].is_some()) {
                        self.defines.insert(v.clone());
                    } else {
                        self.opt.insert(v.clone());
                    }
                }
            }
            GraphPattern::Project { inner, variables } => {
                let mut u = Usage::of(inner);
                let keep = |set: &mut HashSet<Variable>| set.retain(|v| variables.contains(v));
                keep(&mut u.defines);
                keep(&mut u.opt);
                keep(&mut u.filter);
                keep(&mut u.filter_only);
                keep(&mut u.assign);
                self.add(u);
            }
            GraphPattern::Distinct { inner }
            | GraphPattern::Reduced { inner }
            | GraphPattern::Slice { inner, .. }
            | GraphPattern::OrderBy { inner, .. }
            | GraphPattern::Service { inner, .. } => self.add(Usage::of(inner)),
            // An aggregate's variable is bound by the `BIND` over the group (spargebra's, as Jena's).
            GraphPattern::Group { variables, .. } => self.defines.extend(variables.iter().cloned()),
        }
    }

    fn left_join(&mut self, left: Usage, right: Usage, expression: Option<&Expression>) {
        let left_defines = left.defines.clone();
        self.add(left);
        let right_defines = right.defines.clone();
        self.opt.extend(right.defines);
        self.opt.extend(right.opt);
        self.filter.extend(right.filter);
        self.filter_only.extend(right.filter_only);
        self.assign.extend(right.assign);
        self.opt.retain(|v| !left_defines.contains(v));
        if let Some(e) = expression {
            self.expression(e, Some(&right_defines));
        }
    }

    /// A filter's expression: its variables, and those of them nothing binds.
    fn expression(&mut self, e: &Expression, also: Option<&HashSet<Variable>>) {
        let mut vars = HashSet::new();
        expression_vars(e, true, &mut vars);
        for v in vars {
            if !self.defines.contains(&v) && !also.is_some_and(|a| a.contains(&v)) {
                self.filter_only.insert(v.clone());
            }
            self.filter.insert(v);
        }
    }

    /// Whether a `BIND` of `e` binds its variable, as Jena guesses it
    /// (`isLikelyToBeDefined`): a constant, `BOUND`, a variable bound, or a
    /// function of such - `COALESCE` of any one.
    fn likely(&self, e: &Expression) -> bool {
        match e {
            Expression::NamedNode(_) | Expression::Literal(_) | Expression::Bound(_) | Expression::Exists(_) => true,
            Expression::Variable(v) => self.defines.contains(v),
            Expression::Coalesce(list) => list.iter().any(|e| self.likely(e)),
            Expression::FunctionCall(_, list) => list.iter().all(|e| self.likely(e)),
            Expression::Or(a, b)
            | Expression::And(a, b)
            | Expression::Equal(a, b)
            | Expression::SameTerm(a, b)
            | Expression::Greater(a, b)
            | Expression::GreaterOrEqual(a, b)
            | Expression::Less(a, b)
            | Expression::LessOrEqual(a, b)
            | Expression::Add(a, b)
            | Expression::Subtract(a, b)
            | Expression::Multiply(a, b)
            | Expression::Divide(a, b) => self.likely(a) && self.likely(b),
            Expression::In(a, list) => self.likely(a) && list.iter().all(|e| self.likely(e)),
            Expression::UnaryPlus(a) | Expression::UnaryMinus(a) | Expression::Not(a) => self.likely(a),
            Expression::If(a, b, c) => self.likely(a) && self.likely(b) && self.likely(c),
        }
    }
}

/// The variables `e` mentions, as Jena's `ExprVars` gives them: with those
/// in scope in its `EXISTS` patterns, or (`exists` false) without them.
pub(super) fn expression_vars(e: &Expression, exists: bool, out: &mut HashSet<Variable>) {
    match e {
        Expression::Variable(v) | Expression::Bound(v) => {
            out.insert(v.clone());
        }
        Expression::Exists(p) => {
            if exists {
                out.extend(visible(p));
            }
        }
        Expression::NamedNode(_) | Expression::Literal(_) => {}
        Expression::Or(a, b)
        | Expression::And(a, b)
        | Expression::Equal(a, b)
        | Expression::SameTerm(a, b)
        | Expression::Greater(a, b)
        | Expression::GreaterOrEqual(a, b)
        | Expression::Less(a, b)
        | Expression::LessOrEqual(a, b)
        | Expression::Add(a, b)
        | Expression::Subtract(a, b)
        | Expression::Multiply(a, b)
        | Expression::Divide(a, b) => {
            expression_vars(a, exists, out);
            expression_vars(b, exists, out);
        }
        Expression::In(a, list) => {
            expression_vars(a, exists, out);
            list.iter().for_each(|e| expression_vars(e, exists, out));
        }
        Expression::UnaryPlus(a) | Expression::UnaryMinus(a) | Expression::Not(a) => expression_vars(a, exists, out),
        Expression::If(a, b, c) => {
            expression_vars(a, exists, out);
            expression_vars(b, exists, out);
            expression_vars(c, exists, out);
        }
        Expression::Coalesce(list) | Expression::FunctionCall(_, list) => list.iter().for_each(|e| expression_vars(e, exists, out)),
    }
}

fn has_minus(p: &GraphPattern) -> bool {
    match p {
        GraphPattern::Minus { .. } => true,
        GraphPattern::Join { left, right }
        | GraphPattern::LeftJoin { left, right, .. }
        | GraphPattern::Union { left, right }
        | GraphPattern::Lateral { left, right } => has_minus(left) || has_minus(right),
        GraphPattern::Filter { inner, .. }
        | GraphPattern::Graph { inner, .. }
        | GraphPattern::Extend { inner, .. }
        | GraphPattern::OrderBy { inner, .. }
        | GraphPattern::Group { inner, .. }
        | GraphPattern::Project { inner, .. }
        | GraphPattern::Distinct { inner }
        | GraphPattern::Reduced { inner }
        | GraphPattern::Slice { inner, .. }
        | GraphPattern::Service { inner, .. } => has_minus(inner),
        GraphPattern::Bgp { .. } | GraphPattern::Path { .. } | GraphPattern::Values { .. } => false,
    }
}

/// `outer` and the variables every solution of `p` binds.
fn with_fixed(outer: &HashSet<Variable>, p: &GraphPattern) -> HashSet<Variable> {
    let mut set = outer.clone();
    fixed(p, &mut set);
    set
}

/// The variables every solution of `p` binds - those of its first row, which
/// the reference sets in what it orders after `p`; of a `VALUES`, those its
/// first row binds.
fn fixed(p: &GraphPattern, out: &mut HashSet<Variable>) {
    fn term(t: &TermPattern, out: &mut HashSet<Variable>) {
        match t {
            TermPattern::Variable(v) => {
                out.insert(v.clone());
            }
            TermPattern::Triple(t) => bind_all(t, out),
            _ => {}
        }
    }
    match p {
        GraphPattern::Bgp { patterns } => patterns.iter().for_each(|t| bind_all(t, out)),
        GraphPattern::Path { subject, object, .. } => {
            term(subject, out);
            term(object, out);
        }
        GraphPattern::Join { left, right } | GraphPattern::Lateral { left, right } => {
            fixed(left, out);
            fixed(right, out);
        }
        GraphPattern::LeftJoin { left, .. } | GraphPattern::Minus { left, .. } => fixed(left, out),
        GraphPattern::Union { left, right } => {
            let (mut a, mut b) = (HashSet::new(), HashSet::new());
            fixed(left, &mut a);
            fixed(right, &mut b);
            out.extend(a.intersection(&b).cloned());
        }
        GraphPattern::Filter { inner, .. }
        | GraphPattern::OrderBy { inner, .. }
        | GraphPattern::Distinct { inner }
        | GraphPattern::Reduced { inner }
        | GraphPattern::Slice { inner, .. }
        | GraphPattern::Service { inner, .. } => fixed(inner, out),
        GraphPattern::Graph { name, inner } => {
            fixed(inner, out);
            if let NamedNodePattern::Variable(v) = name {
                out.insert(v.clone());
            }
        }
        GraphPattern::Extend { inner, variable, .. } => {
            fixed(inner, out);
            out.insert(variable.clone());
        }
        GraphPattern::Values { variables, bindings } => {
            if let Some(row) = bindings.first() {
                out.extend(variables.iter().zip(row).filter(|(_, b)| b.is_some()).map(|(v, _)| v.clone()));
            }
        }
        GraphPattern::Project { inner, variables } => {
            let mut all = HashSet::new();
            fixed(inner, &mut all);
            out.extend(variables.iter().filter(|v| all.contains(*v)).cloned());
        }
        GraphPattern::Group { variables, aggregates, .. } => {
            out.extend(variables.iter().cloned());
            out.extend(aggregates.iter().map(|(v, _)| v.clone()));
        }
    }
}

/// The conjuncts of `e` (Jena's `TransformFilterConjunction`).
pub(super) fn conjuncts_of(e: &Expression, out: &mut Vec<Expression>) {
    match e {
        Expression::And(a, b) => {
            conjuncts_of(a, out);
            conjuncts_of(b, out);
        }
        other => out.push(other.clone()),
    }
}

/// Whether `e` gives the same value each time it is asked (Jena's
/// `ExprLib.isStable`): a filter that does not is not placed.
pub(super) fn stable(e: &Expression) -> bool {
    match e {
        Expression::FunctionCall(Function::Rand | Function::Uuid | Function::StrUuid | Function::BNode, _) => false,
        Expression::Or(a, b)
        | Expression::And(a, b)
        | Expression::Equal(a, b)
        | Expression::SameTerm(a, b)
        | Expression::Greater(a, b)
        | Expression::GreaterOrEqual(a, b)
        | Expression::Less(a, b)
        | Expression::LessOrEqual(a, b)
        | Expression::Add(a, b)
        | Expression::Subtract(a, b)
        | Expression::Multiply(a, b)
        | Expression::Divide(a, b) => stable(a) && stable(b),
        Expression::In(a, list) => stable(a) && list.iter().all(stable),
        Expression::UnaryPlus(a) | Expression::UnaryMinus(a) | Expression::Not(a) => stable(a),
        Expression::If(a, b, c) => stable(a) && stable(b) && stable(c),
        Expression::Coalesce(list) | Expression::FunctionCall(_, list) => list.iter().all(stable),
        Expression::NamedNode(_) | Expression::Literal(_) | Expression::Variable(_) | Expression::Bound(_) | Expression::Exists(_) => true,
    }
}

/// Jena's `TransformFilterPlacement` of a filter's `conjuncts` in a pattern
/// of `triples` (`placeBGP`): the pieces it cuts the pattern into, in the
/// order written - a piece ends with the triple after which a conjunct has
/// every variable it mentions in scope - each with the variables the
/// conjuncts placed there equate with a term (`TransformFilterEquality`).
fn placement(triples: &[TriplePattern], conjuncts: &[Expression]) -> Vec<(Range<usize>, Vec<Constant>)> {
    let mut pending: Vec<(&Expression, HashSet<Variable>)> = conjuncts
        .iter()
        .filter(|e| stable(e))
        .map(|e| {
            let mut vars = HashSet::new();
            walk::expression_variables(e, &mut |v| {
                vars.insert(v.clone());
            });
            (e, vars)
        })
        // A conjunct of no variable goes before every triple, and cuts nothing.
        .filter(|(_, vars)| !vars.is_empty())
        .collect();
    let (mut scope, mut pieces, mut start) = (HashSet::new(), Vec::new(), 0);
    for (k, t) in triples.iter().enumerate() {
        bind_all(t, &mut scope);
        let mut placed = Vec::new();
        pending.retain(|(e, vars)| {
            let here = vars.is_subset(&scope);
            if here {
                placed.push(*e);
            }
            !here
        });
        if !placed.is_empty() {
            let piece = &triples[start..=k];
            // A variable equated twice is the first term (the filter keeps the other test).
            let mut equal: Vec<Constant> = Vec::new();
            for (v, term) in placed.iter().filter_map(|e| equality(e)) {
                if piece.iter().any(|t| mentions(t, &v)) && !equal.iter().any(|(w, _)| *w == v) {
                    equal.push((v, term));
                }
            }
            pieces.push((start..k + 1, equal));
            start = k + 1;
        }
    }
    if start < triples.len() {
        pieces.push((start..triples.len(), Vec::new()));
    }
    pieces
}

/// A variable and the term it is equated with.
type Constant = (Variable, TermPattern);

/// `?v = <iri>`, `?v = "string"` or `sameTerm(?v, term)`, either way round:
/// the variable and the term Jena's `TransformFilterEquality` puts in its
/// place - a literal only when equal values are equal terms.
fn equality(e: &Expression) -> Option<Constant> {
    let (a, b, same_term) = match e {
        Expression::Equal(a, b) => (a, b, false),
        Expression::SameTerm(a, b) => (a, b, true),
        _ => return None,
    };
    let (v, c) = match (&**a, &**b) {
        (Expression::Variable(v), c) | (c, Expression::Variable(v)) => (v, c),
        _ => return None,
    };
    match c {
        Expression::NamedNode(n) => Some((v.clone(), TermPattern::NamedNode(n.clone()))),
        Expression::Literal(l) if same_term || (l.datatype().as_str() == XSD_STRING && l.language().is_none()) => {
            Some((v.clone(), TermPattern::Literal(l.clone())))
        }
        _ => None,
    }
}

/// Jena's `TransformFilterDisjunction`, after `TransformExpandOneOf` (an
/// `IN` of fewer than 250 terms is a disjunction of equalities), where it
/// takes the first disjunction one of whose terms it can set in place of its
/// variable (`TransformFilterEquality`) and can set every one: a filter
/// `?v = <a> || ?v = <b>` over `inner` is `inner` once for each term in turn,
/// the variable bound to it - here a `LATERAL` from a `VALUES` of the terms,
/// whose rows come in the order of Jena's branches (spareval would reorder a
/// `UNION`'s). The filter's other conjuncts filter `inner`. `None` where no
/// disjunction is taken, or one is that mixes other disjuncts in, which Jena
/// makes a branch of their own and this leaves as a filter.
fn disjunction(expr: &Expression, inner: &GraphPattern) -> Option<GraphPattern> {
    let mut conjuncts = Vec::new();
    conjuncts_of(expr, &mut conjuncts);
    let conjuncts: Vec<Expression> = conjuncts.into_iter().map(expand_one_of).collect();
    for (i, c) in conjuncts.iter().enumerate() {
        let mut disjuncts = Vec::new();
        disjuncts_of(c, &mut disjuncts);
        if disjuncts.len() < 2 {
            continue;
        }
        let taken: Vec<Option<Constant>> = disjuncts.iter().map(|d| equality(d).filter(|(v, _)| settable(v, inner))).collect();
        if taken.iter().all(Option::is_none) {
            continue;
        }
        let variable = taken[0].as_ref().map(|(v, _)| v.clone())?;
        let mut bindings = Vec::new();
        for t in taken {
            let (v, term) = t?;
            if v != variable {
                return None;
            }
            // A term said twice is one: the filter keeps a row once.
            let binding = vec![Some(ground_term(&term)?)];
            if !bindings.contains(&binding) {
                bindings.push(binding);
            }
        }
        let rest = conjuncts.iter().enumerate().filter(|(j, _)| *j != i).map(|(_, c)| c.clone());
        let filtered = match rest.reduce(|a, b| Expression::And(Box::new(a), Box::new(b))) {
            Some(expr) => GraphPattern::Filter { expr, inner: Box::new(inner.clone()) },
            None => inner.clone(),
        };
        let terms = GraphPattern::Values { variables: vec![variable], bindings };
        return Some(GraphPattern::Lateral { left: Box::new(terms), right: Box::new(filtered) });
    }
    None
}

/// `t` as `VALUES` holds it, an IRI or a literal.
fn ground_term(t: &TermPattern) -> Option<GroundTerm> {
    match t {
        TermPattern::NamedNode(n) => Some(GroundTerm::NamedNode(n.clone())),
        TermPattern::Literal(l) => Some(GroundTerm::Literal(l.clone())),
        _ => None,
    }
}

/// `IN` of fewer than 250 terms as the disjunction of its equalities, as
/// Jena's `TransformExpandOneOf` writes it; none is `false`.
fn expand_one_of(e: Expression) -> Expression {
    match e {
        Expression::In(x, list) if list.len() < 250 => list
            .into_iter()
            .map(|t| Expression::Equal(x.clone(), Box::new(t)))
            .reduce(|a, b| Expression::Or(Box::new(a), Box::new(b)))
            .unwrap_or(Expression::Literal(oxrdf::Literal::from(false))),
        other => other,
    }
}

/// The disjuncts of `e`, left to right.
fn disjuncts_of(e: &Expression, out: &mut Vec<Expression>) {
    match e {
        Expression::Or(a, b) => {
            disjuncts_of(a, out);
            disjuncts_of(b, out);
        }
        other => out.push(other.clone()),
    }
}

/// Whether `TransformFilterEquality` sets a term in place of `variable` in
/// `p`: `p` not `OPTIONAL`s over the empty pattern (`testSpecialCase1`, here
/// left alone), and made of what lets a term stand for it (`safeToTransform`).
/// The variable is one every row of `p` binds, where Jena asks for one in
/// scope: a row without it, of the other side of a `UNION` or an `OPTIONAL`
/// that has no match, would have the term. So has what an `OPTIONAL` or a
/// filter in `p` is of.
fn settable(variable: &Variable, p: &GraphPattern) -> bool {
    fn binds(v: &Variable, p: &GraphPattern) -> bool {
        let mut bound = HashSet::new();
        certain(p, &mut bound);
        bound.contains(v)
    }
    fn safe(v: &Variable, p: &GraphPattern) -> bool {
        match p {
            GraphPattern::Bgp { .. } | GraphPattern::Path { .. } => true,
            GraphPattern::Filter { expr, inner } => {
                let mut read = HashSet::new();
                expression_vars(expr, true, &mut read);
                safe(v, inner) && (!read.contains(v) || binds(v, inner))
            }
            GraphPattern::Graph { inner, .. }
            | GraphPattern::Distinct { inner }
            | GraphPattern::Reduced { inner }
            | GraphPattern::Slice { inner, .. }
            | GraphPattern::OrderBy { inner, .. } => safe(v, inner),
            GraphPattern::Join { left, right } | GraphPattern::Union { left, right } => safe(v, left) && safe(v, right),
            // A sequence: a join to Jena, which splits disjunctions before it makes sequences.
            GraphPattern::Lateral { left, right } if !marked(right) => safe(v, left) && safe(v, right),
            GraphPattern::LeftJoin { left, right, .. } => safe(v, left) && safe(v, right) && binds(v, left),
            GraphPattern::Project { inner, variables } => !variables.contains(v) && safe(v, inner),
            GraphPattern::Group { inner, variables, .. } => !variables.contains(v) && safe(v, inner),
            GraphPattern::Values { .. }
            | GraphPattern::Extend { .. }
            | GraphPattern::Minus { .. }
            | GraphPattern::Lateral { .. }
            | GraphPattern::Service { .. } => false,
        }
    }
    let mut base = p;
    while let GraphPattern::LeftJoin { left, .. } = base {
        base = left;
    }
    let optionals_over_nothing = matches!(base, GraphPattern::Bgp { patterns } if patterns.is_empty());
    binds(variable, p) && !optionals_over_nothing && safe(variable, p)
}

/// `t` with the terms of `constants` in place of their variables.
fn substitute(t: &TriplePattern, constants: &[Constant]) -> TriplePattern {
    fn term(t: &TermPattern, constants: &[Constant]) -> TermPattern {
        match t {
            TermPattern::Variable(v) => constants.iter().find(|(w, _)| w == v).map_or_else(|| t.clone(), |(_, c)| c.clone()),
            TermPattern::Triple(inner) => TermPattern::Triple(Box::new(substitute(inner, constants))),
            other => other.clone(),
        }
    }
    let predicate = match &t.predicate {
        NamedNodePattern::Variable(v) => match constants.iter().find(|(w, _)| w == v) {
            Some((_, TermPattern::NamedNode(n))) => NamedNodePattern::NamedNode(n.clone()),
            _ => t.predicate.clone(),
        },
        p => p.clone(),
    };
    TriplePattern { subject: term(&t.subject, constants), predicate, object: term(&t.object, constants) }
}

/// The order Jena's fixed weights give `triples` (`ReorderFixed`, applied as
/// `ReorderTransformationSubstitution` applies weights), the variables in
/// `outer` set before them: the triple of least weight first - the one
/// written first of equal ones - then its variables bound, and again.
fn fixed_order(triples: &[TriplePattern], outer: &HashSet<Variable>) -> Vec<usize> {
    let mut left: Vec<usize> = (0..triples.len()).collect();
    let mut bound = HashSet::new();
    let mut order = Vec::with_capacity(triples.len());
    while !left.is_empty() {
        let mut least = (0, u32::MAX);
        for (k, &i) in left.iter().enumerate() {
            let w = fixed_weight(&triples[i], &bound, outer);
            if w < least.1 {
                least = (k, w);
            }
        }
        let i = left.remove(least.0);
        let t = &triples[i];
        // Jena's `update`: a variable in a slot of its own, not one inside a triple term.
        for slot in [&t.subject, &t.object] {
            if let TermPattern::Variable(v) = slot {
                bound.insert(v.clone());
            }
        }
        if let NamedNodePattern::Variable(v) = &t.predicate {
            bound.insert(v.clone());
        }
        order.push(i);
    }
    order
}

/// A triple's weight in `ReorderFixed`, as its `StatsMatcher`s match it: a
/// slot is set when it is a term, a variable bound before, or a triple term
/// whose variables the row it runs in sets (`Substitute`).
fn fixed_weight(t: &TriplePattern, bound: &HashSet<Variable>, outer: &HashSet<Variable>) -> u32 {
    let set = |t: &TermPattern| match t {
        TermPattern::Variable(v) => bound.contains(v) || outer.contains(v),
        other => ground_under(other, outer),
    };
    let (s, o) = (set(&t.subject), set(&t.object));
    let (p, is_type) = match &t.predicate {
        NamedNodePattern::NamedNode(n) => (true, n.as_str() == RDF_TYPE),
        NamedNodePattern::Variable(v) => (bound.contains(v) || outer.contains(v), false),
    };
    match (s, p, o) {
        (true, true, true) => 1,
        _ if is_type => {
            if o {
                5
            } else {
                50
            }
        }
        (true, true, _) => 2,
        (_, true, true) => 3,
        (_, true, _) => 30,
        (true, false, true) => 2,
        (true, false, _) => 10,
        (_, false, true) => 20,
        _ => 100,
    }
}

/// Whether `t` is a term once the variables in `outer` are given their values.
fn ground_under(t: &TermPattern, outer: &HashSet<Variable>) -> bool {
    match t {
        TermPattern::NamedNode(_) | TermPattern::Literal(_) => true,
        TermPattern::Variable(v) => outer.contains(v),
        TermPattern::Triple(t) => {
            ground_under(&t.subject, outer)
                && match &t.predicate {
                    NamedNodePattern::NamedNode(_) => true,
                    NamedNodePattern::Variable(v) => outer.contains(v),
                }
                && ground_under(&t.object, outer)
        }
        TermPattern::BlankNode(_) => false,
    }
}

/// The order the greedy pass makes from `start`, and its cost: per triple, a
/// lookup a row it is handed plus the rows it hands on.
fn greedy(
    triples: &[TriplePattern],
    shapes: &[Option<Shape>],
    totals: &Totals,
    start: usize,
    outer: &HashSet<Variable>,
) -> (Vec<usize>, f64) {
    let n = triples.len();
    let mut used = vec![false; n];
    let mut bound = outer.clone();
    let mut order = Vec::with_capacity(n);
    let (mut rows, mut cost) = (1.0f64, 0.0f64);
    for k in 0..n {
        let (next, step) = if k == 0 {
            (start, step(&triples[start], shapes[start].as_ref(), &bound, outer, totals))
        } else {
            let mut choice: Option<(usize, Step, bool, f64)> = None;
            for i in (0..n).filter(|&i| !used[i]) {
                let s = step(&triples[i], shapes[i].as_ref(), &bound, outer, totals);
                let joins = s.fanout <= 1.0 || shares_variable(&triples[i], &bound);
                let c = s.access + s.fanout;
                let better = match &choice {
                    None => true,
                    Some((_, _, chosen_joins, least)) => (joins && !chosen_joins) || (joins == *chosen_joins && c < least * (1.0 - TIE)),
                };
                if better {
                    choice = Some((i, s, joins, c));
                }
            }
            let (i, s, _, _) = choice.expect("a triple is left");
            (i, s)
        };
        cost = (cost + rows * (step.access + step.fanout)).min(CAP);
        rows = (rows * step.fanout).clamp(0.0, CAP);
        used[next] = true;
        order.push(next);
        bind(&triples[next], &mut bound);
    }
    (order, cost)
}

/// A triple placed after what is bound: the lookups a row costs, the rows a row becomes.
#[derive(Clone, Copy, Debug)]
struct Step {
    access: f64,
    fanout: f64,
}

/// A triple's figures that do not depend on what is bound; none for a variable predicate.
#[derive(Clone, Copy, Debug)]
struct Shape {
    rows: f64,
    subjects: f64,
    objects: f64,
    /// Its exact matches when its object is a term and its subject is not.
    exact: Option<f64>,
}

/// The graphs' size: quads, distinct subjects, objects and predicates, each at least 1.
#[derive(Clone, Copy, Debug)]
struct Totals {
    quads: f64,
    subjects: f64,
    objects: f64,
    predicates: f64,
}

/// A triple's step after `bound`, the variables in `outer` set (a value the
/// order does not know, as the reference's `BeakGraph.BOUND`).
fn step(t: &TriplePattern, shape: Option<&Shape>, bound: &HashSet<Variable>, outer: &HashSet<Variable>, totals: &Totals) -> Step {
    let s = is_bound(&t.subject, bound, outer);
    let p = match &t.predicate {
        NamedNodePattern::NamedNode(_) => true,
        NamedNodePattern::Variable(v) => bound.contains(v),
    };
    let o = is_bound(&t.object, bound, outer);
    let (rows, subjects, objects, exact) = match shape {
        Some(shape) => (shape.rows, shape.subjects, shape.objects, shape.exact),
        // A variable predicate bound earlier: some predicate, an average one.
        None if p => {
            let rows = (totals.quads / totals.predicates).max(1.0);
            (rows, rows.min(totals.subjects), rows.min(totals.objects), None)
        }
        None => (totals.quads, totals.subjects, totals.objects, None),
    };
    // The subjects one object has, and the rows one subject has.
    let per_object = exact.unwrap_or(rows / objects);
    let per_subject = (rows / subjects).max(1.0);
    let fanout = if rows <= 0.0 {
        0.0
    } else if !s && !o {
        rows
    } else if !s {
        per_object
    } else if !o {
        per_subject
    } else if per_object <= 0.0 {
        0.0
    } else {
        let chance = (per_object / subjects).min(1.0);
        // A value - an object term, not a class - filters, at the square root
        // of its chance; a class, or an object a join bound, is mostly what
        // the join hands it anyway.
        let is_type = matches!(&t.predicate, NamedNodePattern::NamedNode(n) if n.as_str() == RDF_TYPE);
        if known(&t.object) && !is_type { chance.sqrt() } else { chance.max(CHECK) }
    };
    // A bound subject (GSPO) or predicate (GPOS) leads an index; with the
    // subject and object alone bound, the subject's rows are read.
    let access = if s || p { if s && !p && o { (totals.quads / totals.subjects).max(1.0) } else { 1.0 } } else { totals.quads };
    Step { access, fanout }
}

/// A position whose value is known before the pattern runs: a term, or a triple term of terms.
fn known(t: &TermPattern) -> bool {
    match t {
        TermPattern::NamedNode(_) | TermPattern::Literal(_) => true,
        TermPattern::Triple(t) => known(&t.subject) && matches!(t.predicate, NamedNodePattern::NamedNode(_)) && known(&t.object),
        TermPattern::BlankNode(_) | TermPattern::Variable(_) => false,
    }
}

/// A position bound before the triple runs (the reference's `isBound`).
fn is_bound(t: &TermPattern, bound: &HashSet<Variable>, outer: &HashSet<Variable>) -> bool {
    match t {
        TermPattern::Variable(v) => bound.contains(v),
        other => ground_under(other, outer),
    }
}

/// Every variable of `t`, those inside its triple terms too.
fn variables(t: &TriplePattern, out: &mut Vec<Variable>) {
    fn term(t: &TermPattern, out: &mut Vec<Variable>) {
        match t {
            TermPattern::Variable(v) => out.push(v.clone()),
            TermPattern::Triple(inner) => variables(inner, out),
            _ => {}
        }
    }
    term(&t.subject, out);
    if let NamedNodePattern::Variable(v) = &t.predicate {
        out.push(v.clone());
    }
    term(&t.object, out);
}

/// `order` with each triple whose variables are all set by its turn - a
/// check, which binds nothing and keeps or removes each row - put before the
/// first of the triples after `from` it need not wait for: the rows that pass,
/// and their order, are the same, and fewer reach what it was after. The
/// reference's order of lookups is not: it orders a pattern against its first
/// row, and a value that row gives may make a lookup that fans out look free.
/// OKN's PFAS facilities example looked up the facilities in each S2 cell, 7.2
/// million, before it checked a state bound before them, for 377,525 rows.
fn checks_first(
    triples: &[TriplePattern],
    order: Vec<usize>,
    from: usize,
    outer: &HashSet<Variable>,
    existence: &HashSet<Variable>,
) -> Vec<usize> {
    let from = from.min(order.len());
    let mut set = outer.clone();
    let mut done = order[..from].to_vec();
    done.iter().for_each(|&i| bind_all(&triples[i], &mut set));
    let mut rest = order[from..].to_vec();
    while !rest.is_empty() {
        // A variable only its match matters by ([`existence_only`]) is as good as set.
        let set_now = |i: &usize| {
            let mut vars = Vec::new();
            variables(&triples[*i], &mut vars);
            vars.iter().all(|v| set.contains(v) || existence.contains(v))
        };
        let next = rest.iter().position(set_now).unwrap_or(0);
        let i = rest.remove(next);
        bind_all(&triples[i], &mut set);
        done.push(i);
    }
    done
}

fn bind_all(t: &TriplePattern, set: &mut HashSet<Variable>) {
    let mut vars = Vec::new();
    variables(t, &mut vars);
    set.extend(vars);
}

fn mentions(t: &TriplePattern, v: &Variable) -> bool {
    let mut vars = Vec::new();
    variables(t, &mut vars);
    vars.contains(v)
}

/// The variables a triple binds for the ones after it, as the reference
/// counts them (`bindVars`): its subject's and predicate's when they are
/// variables, its object's and those inside it.
fn bound_by(t: &TriplePattern, out: &mut Vec<Variable>) {
    fn object(t: &TermPattern, out: &mut Vec<Variable>) {
        match t {
            TermPattern::Variable(v) => out.push(v.clone()),
            TermPattern::Triple(inner) if !known(t) => {
                object(&inner.subject, out);
                if let NamedNodePattern::Variable(v) = &inner.predicate {
                    out.push(v.clone());
                }
                object(&inner.object, out);
            }
            _ => {}
        }
    }
    if let TermPattern::Variable(v) = &t.subject {
        out.push(v.clone());
    }
    if let NamedNodePattern::Variable(v) = &t.predicate {
        out.push(v.clone());
    }
    object(&t.object, out);
}

fn shares_variable(t: &TriplePattern, bound: &HashSet<Variable>) -> bool {
    let mut vars = Vec::new();
    bound_by(t, &mut vars);
    vars.iter().any(|v| bound.contains(v))
}

fn bind(t: &TriplePattern, bound: &mut HashSet<Variable>) {
    let mut vars = Vec::new();
    bound_by(t, &mut vars);
    bound.extend(vars);
}

/// What a set of graphs holds, read from their indexes and kept for the query.
#[derive(Clone)]
pub(crate) struct Counts {
    graphs: Vec<u64>,
    totals: Totals,
    /// Predicate id: rows, distinct objects, distinct subjects, summed over the graphs.
    predicates: HashMap<u64, (f64, f64, f64)>,
    /// A sample of a graph's (subject, predicate) pairs, by graph, taken once.
    samples: HashMap<u64, PairSample>,
}

/// A graph's (subject, predicate) pairs and the sorted predicate ids of a
/// systematic sample of them (`IndexCounts.PairSample`).
#[derive(Clone)]
struct PairSample {
    pairs: u64,
    sample: Vec<u64>,
}

impl PairSample {
    /// Every pair of graph `g`, when it has at most [`SAMPLE`]; else
    /// [`SAMPLE`] / [`SAMPLE_RUN`] runs of [`SAMPLE_RUN`] consecutive pairs,
    /// spread evenly over the graph (`IndexCounts.samplePairs`).
    fn of(bg: &BeakGraph, g: u64) -> Self {
        let gspo = bg.gspo();
        let rows = gspo.graph_level(g, 1);
        let n = rows.end - rows.start;
        let mut sample: Vec<u64> = if n <= SAMPLE.max(SAMPLE_RUN) {
            rows.map(|row| gspo.id_at(1, row)).collect()
        } else {
            let runs = (SAMPLE / SAMPLE_RUN).max(1);
            let stride = (n - SAMPLE_RUN) / runs;
            (0..runs)
                .flat_map(|r| {
                    let from = rows.start + r * stride + stride / 2;
                    from..from + SAMPLE_RUN
                })
                .map(|row| gspo.id_at(1, row))
                .collect()
        };
        sample.sort_unstable();
        PairSample { pairs: n, sample }
    }

    /// The distinct subjects of predicate `pid` estimated: its share of the
    /// sample times the pairs - exact when every pair was read; a predicate
    /// the sample missed counts as half a hit.
    fn subjects(&self, pid: u64) -> f64 {
        if self.sample.is_empty() {
            return 0.0;
        }
        let len = self.sample.len() as f64;
        let hits = self.sample.partition_point(|&p| p <= pid) - self.sample.partition_point(|&p| p < pid);
        if hits == 0 {
            return if self.sample.len() as u64 == self.pairs { 0.0 } else { 0.5 * self.pairs as f64 / len };
        }
        hits as f64 * self.pairs as f64 / len
    }
}

impl Counts {
    fn new(dataset: &Dataset<'_>, graphs: &[u64], statistics: i64) -> crate::Result<Self> {
        let bg = dataset.bg;
        let (mut quads, mut subjects, mut predicates) = (0u64, 0u64, 0u64);
        for &g in graphs {
            quads += bg.count_ids_raw(Some(g), None, None, None);
            subjects += bg.distinct_subjects_raw(g);
            predicates += bg.distinct_predicates_raw(g);
        }
        let quads = (quads as f64).max(1.0);
        // No index counts a graph's distinct objects: the store's, in
        // proportion to the graphs' quads among the statistics' triples.
        let objects = bg.distinct_objects() as f64 * (quads / (statistics as f64).max(1.0)).min(1.0);
        Ok(Counts {
            graphs: graphs.to_vec(),
            totals: Totals {
                quads,
                subjects: (subjects as f64).max(1.0),
                objects: objects.max(1.0),
                predicates: (predicates as f64).max(1.0),
            },
            predicates: HashMap::new(),
            samples: HashMap::new(),
        })
    }

    /// The figures of triple `t`, the variables in `outer` set; none when its predicate is a variable.
    fn shape(&mut self, dataset: &Dataset<'_>, t: &TriplePattern, outer: &HashSet<Variable>) -> crate::Result<Option<Shape>> {
        let NamedNodePattern::NamedNode(p) = &t.predicate else {
            return Ok(None);
        };
        let Some(pid) = predicate_id(dataset, p)? else {
            return Ok(Some(Shape { rows: 0.0, subjects: 1.0, objects: 1.0, exact: Some(0.0) }));
        };
        let (rows, objects, subjects) = self.predicate(dataset, pid)?;
        // Counted while the subject is not set: a set one is a row's value, which the order does not know.
        let exact = match ground(&t.object) {
            Some(object) if !ground_under(&t.subject, outer) => Some(self.matches(dataset, pid, object)?),
            _ => None,
        };
        Ok(Some(Shape { rows, subjects: subjects.min(rows).max(1.0), objects: objects.min(rows).max(1.0), exact }))
    }

    /// Exact matches of `?s <p> object` in the graphs.
    fn matches(&self, dataset: &Dataset<'_>, pid: u64, object: oxrdf::Term) -> crate::Result<f64> {
        let Node::Object(oid) = node_of(dataset.bg, object)? else {
            return Ok(0.0);
        };
        Ok(self.graphs.iter().map(|&g| dataset.bg.count_ids_raw(Some(g), None, Some(pid), Some(oid))).sum::<u64>() as f64)
    }

    /// Rows, distinct objects and distinct subjects of predicate `pid`, read
    /// graph by graph and summed (`PredicateFigures`, `GraphCounts`): a
    /// graph's subjects counted up to [`EXACT_SUBJECTS`] rows, else estimated
    /// from its sample and rounded; at least its rows / objects - a subject
    /// has at most one row an object - and at most its rows.
    fn predicate(&mut self, dataset: &Dataset<'_>, pid: u64) -> crate::Result<(f64, f64, f64)> {
        if let Some(f) = self.predicates.get(&pid) {
            return Ok(*f);
        }
        let bg = dataset.bg;
        let gpos = bg.gpos();
        let (mut rows, mut objects, mut subjects) = (0u64, 0u64, 0u64);
        for i in 0..self.graphs.len() {
            let g = self.graphs[i];
            let (seconds, thirds) = gpos.under_first(g, pid, Bound::Any);
            let (r, o) = (thirds.end - thirds.start, seconds.end - seconds.start);
            if r == 0 {
                continue;
            }
            let s = if r <= EXACT_SUBJECTS {
                let mut ids: Vec<u64> = bg.quad_ids_within_raw(g, None, Some(pid), Bound::Any).map(|q| q.subject).collect();
                ids.sort_unstable();
                ids.dedup();
                ids.len() as u64
            } else {
                // Java's `Math.round`.
                (self.samples.entry(g).or_insert_with(|| PairSample::of(bg, g)).subjects(pid) + 0.5).floor() as u64
            };
            let least = r.div_ceil(o.max(1)).max(1);
            rows += r;
            objects += o;
            subjects += s.min(r).max(least);
        }
        let figures = (rows as f64, objects as f64, subjects as f64);
        self.predicates.insert(pid, figures);
        Ok(figures)
    }
}

/// A term pattern without variables or blank nodes, as a term.
fn ground(t: &TermPattern) -> Option<oxrdf::Term> {
    Some(match t {
        TermPattern::NamedNode(n) => n.clone().into(),
        TermPattern::Literal(l) => l.clone().into(),
        TermPattern::Triple(t) => {
            let subject = match ground(&t.subject)? {
                oxrdf::Term::NamedNode(n) => oxrdf::NamedOrBlankNode::from(n),
                _ => return None,
            };
            let NamedNodePattern::NamedNode(predicate) = &t.predicate else { return None };
            oxrdf::Triple::new(subject, predicate.clone(), ground(&t.object)?).into()
        }
        TermPattern::BlankNode(_) | TermPattern::Variable(_) => return None,
    })
}

/// The predicate id of `p`, if the store holds it as a predicate.
pub(super) fn predicate_id(dataset: &Dataset<'_>, p: &NamedNode) -> crate::Result<Option<u64>> {
    Ok(match node_of(dataset.bg, p.clone().into())? {
        Node::Predicate(id) => Some(id),
        Node::Object(id) if id <= dataset.state.num_entities => dataset.predicate_id(id)?,
        _ => None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn triple(s: &str, p: &str, o: &str) -> TriplePattern {
        let term = |t: &str| match t.strip_prefix('?') {
            Some(v) => TermPattern::Variable(Variable::new_unchecked(v)),
            None => TermPattern::NamedNode(NamedNode::new_unchecked(t)),
        };
        TriplePattern { subject: term(s), predicate: NamedNodePattern::NamedNode(NamedNode::new_unchecked(p)), object: term(o) }
    }

    /// Planning `OPTIONAL`s in one another takes as long for each: 60 of
    /// them took longer than anyone would wait.
    #[test]
    fn optionals_in_optionals_are_planned_once_each() {
        // Deeper than a debug build lets through on a test's own stack.
        const STACK: usize = 16 << 20;
        let bg = crate::BeakGraph::open("../../testdata/appendix_a/appendixA.h5").unwrap().with_query_stack(STACK);
        let planned = move || {
            for filter in ["", "FILTER(?o > 1) "] {
                let query = format!(
                    "SELECT * {{ ?s <http://ex/p> ?x {}{} }}",
                    format!("OPTIONAL {{ ?s <http://ex/q> ?o {filter}").repeat(60),
                    "}".repeat(60)
                );
                let began = std::time::Instant::now();
                bg.query(&query).unwrap();
                assert!(began.elapsed() < std::time::Duration::from_secs(10), "{:?}", began.elapsed());
            }
        };
        std::thread::Builder::new().stack_size(STACK).spawn(planned).unwrap().join().unwrap();
    }

    /// A check comes as soon as its variables are set, the others in their order; the triples before
    /// `from` stay first.
    #[test]
    fn checks_come_as_soon_as_their_variables_are_set() {
        let triples = [
            triple("?f", "http://ex/within", "?cell"),
            triple("?state", "http://ex/type", "http://ex/State"),
            triple("?f", "http://ex/type", "http://ex/Facility"),
            triple("?f", "http://ex/label", "?name"),
        ];
        let set = |vs: &[&str]| vs.iter().map(|v| Variable::new_unchecked(*v)).collect::<HashSet<_>>();
        let none = HashSet::new();
        // The state and the cell set before: the state's check first, the facility's after the facility is found.
        assert_eq!(checks_first(&triples, vec![0, 1, 2, 3], 0, &set(&["state", "cell"]), &none), vec![1, 0, 2, 3]);
        // Nothing set before: the facility's check right after the facility is found, the state's
        // triple, which binds the state, in its place.
        assert_eq!(checks_first(&triples, vec![0, 3, 2, 1], 0, &set(&[]), &none), vec![0, 2, 3, 1]);
        // The first triple stays first.
        assert_eq!(checks_first(&triples, vec![0, 1, 2, 3], 1, &set(&["state", "cell"]), &none), vec![0, 1, 2, 3]);
        // A check after one that binds its variable: right after it.
        assert_eq!(checks_first(&triples, vec![0, 3, 2], 0, &set(&["cell"]), &none), vec![0, 2, 3]);
        // A triple whose other variable only its match matters by: a check once the facility is found.
        assert_eq!(checks_first(&triples, vec![0, 3, 2], 0, &set(&["cell"]), &set(&["name"])), vec![0, 3, 2]);
        assert_eq!(checks_first(&triples, vec![0, 2, 3], 0, &set(&["cell"]), &set(&["name"])), vec![0, 2, 3]);
    }
}
