//! The order of a basic graph pattern's triples, from what the store counts
//! (the reference's `BGReorderTransform`), and its evaluation in that order
//! by index lookups.
//!
//! A pattern of several triples is given to the evaluator as a chain of
//! `LATERAL` joins in the order chosen, so that each triple is read once a
//! row, its variables bound so far filled in: an index lookup a row, as the
//! reference evaluates a pattern. Its own planner would choose by which
//! positions are bound, not by how many rows they hold - `?s a ex:Admin`
//! after `?s ex:knows ex:hub`, since `rdf:type` costs it one more.
//!
//! An order costs what it reads: a triple turns each row it is handed into
//! its fan-out of rows, at the cost of a lookup, and the figures are the
//! graphs' own - a predicate's rows and distinct objects from `GPOS`, its
//! distinct subjects counted (up to 65,536 rows) or estimated from a sample
//! of the graph's (subject, predicate) pairs, a predicate and object's exact
//! count. Every triple is tried first, the rest chosen greedily - the triple
//! adding least, a cross product only when nothing joined is left - and the
//! cheapest order wins; on a tie, the order as written.

use std::collections::{HashMap, HashSet};

use oxrdf::{NamedNode, Variable};
use spargebra::Query;
use spargebra::algebra::{AggregateExpression, Expression, GraphPattern, OrderExpression};
use spargebra::term::{NamedNodePattern, TermPattern, TriplePattern};

use super::{Dataset, Node, node_of};
use crate::index::Bound;

/// Costs equal within this margin keep the earlier order. Wider than the
/// reference's (1e-9): a distinct-subject count from a sample is within a
/// few parts in a thousand, and two orders that differ by that much are
/// equal guesses, the one written first as good as the other - better when
/// it reads subjects in order, which the lookups after it then follow.
const TIE: f64 = 0.01;
/// The most of its rows a check of a class or of a joined object is trusted to remove.
const CHECK: f64 = 0.5;
/// Rows and costs are capped here.
const CAP: f64 = 1e200;
/// Up to this many rows, a predicate's distinct subjects are counted.
const EXACT_SUBJECTS: u64 = 1 << 16;
/// The (subject, predicate) pairs a sample reads, over all the graphs.
const SAMPLE: u64 = 1 << 14;
const RDF_TYPE: &str = "http://www.w3.org/1999/02/22-rdf-syntax-ns#type";

/// Rewrites every basic graph pattern of `query` of more than one triple
/// into a chain of `LATERAL` joins in the order its graphs' counts favour.
pub(super) fn query(query: &mut Query, dataset: &Dataset<'_>) -> crate::Result<()> {
    let mut planner = Planner { dataset, counts: HashMap::new(), fresh: 0 };
    let default = dataset.state.default.clone();
    let planned = match query {
        Query::Select { pattern, .. } | Query::Construct { pattern, .. } | Query::Describe { pattern, .. } | Query::Ask { pattern, .. } => {
            planner.pattern(pattern, &default)
        }
    };
    let mut kept = dataset.bg.planning.0.lock().unwrap_or_else(|e| e.into_inner());
    if kept.len() < MEMO_GRAPH_SETS {
        for (graphs, counts) in planner.counts {
            kept.insert(graphs, counts);
        }
    }
    planned
}

/// The order a block of `triples` over `graphs` is joined in: the chain of
/// lookups [`query`] makes of them, as indexes into `triples`.
pub(super) fn order_of(dataset: &Dataset<'_>, triples: &[TriplePattern], graphs: &[u64]) -> crate::Result<Vec<usize>> {
    if triples.len() < 2 {
        return Ok((0..triples.len()).collect());
    }
    let mut planner = Planner { dataset, counts: HashMap::new(), fresh: 0 };
    planner.order(triples, graphs)
}

/// Sets of graphs whose counts a store keeps.
const MEMO_GRAPH_SETS: usize = 256;

/// What the planner read of a store's counts, by the set of graphs read:
/// kept for the store's later queries, since a store does not change while
/// it is open.
#[derive(Default)]
pub(crate) struct Planning(pub(super) std::sync::Mutex<HashMap<Vec<u64>, Counts>>);

impl std::fmt::Debug for Planning {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Planning")
    }
}

struct Planner<'d, 'a> {
    dataset: &'d Dataset<'a>,
    /// The counts of each set of graphs a pattern reads.
    counts: HashMap<Vec<u64>, Counts>,
    fresh: usize,
}

impl Planner<'_, '_> {
    fn pattern(&mut self, pattern: &mut GraphPattern, graphs: &[u64]) -> crate::Result<()> {
        match pattern {
            GraphPattern::Bgp { patterns } if patterns.len() > 1 => {
                let order = self.order(patterns, graphs)?;
                let mut triples = std::mem::take(patterns);
                self.name_blank_nodes(&mut triples);
                let mut chain = order.into_iter().map(|i| GraphPattern::Bgp { patterns: vec![triples[i].clone()] });
                let first = chain.next().expect("more than one triple");
                *pattern = chain.fold(first, |left, right| GraphPattern::Lateral { left: Box::new(left), right: Box::new(right) });
                Ok(())
            }
            GraphPattern::Bgp { .. } | GraphPattern::Path { .. } | GraphPattern::Values { .. } | GraphPattern::Service { .. } => Ok(()),
            GraphPattern::Graph { name, inner } => {
                let graphs = self.graphs_of(name)?;
                self.pattern(inner, &graphs)
            }
            GraphPattern::Join { left, right }
            | GraphPattern::Union { left, right }
            | GraphPattern::Minus { left, right }
            | GraphPattern::Lateral { left, right } => {
                self.pattern(left, graphs)?;
                self.pattern(right, graphs)
            }
            GraphPattern::LeftJoin { left, right, expression } => {
                self.pattern(left, graphs)?;
                self.pattern(right, graphs)?;
                expression.as_mut().map_or(Ok(()), |e| self.expression(e, graphs))
            }
            GraphPattern::Filter { expr, inner } => {
                self.expression(expr, graphs)?;
                self.pattern(inner, graphs)
            }
            GraphPattern::Extend { inner, expression, .. } => {
                self.pattern(inner, graphs)?;
                self.expression(expression, graphs)
            }
            GraphPattern::OrderBy { inner, expression } => {
                self.pattern(inner, graphs)?;
                for o in expression {
                    match o {
                        OrderExpression::Asc(e) | OrderExpression::Desc(e) => self.expression(e, graphs)?,
                    }
                }
                Ok(())
            }
            GraphPattern::Group { inner, aggregates, .. } => {
                self.pattern(inner, graphs)?;
                for (_, a) in aggregates {
                    if let AggregateExpression::FunctionCall { expr, .. } = a {
                        self.expression(expr, graphs)?;
                    }
                }
                Ok(())
            }
            GraphPattern::Project { inner, .. }
            | GraphPattern::Distinct { inner }
            | GraphPattern::Reduced { inner }
            | GraphPattern::Slice { inner, .. } => self.pattern(inner, graphs),
        }
    }

    fn expression(&mut self, e: &mut Expression, graphs: &[u64]) -> crate::Result<()> {
        match e {
            Expression::Exists(p) => self.pattern(p, graphs),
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
                self.expression(a, graphs)?;
                self.expression(b, graphs)
            }
            Expression::In(a, list) => {
                self.expression(a, graphs)?;
                list.iter_mut().try_for_each(|e| self.expression(e, graphs))
            }
            Expression::UnaryPlus(a) | Expression::UnaryMinus(a) | Expression::Not(a) => self.expression(a, graphs),
            Expression::If(a, b, c) => {
                self.expression(a, graphs)?;
                self.expression(b, graphs)?;
                self.expression(c, graphs)
            }
            Expression::Coalesce(list) | Expression::FunctionCall(_, list) => list.iter_mut().try_for_each(|e| self.expression(e, graphs)),
            Expression::NamedNode(_) | Expression::Literal(_) | Expression::Variable(_) | Expression::Bound(_) => Ok(()),
        }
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

    /// The cheapest order of `triples` found, as indexes into it.
    fn order(&mut self, triples: &[TriplePattern], graphs: &[u64]) -> crate::Result<Vec<usize>> {
        if !self.counts.contains_key(graphs) {
            let kept = self.dataset.bg.planning.0.lock().unwrap_or_else(|e| e.into_inner()).get(graphs).cloned();
            let counts = match kept {
                Some(counts) => counts,
                None => Counts::new(self.dataset, graphs)?,
            };
            self.counts.insert(graphs.to_vec(), counts);
        }
        let counts = self.counts.get_mut(graphs).expect("inserted");
        let totals = counts.totals;
        let mut shapes = Vec::with_capacity(triples.len());
        for t in triples {
            shapes.push(counts.shape(self.dataset, t)?);
        }
        let n = triples.len();
        let mut best: Vec<usize> = (0..n).collect();
        let mut best_cost = f64::INFINITY;
        for start in 0..n {
            let (order, cost) = greedy(triples, &shapes, &totals, start);
            if start == 0 || cost < best_cost * (1.0 - TIE) {
                best = order;
                best_cost = cost;
            }
        }
        Ok(best)
    }
}

/// The order the greedy pass makes from `start`, and its cost: per triple, a
/// lookup a row it is handed plus the rows it hands on.
fn greedy(triples: &[TriplePattern], shapes: &[Option<Shape>], totals: &Totals, start: usize) -> (Vec<usize>, f64) {
    let n = triples.len();
    let mut used = vec![false; n];
    let mut bound = HashSet::new();
    let mut order = Vec::with_capacity(n);
    let (mut rows, mut cost) = (1.0f64, 0.0f64);
    for k in 0..n {
        let (next, step) = if k == 0 {
            (start, step(&triples[start], shapes[start].as_ref(), &bound, totals))
        } else {
            let mut choice: Option<(usize, Step, bool, f64)> = None;
            for i in (0..n).filter(|&i| !used[i]) {
                let s = step(&triples[i], shapes[i].as_ref(), &bound, totals);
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
    /// Its exact matches when its predicate and object are terms and its subject is not.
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

fn step(t: &TriplePattern, shape: Option<&Shape>, bound: &HashSet<Variable>, totals: &Totals) -> Step {
    let s = is_bound(&t.subject, bound);
    let p = match &t.predicate {
        NamedNodePattern::NamedNode(_) => true,
        NamedNodePattern::Variable(v) => bound.contains(v),
    };
    let o = is_bound(&t.object, bound);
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

fn is_bound(t: &TermPattern, bound: &HashSet<Variable>) -> bool {
    match t {
        TermPattern::Variable(v) => bound.contains(v),
        TermPattern::BlankNode(_) => false,
        other => known(other),
    }
}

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

fn shares_variable(t: &TriplePattern, bound: &HashSet<Variable>) -> bool {
    let mut vars = Vec::new();
    variables(t, &mut vars);
    vars.iter().any(|v| bound.contains(v))
}

fn bind(t: &TriplePattern, bound: &mut HashSet<Variable>) {
    let mut vars = Vec::new();
    variables(t, &mut vars);
    bound.extend(vars);
}

/// What a set of graphs holds, read from their indexes and kept for the query.
#[derive(Clone)]
pub(crate) struct Counts {
    graphs: Vec<u64>,
    totals: Totals,
    /// Predicate id: rows, distinct objects, distinct subjects.
    predicates: HashMap<u64, (f64, f64, f64)>,
    /// A sample of each graph's (subject, predicate) pairs, taken once.
    samples: Option<Vec<PairSample>>,
}

/// Some of a graph's (subject, predicate) pairs, evenly spread.
#[derive(Clone)]
struct PairSample {
    /// How many of the pairs read have each predicate.
    predicates: HashMap<u64, u64>,
    /// How many pairs were read.
    read: u64,
    /// How many pairs the graph has.
    pairs: u64,
}

impl PairSample {
    /// The pairs of the graph estimated to have predicate `pid`: its subjects with it.
    fn subjects(&self, pid: u64) -> f64 {
        self.predicates.get(&pid).map_or(0.0, |&n| n as f64 * self.pairs as f64 / self.read.max(1) as f64)
    }
}

impl Counts {
    fn new(dataset: &Dataset<'_>, graphs: &[u64]) -> crate::Result<Self> {
        let bg = dataset.bg;
        let (mut quads, mut subjects, mut predicates) = (0u64, 0u64, 0u64);
        for &g in graphs {
            quads += bg.count_ids_raw(Some(g), None, None, None);
            subjects += bg.distinct_subjects_raw(g);
            predicates += bg.distinct_predicates_raw(g);
        }
        let stored: u64 = bg.graph_ids_raw().map(|g| bg.count_ids_raw(Some(g), None, None, None)).sum();
        // No index counts a graph's distinct objects: the store's, in proportion to the graphs' quads.
        let objects = bg.distinct_objects() as f64 * (quads as f64 / stored.max(1) as f64).min(1.0);
        Ok(Counts {
            graphs: graphs.to_vec(),
            totals: Totals {
                quads: (quads as f64).max(1.0),
                subjects: (subjects as f64).max(1.0),
                objects: objects.max(1.0),
                predicates: (predicates as f64).max(1.0),
            },
            predicates: HashMap::new(),
            samples: None,
        })
    }

    /// The figures of triple `t`, none when its predicate is a variable.
    fn shape(&mut self, dataset: &Dataset<'_>, t: &TriplePattern) -> crate::Result<Option<Shape>> {
        let NamedNodePattern::NamedNode(p) = &t.predicate else {
            return Ok(None);
        };
        let Some(pid) = predicate_id(dataset, p)? else {
            return Ok(Some(Shape { rows: 0.0, subjects: 1.0, objects: 1.0, exact: Some(0.0) }));
        };
        let range = dataset.state.ranges.borrow().get(&Node::Predicate(pid)).copied().or_else(|| {
            // A range is kept under the predicate's node, an entity's id when it is one too.
            dataset.predicate_node(pid).ok().and_then(|n| dataset.state.ranges.borrow().get(&n).copied())
        });
        let (rows, objects, subjects) = self.predicate(dataset, pid, range.unwrap_or(Bound::Any))?;
        let exact = match (&t.subject, ground(&t.object)) {
            (TermPattern::Variable(_) | TermPattern::BlankNode(_), Some(object)) => Some(self.matches(dataset, pid, object)?),
            _ => None,
        };
        Ok(Some(Shape { rows, subjects: subjects.max(1.0), objects: objects.max(1.0), exact }))
    }

    /// Exact matches of `?s <p> object` in the graphs.
    fn matches(&self, dataset: &Dataset<'_>, pid: u64, object: oxrdf::Term) -> crate::Result<f64> {
        let Node::Object(oid) = node_of(dataset.bg, object)? else {
            return Ok(0.0);
        };
        Ok(self.graphs.iter().map(|&g| dataset.bg.count_ids_raw(Some(g), None, Some(pid), Some(oid))).sum::<u64>() as f64)
    }

    /// Rows, distinct objects and distinct subjects of predicate `pid`, its objects within `range`.
    fn predicate(&mut self, dataset: &Dataset<'_>, pid: u64, range: Bound) -> crate::Result<(f64, f64, f64)> {
        if range == Bound::Any {
            if let Some(f) = self.predicates.get(&pid) {
                return Ok(*f);
            }
        }
        let bg = dataset.bg;
        let gpos = bg.gpos();
        let (mut rows, mut objects, mut exact_subjects) = (0u64, 0u64, 0u64);
        for &g in &self.graphs {
            let (seconds, thirds) = gpos.under_first(g, pid, range);
            objects += seconds.end - seconds.start;
            rows += thirds.end - thirds.start;
        }
        let subjects = if rows <= EXACT_SUBJECTS {
            for &g in &self.graphs {
                let mut subjects: Vec<u64> = bg.quad_ids_within_raw(g, None, Some(pid), range).map(|q| q.subject).collect();
                subjects.sort_unstable();
                subjects.dedup();
                exact_subjects += subjects.len() as u64;
            }
            exact_subjects as f64
        } else {
            self.sampled_subjects(dataset, pid)?
        };
        // A subject has at most one row an object: at least rows / objects of them, at most rows.
        let least = (rows as f64 / (objects.max(1)) as f64).ceil().max(1.0);
        let figures = (rows as f64, objects as f64, subjects.clamp(least, (rows as f64).max(least)));
        if range == Bound::Any {
            self.predicates.insert(pid, figures);
        }
        Ok(figures)
    }

    /// Distinct subjects of predicate `pid`, from a sample of each graph's
    /// (subject, predicate) pairs: a pair is a row of `GSPO`'s second level.
    fn sampled_subjects(&mut self, dataset: &Dataset<'_>, pid: u64) -> crate::Result<f64> {
        let gspo = dataset.bg.gspo();
        let samples = self.samples.get_or_insert_with(|| {
            let pairs: Vec<(u64, std::ops::Range<u64>)> = self.graphs.iter().map(|&g| (g, gspo.graph_level(g, 1))).collect();
            let total: u64 = pairs.iter().map(|(_, r)| r.end - r.start).sum::<u64>().max(1);
            pairs
                .into_iter()
                .map(|(_, rows)| {
                    let len = rows.end - rows.start;
                    let read = (SAMPLE * len / total).clamp(len.min(64), len);
                    let mut predicates: HashMap<u64, u64> = HashMap::new();
                    for k in 0..read {
                        let row = rows.start + k * len / read.max(1);
                        *predicates.entry(gspo.id_at(1, row)).or_default() += 1;
                    }
                    PairSample { predicates, read, pairs: len }
                })
                .collect()
        });
        Ok(samples.iter().map(|sample| sample.subjects(pid)).sum())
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
