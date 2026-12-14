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
//! Jena's `JoinClassifier` and `LeftJoinClassifier` say when).

use std::collections::{HashMap, HashSet};
use std::ops::Range;

use oxrdf::{NamedNode, Variable};
use spargebra::Query;
use spargebra::algebra::{AggregateExpression, Expression, Function, GraphPattern, OrderExpression};
use spargebra::term::{NamedNodePattern, TermPattern, TriplePattern};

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

/// Rewrites every basic graph pattern of `query` of more than one triple
/// into a chain of `LATERAL` joins in the reference's order.
pub(super) fn query(query: &mut Query, dataset: &Dataset<'_>) -> crate::Result<()> {
    let mut planner = Planner::new(dataset)?;
    let default = dataset.state.default.clone();
    let planned = match query {
        Query::Select { pattern, .. } | Query::Construct { pattern, .. } | Query::Describe { pattern, .. } | Query::Ask { pattern, .. } => {
            planner.pattern(pattern, &default, &HashSet::new())
        }
    };
    let mut kept = dataset.bg.planning.counts.lock().unwrap_or_else(|e| e.into_inner());
    if kept.len() < MEMO_GRAPH_SETS {
        for (graphs, counts) in planner.counts {
            kept.insert(graphs, counts);
        }
    }
    planned
}

/// The order a block of `triples` over `graphs` under the filters `filters`
/// is joined in: the chain of lookups [`query`] makes of them, as indexes
/// into `triples`.
pub(super) fn order_of(
    dataset: &Dataset<'_>,
    triples: &[TriplePattern],
    graphs: &[u64],
    filters: &[Expression],
) -> crate::Result<Vec<usize>> {
    if triples.len() < 2 {
        return Ok((0..triples.len()).collect());
    }
    let mut planner = Planner::new(dataset)?;
    let mut triples = triples.to_vec();
    planner.name_blank_nodes(&mut triples);
    let mut conjuncts = Vec::new();
    filters.iter().for_each(|f| conjuncts_of(f, &mut conjuncts));
    Ok(planner.order(&triples, graphs, &HashSet::new(), &conjuncts)?.0)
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
    if let Some(total) = bg.planning.statistics.get() {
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
    let _ = bg.planning.statistics.set(total);
    Ok(total)
}

struct Planner<'d, 'a> {
    dataset: &'d Dataset<'a>,
    /// The counts of each set of graphs a pattern reads.
    counts: HashMap<Vec<u64>, Counts>,
    fresh: usize,
    /// The store's VoID statistics' triples: none, and Jena's fixed weights order a pattern.
    statistics: i64,
}

impl<'d, 'a> Planner<'d, 'a> {
    fn new(dataset: &'d Dataset<'a>) -> crate::Result<Self> {
        Ok(Planner { dataset, counts: HashMap::new(), fresh: 0, statistics: statistics(dataset.bg)? })
    }

    /// Plans `pattern`, read over `graphs`, its variables in `outer` set before it.
    fn pattern(&mut self, pattern: &mut GraphPattern, graphs: &[u64], outer: &HashSet<Variable>) -> crate::Result<()> {
        merge_bgps(pattern);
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
                self.pattern(inner, &graphs, outer)
            }
            GraphPattern::Join { left, right } => {
                if matches!(**right, GraphPattern::Values { .. }) && linear_join(right, left) {
                    // A table is put first (`TransformJoinStrategy`): the pattern runs once a row of it.
                    let set = with_fixed(outer, right);
                    return self.pattern(left, graphs, &set);
                }
                // Joined as a sequence, the right side runs once a row of the left; else on its own.
                let set = match minus_join(left, right) {
                    Some(before) => before.map(|a| with_fixed(outer, a)).unwrap_or_default(),
                    None if linear_join(left, right) => with_fixed(outer, left),
                    None => HashSet::new(),
                };
                self.pattern(left, graphs, outer)?;
                self.pattern(right, graphs, &set)
            }
            GraphPattern::Lateral { left, right } => {
                self.pattern(left, graphs, outer)?;
                let set = with_fixed(outer, left);
                self.pattern(right, graphs, &set)
            }
            GraphPattern::Union { left, right } => {
                self.pattern(left, graphs, outer)?;
                self.pattern(right, graphs, outer)
            }
            GraphPattern::Minus { left, right } => {
                self.pattern(left, graphs, outer)?;
                self.pattern(right, graphs, &HashSet::new())
            }
            GraphPattern::LeftJoin { left, right, expression } => {
                self.pattern(left, graphs, outer)?;
                merge_bgps(right);
                if linear_left_join(left, right) {
                    // Once a row of the left side (`OpConditional`), the condition a filter on the pattern.
                    let set = with_fixed(outer, left);
                    let mut conjuncts = Vec::new();
                    if let Some(e) = expression {
                        conjuncts_of(e, &mut conjuncts);
                    }
                    match &mut **right {
                        GraphPattern::Bgp { patterns } if patterns.len() > 1 || (!patterns.is_empty() && !conjuncts.is_empty()) => {
                            let triples = std::mem::take(patterns);
                            **right = self.chain(triples, graphs, &set, &conjuncts)?;
                        }
                        other => self.pattern(other, graphs, &set)?,
                    }
                    expression.as_mut().map_or(Ok(()), |e| self.expression(e, graphs, &with_fixed(&set, right)))
                } else {
                    self.pattern(right, graphs, &HashSet::new())?;
                    let mut set = with_fixed(outer, left);
                    fixed(right, &mut set);
                    expression.as_mut().map_or(Ok(()), |e| self.expression(e, graphs, &set))
                }
            }
            GraphPattern::Filter { expr, inner } => {
                merge_bgps(inner);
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
                self.expression(expr, graphs, &set)
            }
            GraphPattern::Extend { inner, expression, .. } => {
                self.pattern(inner, graphs, outer)?;
                self.expression(expression, graphs, &with_fixed(outer, inner))
            }
            GraphPattern::OrderBy { inner, expression } => {
                self.pattern(inner, graphs, outer)?;
                let set = with_fixed(outer, inner);
                for o in expression {
                    match o {
                        OrderExpression::Asc(e) | OrderExpression::Desc(e) => self.expression(e, graphs, &set)?,
                    }
                }
                Ok(())
            }
            GraphPattern::Group { inner, aggregates, .. } => {
                self.pattern(inner, graphs, &HashSet::new())?;
                let set = with_fixed(&HashSet::new(), inner);
                for (_, a) in aggregates {
                    if let AggregateExpression::FunctionCall { expr, .. } = a {
                        self.expression(expr, graphs, &set)?;
                    }
                }
                Ok(())
            }
            GraphPattern::Project { inner, variables } => {
                let set: HashSet<Variable> = variables.iter().filter(|v| outer.contains(*v)).cloned().collect();
                self.pattern(inner, graphs, &set)
            }
            GraphPattern::Distinct { inner } | GraphPattern::Reduced { inner } | GraphPattern::Slice { inner, .. } => {
                self.pattern(inner, graphs, outer)
            }
        }
    }

    /// Plans the patterns of the `EXISTS` in `e`, run once a row whose variables in `outer` are set.
    fn expression(&mut self, e: &mut Expression, graphs: &[u64], outer: &HashSet<Variable>) -> crate::Result<()> {
        match e {
            Expression::Exists(p) => self.pattern(p, graphs, outer),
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
        for e in &equal {
            for &i in &e.triples {
                triples[i] = substitute(&triples[i], &[(e.variable.clone(), e.term.clone())]);
            }
        }
        let mut chain: Option<GraphPattern> = None;
        for (k, i) in order.into_iter().enumerate() {
            let next = GraphPattern::Bgp { patterns: vec![triples[i].clone()] };
            let mut done = match chain {
                None => next,
                Some(left) => GraphPattern::Lateral { left: Box::new(left), right: Box::new(next) },
            };
            for e in equal.iter().filter(|e| e.after == k + 1) {
                let expression = match &e.term {
                    TermPattern::NamedNode(n) => Expression::NamedNode(n.clone()),
                    TermPattern::Literal(l) => Expression::Literal(l.clone()),
                    _ => unreachable!("an equality is with an IRI or a literal"),
                };
                done = GraphPattern::Extend { inner: Box::new(done), variable: e.variable.clone(), expression };
            }
            chain = Some(done);
        }
        Ok(chain.expect("a triple"))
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
                self.counted(&part, graphs, &set)?
            };
            order.extend(within.into_iter().map(|k| rest[piece.start + k]));
            rest_triples[piece].iter().for_each(|t| bind_all(t, &mut set));
        }
        Ok((order, rewrites))
    }

    /// The cheapest order of `triples` found by the counts, as indexes into it.
    fn counted(&mut self, triples: &[TriplePattern], graphs: &[u64], outer: &HashSet<Variable>) -> crate::Result<Vec<usize>> {
        if !self.counts.contains_key(graphs) {
            let kept = self.dataset.bg.planning.counts.lock().unwrap_or_else(|e| e.into_inner()).get(graphs).cloned();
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

fn has_exists(e: &Expression) -> bool {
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
fn visible(p: &GraphPattern) -> HashSet<Variable> {
    let mut out = HashSet::new();
    p.on_in_scope_variable(|v| {
        out.insert(v.clone());
    });
    out
}

/// The variables bound in every row of `p`, as far as can be told without
/// running it (the reference's `MinusJoin.boundVars`): not a `BIND`'s, which
/// an error leaves unbound, nor a `VALUES` variable some row leaves undefined.
fn certain(p: &GraphPattern, out: &mut HashSet<Variable>) {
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
fn merge_bgps(p: &mut GraphPattern) {
    if let GraphPattern::Join { left, right } = p {
        merge_bgps(left);
        merge_bgps(right);
        if let (GraphPattern::Bgp { patterns: l }, GraphPattern::Bgp { patterns: r }) = (&mut **left, &mut **right) {
            let mut patterns = std::mem::take(l);
            patterns.append(r);
            *p = GraphPattern::Bgp { patterns };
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

/// Whether Jena runs `right` once a row of `left` (`JoinClassifier.isLinear`),
/// as far as this tells: no `MINUS` on either side, and `right` a pattern of
/// triples, a table not joined with a table, or a pattern under a filter
/// whose variables the pattern binds or `left` does not.
fn linear_join(left: &GraphPattern, right: &GraphPattern) -> bool {
    if has_minus(left) || has_minus(right) {
        return false;
    }
    match effective(right) {
        GraphPattern::Bgp { .. } | GraphPattern::Path { .. } => true,
        GraphPattern::Values { .. } => !matches!(effective(left), GraphPattern::Values { .. }),
        GraphPattern::Filter { expr, inner } if matches!(**inner, GraphPattern::Bgp { .. }) => {
            let own = with_fixed(&HashSet::new(), inner);
            let mut seen = HashSet::new();
            left.on_in_scope_variable(|v| {
                seen.insert(v.clone());
            });
            let mut linear = true;
            walk::expression_variables(expr, &mut |v| linear &= own.contains(v) || !seen.contains(v));
            linear
        }
        _ => false,
    }
}

/// Whether Jena runs `OPTIONAL { right }` once a row of `left`
/// (`LeftJoinClassifier.isLinear`), as far as this tells: `right` a pattern
/// of triples, or one under a filter on the pattern's variables, none of
/// them `left`'s.
fn linear_left_join(left: &GraphPattern, right: &GraphPattern) -> bool {
    match effective(right) {
        GraphPattern::Bgp { .. } => true,
        GraphPattern::Filter { expr, inner } if matches!(**inner, GraphPattern::Bgp { .. }) => {
            let own = with_fixed(&HashSet::new(), inner);
            let mut seen = HashSet::new();
            left.on_in_scope_variable(|v| {
                seen.insert(v.clone());
            });
            let mut linear = true;
            walk::expression_variables(expr, &mut |v| linear &= own.contains(v) && !seen.contains(v));
            linear
        }
        _ => false,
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
fn conjuncts_of(e: &Expression, out: &mut Vec<Expression>) {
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
fn stable(e: &Expression) -> bool {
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
