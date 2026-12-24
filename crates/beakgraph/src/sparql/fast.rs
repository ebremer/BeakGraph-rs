//! Aggregates and `DISTINCT` read off the index, where its shape has the
//! answer: the reference's `AggregateCountFastPath` and `DistinctTermFastPath`.
//!
//! - `COUNT(*)`, or `COUNT(?x)` of a variable the pattern binds, of one
//!   triple pattern: its rows, counted as [`BeakGraph::count_ids`] counts
//!   them - a few binary searches and `select1`, no row read;
//! - the same grouped by the graph (`GRAPH ?g`), by the predicate of
//!   `?s ?p ?o`, by the subject of `?s ?p ?o`, by the object of `?s <p> ?o`
//!   (`?class` of `?s a ?class`): the runs of one level of an index;
//! - `DISTINCT ?x`, and `COUNT(DISTINCT ?x)`, of a level of an index: the
//!   graphs, the subjects or predicates of `?s ?p ?o`, the objects of
//!   `?s <p> ?o`, the predicates of `<s> ?p ?o`;
//! - the same of any other variable of one pattern - the objects of
//!   `?s ?p ?o`, the subjects of `?s <p> ?o` - and the counts grouped by it:
//!   the rows read as ids, each counted by the id at that place, in a table
//!   the ids index where they are few enough ([`Tally`]), no term made.
//!
//! The aggregate, or the projection under `DISTINCT`, is replaced by one
//! triple pattern on a reserved predicate, which the dataset answers from the
//! index ([`Fast::rows`]); what the query does with the rows - `HAVING`,
//! `ORDER BY`, `LIMIT`, a join - the evaluator does as before. A count over a
//! default graph that merges several graphs, where a triple two of them hold
//! counts once, is not read off the index.
//!
//! [`BeakGraph::count_ids`]: crate::BeakGraph::count_ids

use std::collections::{BTreeMap, HashMap, HashSet};
use std::hash::BuildHasherDefault;

use oxrdf::{Literal, NamedNode, Variable};
use spargebra::Query;
use spargebra::algebra::{AggregateExpression, AggregateFunction, Expression, GraphPattern};
use spargebra::term::{NamedNodePattern, TermPattern, TriplePattern};

use super::{Dataset, Node, node_of};
use crate::par::FastHasher;

/// The reserved predicate of a fast path: `FAST_PREDICATE` and its index.
pub(super) const FAST_PREDICATE: &str = "urn:x-beakgraph:fast#";
/// The term a fast path's pattern has where it has no variable.
pub(super) const FAST_UNIT: &str = "urn:x-beakgraph:fast";

/// What a fast path's pattern gives: rows of (subject, object).
#[derive(Clone, Debug)]
pub(super) enum Fast {
    /// One row: (unit, the rows of the pattern).
    Count { graphs: Vec<u64>, pattern: [Option<u64>; 3] },
    /// A row a key: (key, its rows).
    CountBy { graphs: Vec<Named>, by: Key },
    /// A row a distinct value: (value, unit).
    Distinct { graphs: Vec<Named>, of: Key },
    /// One row: (unit, how many distinct values).
    CountDistinct { graphs: Vec<Named>, of: Key },
    /// Rows found already: (unit, a group's values) - see `group`.
    Rows(std::rc::Rc<Vec<std::rc::Rc<[Option<Node>]>>>),
    /// The rows of another, worked out already: given to a worker, all or its run of them (`parallel`).
    Given(std::rc::Rc<Vec<(Node, Node)>>),
}

/// A graph read, by id, with the node it is named by in solutions.
pub(super) type Named = (u64, Node);

/// A level of an index whose runs a fast path reads.
#[derive(Clone, Copy, Debug)]
pub(super) enum Key {
    /// The graphs that hold rows of `pattern`.
    Graph { pattern: [Option<u64>; 3] },
    /// The subjects of `?s ?p ?o`: `GSPO`'s first level.
    Subject,
    /// The predicates of `?s ?p ?o`: `GPOS`'s first level.
    Predicate,
    /// The objects of `?s <p> ?o`: `GPOS`'s second level under `p`.
    ObjectOf(u64),
    /// The predicates of `<s> ?p ?o`: `GSPO`'s second level under `s`.
    PredicateOf(u64),
    /// The ids at `place` (0 the subject, 1 the predicate, 2 the object) of
    /// the rows of `pattern`, read row by row.
    At { pattern: [Option<u64>; 3], place: usize },
}

/// Rewrites the shapes a fast path answers; the fast paths, by index.
pub(super) fn query(query: &mut Query, dataset: &Dataset<'_>, cancel: Option<&super::Cancellation>) -> crate::Result<Vec<Fast>> {
    let mut found = Vec::new();
    let pattern = match query {
        Query::Select { pattern, .. } | Query::Construct { pattern, .. } | Query::Describe { pattern, .. } | Query::Ask { pattern, .. } => {
            pattern
        }
    };
    rewrite(pattern, dataset, cancel, &mut found)?;
    Ok(found)
}

/// Looks for the shapes in the default graph's part of `pattern`: not under
/// a `GRAPH` of its own, where the reserved pattern would be asked in a graph.
fn rewrite(
    pattern: &mut GraphPattern,
    dataset: &Dataset<'_>,
    cancel: Option<&super::Cancellation>,
    found: &mut Vec<Fast>,
) -> crate::Result<()> {
    match pattern {
        GraphPattern::Group { inner, variables, aggregates } => {
            if let [only] = aggregates.as_slice()
                && let Some(fast) = group(inner, variables, only, dataset)?
            {
                let (aggregate, _) = only;
                let subject = match variables.first() {
                    Some(k) => TermPattern::Variable(k.clone()),
                    None => TermPattern::NamedNode(NamedNode::new_unchecked(FAST_UNIT)),
                };
                *pattern = reserved(subject, found.len(), TermPattern::Variable(aggregate.clone()));
                found.push(fast);
                return Ok(());
            }
            // Counts over a join: on ids, in workers (see `group`).
            if let Some(rows) = match super::group::plan(inner, variables, aggregates, dataset)? {
                Some(plan) => plan.rows(dataset, cancel)?,
                None => None,
            } {
                grouped(pattern, rows, found);
                return Ok(());
            }
            rewrite(inner, dataset, cancel, found)
        }
        GraphPattern::Distinct { inner } | GraphPattern::Reduced { inner } => {
            if let GraphPattern::Project { inner: projected, variables } = inner.as_mut()
                && let [x] = variables.as_slice()
                && let Some(of) = distinct(projected, x, dataset)?
            {
                let unit = TermPattern::NamedNode(NamedNode::new_unchecked(FAST_UNIT));
                **projected = reserved(TermPattern::Variable(x.clone()), found.len(), unit);
                found.push(Fast::Distinct { graphs: of.0, of: of.1 });
                return Ok(());
            }
            rewrite(inner, dataset, cancel, found)
        }
        // A GRAPH of its own: its inside is not the default graph's.
        GraphPattern::Graph { .. } | GraphPattern::Service { .. } => Ok(()),
        GraphPattern::Join { left, right } => {
            // A grouped subquery joined with a block: only the groups its rows join.
            if !seeded(right, left, dataset, cancel, found)? {
                seeded(left, right, dataset, cancel, found)?;
            }
            rewrite(left, dataset, cancel, found)?;
            rewrite(right, dataset, cancel, found)
        }
        GraphPattern::LeftJoin { left, right, .. }
        | GraphPattern::Union { left, right }
        | GraphPattern::Minus { left, right }
        | GraphPattern::Lateral { left, right } => {
            rewrite(left, dataset, cancel, found)?;
            rewrite(right, dataset, cancel, found)
        }
        GraphPattern::Filter { inner, .. }
        | GraphPattern::Extend { inner, .. }
        | GraphPattern::OrderBy { inner, .. }
        | GraphPattern::Project { inner, .. }
        | GraphPattern::Slice { inner, .. } => rewrite(inner, dataset, cancel, found),
        GraphPattern::Bgp { .. } | GraphPattern::Path { .. } | GraphPattern::Values { .. } => Ok(()),
    }
}

/// `pattern`, a group, made the reserved pattern whose rows are its groups,
/// `rows`: each a tuple whose values bind the group's variables.
fn grouped(pattern: &mut GraphPattern, rows: Vec<super::group::GroupRow>, found: &mut Vec<Fast>) {
    let GraphPattern::Group { inner, variables, aggregates } = &*pattern else { unreachable!("a group") };
    let tuple = Variable::new_unchecked(format!("{}group{}", super::array::INTERNAL, found.len()));
    let unit = TermPattern::NamedNode(NamedNode::new_unchecked(FAST_UNIT));
    let mut rewritten = reserved(unit, found.len(), TermPattern::Variable(tuple.clone()));
    // A key every row of the pattern binds, and a count, is bound in every group: said so
    // (COALESCE with what is never reached) for the evaluator to join on it. A function's
    // value may be unbound, and a hash join on a variable that may be is a join on none.
    let mut bound = HashSet::new();
    super::reorder::certain(inner, &mut bound);
    let counts = aggregates.iter().map(|(_, a)| {
        matches!(a, AggregateExpression::CountSolutions { .. } | AggregateExpression::FunctionCall { name: AggregateFunction::Count, .. })
    });
    let always = variables.iter().map(|v| bound.contains(v)).chain(counts);
    for (i, (v, always)) in variables.iter().chain(aggregates.iter().map(|(v, _)| v)).zip(always).enumerate() {
        let get = Expression::FunctionCall(
            spargebra::algebra::Function::Custom(NamedNode::new_unchecked(super::seq::GET)),
            vec![Expression::Variable(tuple.clone()), Expression::Literal(Literal::from(i as i64 + 1))],
        );
        let expression = if always { Expression::Coalesce(vec![get, Expression::Variable(tuple.clone())]) } else { get };
        rewritten = GraphPattern::Extend { inner: Box::new(rewritten), variable: v.clone(), expression };
    }
    // The group's variables alone, as a group has: the tuple is no term to give out.
    let kept: Vec<Variable> = variables.iter().chain(aggregates.iter().map(|(v, _)| v)).cloned().collect();
    *pattern = GraphPattern::Project { inner: Box::new(rewritten), variables: kept };
    found.push(Fast::Rows(std::rc::Rc::new(rows)));
}

/// `sub`, a grouped subquery joined on all its keys with `other`, which binds
/// them in every row: its groups only those `other`'s rows join, made on ids
/// from the values its keys take there ([`super::group::seeded`]); whether it was.
fn seeded(
    sub: &mut GraphPattern,
    other: &GraphPattern,
    dataset: &Dataset<'_>,
    cancel: Option<&super::Cancellation>,
    found: &mut Vec<Fast>,
) -> crate::Result<bool> {
    /// The group under a subquery's projection: past its `HAVING`s and its aggregates' names.
    fn group_of(p: &mut GraphPattern) -> Option<&mut GraphPattern> {
        match p {
            GraphPattern::Extend { inner, .. } | GraphPattern::Filter { inner, .. } => group_of(inner),
            GraphPattern::Group { .. } => Some(p),
            _ => None,
        }
    }
    let GraphPattern::Project { inner, variables: projected } = sub else { return Ok(false) };
    let Some(group) = group_of(inner) else { return Ok(false) };
    let GraphPattern::Group { inner: block, variables: keys, aggregates } = &*group else { unreachable!("a group") };
    // Joined on every key: each of `other`'s rows joins one group at most, and groups it joins none of are no answer's.
    let (mut in_other, mut in_group) = (HashSet::new(), HashSet::new());
    super::reorder::certain(other, &mut in_other);
    super::reorder::certain(block, &mut in_group);
    if !keys.iter().all(|k| projected.contains(k) && in_other.contains(k) && in_group.contains(k)) {
        return Ok(false);
    }
    let Some(plan) = super::group::seeded(block, keys, aggregates, other, dataset, cancel)? else { return Ok(false) };
    let Some(rows) = plan.rows(dataset, cancel)? else { return Ok(false) };
    grouped(group, rows, found);
    Ok(true)
}

/// The reserved pattern `subject <FAST_PREDICATE n> object`.
fn reserved(subject: TermPattern, n: usize, object: TermPattern) -> GraphPattern {
    let predicate = NamedNodePattern::NamedNode(NamedNode::new_unchecked(format!("{FAST_PREDICATE}{n}")));
    GraphPattern::Bgp { patterns: vec![TriplePattern { subject, predicate, object }] }
}

/// The graphs a pattern reads, and how.
struct Scope {
    /// The graphs, with the nodes they are named by.
    graphs: Vec<Named>,
    /// `GRAPH ?g`: its variable; a row is a quad, graph by graph.
    variable: Option<Variable>,
    /// A merge of several graphs, where a triple two of them hold is one row.
    merged: bool,
}

/// One triple pattern, alone or under a `GRAPH`, with its scope.
fn single(pattern: &GraphPattern, dataset: &Dataset<'_>) -> crate::Result<Option<(Scope, TriplePattern)>> {
    let state = &dataset.state;
    let named = || state.named.iter().map(|(n, g)| (*g, n.clone())).collect::<Vec<_>>();
    let default = || state.default.iter().map(|g| (*g, Node::Object(*g))).collect::<Vec<_>>();
    let (scope, inner) = match pattern {
        GraphPattern::Bgp { .. } => (Scope { graphs: default(), variable: None, merged: state.default.len() > 1 }, pattern),
        GraphPattern::Graph { name, inner } => {
            let scope = match name {
                NamedNodePattern::Variable(v) => Scope { graphs: named(), variable: Some(v.clone()), merged: false },
                NamedNodePattern::NamedNode(n) => {
                    let node = node_of(dataset.bg, n.clone().into())?;
                    if node == state.union_name {
                        Scope { graphs: named(), variable: None, merged: true }
                    } else if state.default_names.contains(&node) {
                        Scope { graphs: default(), variable: None, merged: state.default.len() > 1 }
                    } else {
                        let graphs = state.named_ids.get(&node).map(|g| vec![(*g, node.clone())]).unwrap_or_default();
                        Scope { graphs, variable: None, merged: false }
                    }
                }
            };
            (scope, inner.as_ref())
        }
        _ => return Ok(None),
    };
    let GraphPattern::Bgp { patterns } = inner else { return Ok(None) };
    let [t] = patterns.as_slice() else { return Ok(None) };
    // Each variable once, the graph's too, and no triple term.
    let mut seen = HashSet::new();
    if let Some(v) = &scope.variable {
        seen.insert(v.as_str().to_owned());
    }
    for name in [term_name(&t.subject), predicate_name(&t.predicate), term_name(&t.object)].into_iter().flatten().flatten() {
        if !seen.insert(name) {
            return Ok(None);
        }
    }
    if matches!(t.subject, TermPattern::Triple(_)) || matches!(t.object, TermPattern::Triple(_)) {
        return Ok(None);
    }
    Ok(Some((scope, t.clone())))
}

/// `Some(Some(name))` for a variable or a blank node, `Some(None)` for a term.
fn term_name(t: &TermPattern) -> Option<Option<String>> {
    Some(match t {
        TermPattern::Variable(v) => Some(v.as_str().to_owned()),
        TermPattern::BlankNode(b) => Some(format!("_:{}", b.as_str())),
        _ => None,
    })
}

fn predicate_name(p: &NamedNodePattern) -> Option<Option<String>> {
    Some(match p {
        NamedNodePattern::Variable(v) => Some(v.as_str().to_owned()),
        NamedNodePattern::NamedNode(_) => None,
    })
}

fn is_variable(t: &TermPattern, v: &Variable) -> bool {
    matches!(t, TermPattern::Variable(x) if x == v)
}

fn is_free(t: &TermPattern) -> bool {
    matches!(t, TermPattern::Variable(_) | TermPattern::BlankNode(_))
}

/// The ids of the pattern's terms; `None` for a variable. The outer `None`:
/// a term the store lacks, so no row.
fn ids(t: &TriplePattern, dataset: &Dataset<'_>) -> crate::Result<Option<[Option<u64>; 3]>> {
    let entity = |t: &TermPattern| -> crate::Result<Option<Option<u64>>> {
        Ok(match t {
            TermPattern::NamedNode(n) => match node_of(dataset.bg, n.clone().into())? {
                Node::Object(id) => Some(Some(id)),
                _ => None,
            },
            TermPattern::Literal(l) => match node_of(dataset.bg, l.clone().into())? {
                Node::Object(id) => Some(Some(id)),
                _ => None,
            },
            _ => Some(None),
        })
    };
    let Some(s) = entity(&t.subject)? else { return Ok(None) };
    let p = match &t.predicate {
        NamedNodePattern::Variable(_) => None,
        NamedNodePattern::NamedNode(n) => match super::reorder::predicate_id(dataset, n)? {
            Some(id) => Some(id),
            None => return Ok(None),
        },
    };
    let Some(o) = entity(&t.object)? else { return Ok(None) };
    Ok(Some([s, p, o]))
}

/// The fast path of `GROUP BY variables` with one aggregate over `inner`, if there is one.
fn group(
    inner: &GraphPattern,
    variables: &[Variable],
    aggregate: &(Variable, AggregateExpression),
    dataset: &Dataset<'_>,
) -> crate::Result<Option<Fast>> {
    let Some((scope, t)) = single(inner, dataset)? else { return Ok(None) };
    let binds = |v: &Variable| {
        is_variable(&t.subject, v)
            || matches!(&t.predicate, NamedNodePattern::Variable(x) if x == v)
            || is_variable(&t.object, v)
            || scope.variable.as_ref() == Some(v)
    };
    let (count_rows, distinct) = match &aggregate.1 {
        AggregateExpression::CountSolutions { distinct: false } => (true, None),
        AggregateExpression::FunctionCall { name: AggregateFunction::Count, expr: Expression::Variable(x), distinct } if binds(x) => {
            if *distinct {
                (false, Some(x.clone()))
            } else {
                (true, None)
            }
        }
        _ => return Ok(None),
    };
    let Some(pattern) = ids(&t, dataset)? else {
        // A term the store lacks: no row, which counts as a pattern of graphs without rows.
        return Ok((variables.is_empty() && count_rows).then(|| Fast::Count { graphs: Vec::new(), pattern: [None; 3] }));
    };
    if count_rows {
        if scope.merged {
            return Ok(None);
        }
        return Ok(match variables {
            [] => Some(Fast::Count { graphs: scope.graphs.iter().map(|(g, _)| *g).collect(), pattern }),
            [k] => key(&scope, &t, pattern, k).map(|by| Fast::CountBy { graphs: scope.graphs, by }),
            _ => None,
        });
    }
    match (variables, distinct) {
        ([], Some(x)) => Ok(enumerable(&scope, &t, pattern, &x).map(|of| Fast::CountDistinct { graphs: scope.graphs, of })),
        _ => Ok(None),
    }
}

/// The level whose runs group the rows of `t` by `k`.
fn key(scope: &Scope, t: &TriplePattern, pattern: [Option<u64>; 3], k: &Variable) -> Option<Key> {
    if scope.variable.as_ref() == Some(k) {
        return Some(Key::Graph { pattern });
    }
    match (&t.subject, &t.predicate, &t.object, pattern) {
        (s, NamedNodePattern::Variable(p), o, _) if p == k && is_free(s) && is_free(o) => Some(Key::Predicate),
        (s, NamedNodePattern::Variable(_), o, _) if is_variable(s, k) && is_free(o) => Some(Key::Subject),
        (s, NamedNodePattern::NamedNode(_), o, [None, Some(p), None]) if is_free(s) && is_variable(o, k) => Some(Key::ObjectOf(p)),
        _ => place(t, k).map(|place| Key::At { pattern, place }),
    }
}

/// Where `k` is in `t`: 0 the subject, 1 the predicate, 2 the object.
fn place(t: &TriplePattern, k: &Variable) -> Option<usize> {
    let predicate = matches!(&t.predicate, NamedNodePattern::Variable(x) if x == k);
    [is_variable(&t.subject, k), predicate, is_variable(&t.object, k)].iter().position(|at| *at)
}

/// The level whose ids are the distinct values of `x` in `t`.
fn enumerable(scope: &Scope, t: &TriplePattern, pattern: [Option<u64>; 3], x: &Variable) -> Option<Key> {
    if scope.variable.as_ref() == Some(x) {
        return Some(Key::Graph { pattern });
    }
    match (&t.subject, &t.predicate, &t.object, pattern) {
        (s, NamedNodePattern::Variable(p), o, _) if p == x && is_free(s) && is_free(o) => Some(Key::Predicate),
        (s, NamedNodePattern::Variable(_), o, _) if is_variable(s, x) && is_free(o) => Some(Key::Subject),
        (s, NamedNodePattern::NamedNode(_), o, [None, Some(p), None]) if is_free(s) && is_variable(o, x) => Some(Key::ObjectOf(p)),
        (_, NamedNodePattern::Variable(p), o, [Some(s), None, None]) if p == x && is_free(o) => Some(Key::PredicateOf(s)),
        _ => place(t, x).map(|place| Key::At { pattern, place }),
    }
}

/// `DISTINCT ?x` of `pattern`: its graphs and level, if there is a fast path.
fn distinct(pattern: &GraphPattern, x: &Variable, dataset: &Dataset<'_>) -> crate::Result<Option<(Vec<Named>, Key)>> {
    let Some((scope, t)) = single(pattern, dataset)? else { return Ok(None) };
    let Some(ids) = ids(&t, dataset)? else { return Ok(None) };
    Ok(enumerable(&scope, &t, ids, x).map(|key| (scope.graphs, key)))
}

impl Fast {
    /// The rows of the fast path, as (subject, object) nodes.
    pub(super) fn rows(&self, dataset: &Dataset<'_>) -> crate::Result<Vec<(Node, Node)>> {
        let bg = dataset.bg;
        let unit = node_of(bg, NamedNode::new_unchecked(FAST_UNIT).into())?;
        let mut numbers = Numbers { dataset, nodes: HashMap::new() };
        Ok(match self {
            Fast::Given(rows) => return Ok((**rows).clone()),
            Fast::Count { graphs, pattern: [s, p, o] } => {
                let n: u64 = graphs.iter().map(|&g| bg.count_ids_raw(Some(g), *s, *p, *o)).sum();
                vec![(unit, numbers.node(n)?)]
            }
            Fast::CountBy { graphs, by: Key::At { pattern, place } } => {
                let mut rows = Vec::new();
                for (id, n) in Tally::of(bg, graphs, *pattern, *place).counts() {
                    let key = if *place == 1 { dataset.predicate_node(id)? } else { Node::Object(id) };
                    rows.push((key, numbers.node(n)?));
                }
                rows
            }
            Fast::CountBy { graphs, by } => {
                let mut counts: BTreeMap<u64, u64> = BTreeMap::new();
                let mut names: HashMap<u64, Node> = HashMap::new();
                for (g, name) in graphs {
                    match *by {
                        Key::Graph { pattern: [s, p, o] } => {
                            let n = bg.count_ids_raw(Some(*g), s, p, o);
                            if n > 0 {
                                *counts.entry(*g).or_default() += n;
                                names.insert(*g, name.clone());
                            }
                        }
                        Key::Predicate => bg.gpos().first_level_counts(*g).for_each(|(p, n)| *counts.entry(p).or_default() += n),
                        Key::Subject => bg.gspo().first_level_counts(*g).for_each(|(s, n)| *counts.entry(s).or_default() += n),
                        Key::ObjectOf(p) => {
                            let gpos = bg.gpos();
                            for row in gpos.second_level_under(*g, p) {
                                let leaves = gpos.under(1, row..row + 1);
                                *counts.entry(gpos.id_at(1, row)).or_default() += leaves.end - leaves.start;
                            }
                        }
                        Key::PredicateOf(_) | Key::At { .. } => {}
                    }
                }
                let mut rows = Vec::with_capacity(counts.len());
                for (id, n) in counts {
                    let key = match by {
                        Key::Graph { .. } => names.remove(&id).expect("named"),
                        Key::Predicate => dataset.predicate_node(id)?,
                        _ => Node::Object(id),
                    };
                    rows.push((key, numbers.node(n)?));
                }
                rows
            }
            Fast::Distinct { graphs, of } => {
                let values = distinct_values(dataset, graphs, *of)?;
                values.into_iter().map(|v| (v, unit.clone())).collect()
            }
            Fast::Rows(rows) => rows.iter().map(|r| (unit.clone(), Node::Tuple(std::rc::Rc::clone(r)))).collect(),
            Fast::CountDistinct { graphs, of } => {
                let n = match (graphs.as_slice(), of) {
                    // One graph: the length of a run.
                    ([(g, _)], Key::Subject) => bg.distinct_subjects_raw(*g),
                    ([(g, _)], Key::Predicate) => bg.distinct_predicates_raw(*g),
                    ([(g, _)], Key::ObjectOf(p)) => {
                        let r = bg.gpos().second_level_under(*g, *p);
                        r.end - r.start
                    }
                    _ => distinct_values(dataset, graphs, *of)?.len() as u64,
                };
                vec![(unit, numbers.node(n)?)]
            }
        })
    }
}

/// The distinct values of a level over `graphs`, in the first-seen order.
fn distinct_values(dataset: &Dataset<'_>, graphs: &[Named], of: Key) -> crate::Result<Vec<Node>> {
    let bg = dataset.bg;
    if let Key::At { pattern, place } = of {
        let ids = Tally::of(bg, graphs, pattern, place).first_seen();
        return ids.into_iter().map(|id| if place == 1 { dataset.predicate_node(id) } else { Ok(Node::Object(id)) }).collect();
    }
    let mut seen = HashSet::new();
    let mut values = Vec::new();
    for (g, name) in graphs {
        let (index, depth, rows) = match of {
            Key::Graph { pattern: [s, p, o] } => {
                if bg.count_ids_raw(Some(*g), s, p, o) > 0 && seen.insert(*g) {
                    values.push(name.clone());
                }
                continue;
            }
            Key::Subject => (bg.gspo(), 0, bg.gspo().graph_level(*g, 0)),
            Key::Predicate => (bg.gpos(), 0, bg.gpos().graph_level(*g, 0)),
            Key::ObjectOf(p) => (bg.gpos(), 1, bg.gpos().second_level_under(*g, p)),
            Key::PredicateOf(s) => (bg.gspo(), 1, bg.gspo().second_level_under(*g, s)),
            Key::At { .. } => unreachable!("read above"),
        };
        for row in rows {
            let id = index.id_at(depth, row);
            super::limits::step();
            if seen.insert(id) {
                values.push(match of {
                    Key::Predicate | Key::PredicateOf(_) => dataset.predicate_node(id)?,
                    _ => Node::Object(id),
                });
            }
        }
    }
    Ok(values)
}

/// The rows of a pattern counted by the id at one place: in a table the
/// ids index, where the ids are few enough for one against the rows read,
/// else in a hash table. Each also keeps the order in which ids were first
/// met, which is `DISTINCT`'s.
struct Tally {
    dense: Vec<u64>,
    sparse: HashMap<u64, u64, BuildHasherDefault<FastHasher>>,
    first_seen: Vec<u64>,
}

/// The largest id space counted in a table the ids index: 8M ids, 64 MiB.
const DENSE_IDS: u64 = 1 << 23;

/// The rows from which a scan of a graph with nothing bound is divided
/// among threads, each with its own tally.
const PARALLEL_ROWS: u64 = 1 << 18;

/// The rows tallied that are a step of the query, by which it is stopped.
const ROWS_A_STEP: usize = 4096;

/// The most the threads' tables may take together: 128 MiB.
const PARALLEL_TABLES: u64 = 1 << 27;

impl Tally {
    fn of(bg: &crate::BeakGraph, graphs: &[Named], pattern: [Option<u64>; 3], place: usize) -> Tally {
        Tally::of_on(bg, graphs, pattern, place, PARALLEL_ROWS, crate::par::threads(0))
    }

    /// [`Tally::of`], a graph of `parallel_rows` rows or more divided among
    /// up to `threads` threads.
    fn of_on(
        bg: &crate::BeakGraph,
        graphs: &[Named],
        [s, p, o]: [Option<u64>; 3],
        place: usize,
        parallel_rows: u64,
        threads: usize,
    ) -> Tally {
        let d = bg.dictionary();
        let ids = match place {
            0 => d.num_entities(),
            1 => d.num_predicates(),
            _ => d.num_objects(),
        } + 1;
        let rows: u64 = graphs.iter().map(|(g, _)| bg.count_ids_raw(Some(*g), s, p, o)).sum();
        // A table no larger than the rows it counts, give or take.
        let dense = ids <= DENSE_IDS && ids <= rows.saturating_mul(4).max(4096);
        let new =
            || Tally { dense: if dense { vec![0; ids as usize] } else { Vec::new() }, sparse: HashMap::default(), first_seen: Vec::new() };
        let table = if dense { ids * 8 } else { 0 };
        let threads = threads.min((PARALLEL_TABLES / table.max(1)).max(1) as usize);
        let mut tally = new();
        for (g, _) in graphs {
            let run = bg.gspo_run(*g);
            if [s, p, o] == [None; 3] && threads > 1 && bg.count_ids_raw(Some(*g), None, None, None) >= parallel_rows {
                // The graph's subjects' rows in as many parts as threads,
                // each tallied on its own, put together in their order.
                let step = (run.end - run.start).div_ceil(threads as u64).max(1);
                let parts: Vec<std::ops::Range<u64>> =
                    (run.start..run.end).step_by(step as usize).map(|from| from..(from + step).min(run.end)).collect();
                let jobs: Vec<Box<dyn FnOnce() -> Tally + Send + '_>> = parts
                    .into_iter()
                    .map(|rows| {
                        let new = &new;
                        Box::new(move || {
                            let mut part = new();
                            for (n, q) in bg.quad_ids_rows(*g, rows).enumerate() {
                                if n.is_multiple_of(ROWS_A_STEP) {
                                    super::limits::step();
                                }
                                part.add([q.subject, q.predicate, q.object][place]);
                            }
                            part
                        }) as Box<dyn FnOnce() -> Tally + Send + '_>
                    })
                    .collect();
                for part in crate::par::run_all(threads, jobs) {
                    tally.merge(part);
                }
            } else {
                for (n, q) in bg.quad_ids_raw(*g, s, p, o).enumerate() {
                    if n.is_multiple_of(ROWS_A_STEP) {
                        super::limits::step();
                    }
                    tally.add([q.subject, q.predicate, q.object][place]);
                }
            }
        }
        tally
    }

    /// Adds the tally of rows read after this one's.
    fn merge(&mut self, part: Tally) {
        for id in part.first_seen {
            let n = part.dense.get(id as usize).copied().unwrap_or_else(|| part.sparse[&id]);
            let total = match self.dense.get_mut(id as usize) {
                Some(total) => total,
                None => self.sparse.entry(id).or_default(),
            };
            if *total == 0 {
                self.first_seen.push(id);
            }
            *total += n;
        }
    }

    #[inline]
    fn add(&mut self, id: u64) {
        let n = match self.dense.get_mut(id as usize) {
            Some(n) => n,
            None => self.sparse.entry(id).or_default(),
        };
        if *n == 0 {
            // What grows with what is read: a step of the query, which may be past its memory.
            super::limits::step();
            self.first_seen.push(id);
        }
        *n += 1;
    }

    /// Each id met with its rows, ascending.
    fn counts(mut self) -> Vec<(u64, u64)> {
        self.first_seen.sort_unstable();
        let dense = &self.dense;
        let sparse = &self.sparse;
        self.first_seen.iter().map(|&id| (id, dense.get(id as usize).copied().unwrap_or_else(|| sparse[&id]))).collect()
    }

    /// The ids met, in the order first met.
    fn first_seen(self) -> Vec<u64> {
        self.first_seen
    }
}

/// Counts as nodes: the stored `xsd:integer` when the store holds it.
struct Numbers<'d, 'a> {
    dataset: &'d Dataset<'a>,
    nodes: HashMap<u64, Node>,
}

impl Numbers<'_, '_> {
    fn node(&mut self, n: u64) -> crate::Result<Node> {
        if let Some(node) = self.nodes.get(&n) {
            return Ok(node.clone());
        }
        let node = node_of(self.dataset.bg, Literal::from(i64::try_from(n).unwrap_or(i64::MAX)).into())?;
        self.nodes.insert(n, node.clone());
        Ok(node)
    }
}

/// The fast path a reserved predicate names, by its node.
pub(super) fn index_of(predicate: &Node) -> Option<usize> {
    match predicate {
        Node::Other(t) => match t.as_ref() {
            oxrdf::Term::NamedNode(n) => n.as_str().strip_prefix(FAST_PREDICATE)?.parse().ok(),
            _ => None,
        },
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_scan_divided_among_threads_counts_as_one_thread_does() {
        let path = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../testdata/gen/gen.h5");
        let bg = crate::BeakGraph::open(path).unwrap();
        let mut graphs: Vec<Named> = bg.default_graph_id().unwrap().into_iter().map(|g| (g, Node::Object(g))).collect();
        graphs.extend(bg.named_graph_ids().unwrap().into_iter().map(|g| (g, Node::Object(g))));
        for place in 0..3 {
            let one = Tally::of_on(&bg, &graphs, [None; 3], place, u64::MAX, 1);
            let (seen, counts) = (one.first_seen.clone(), one.counts());
            assert!(counts.len() > 1, "place {place}: some ids");
            for threads in [3, 7] {
                let divided = Tally::of_on(&bg, &graphs, [None; 3], place, 0, threads);
                assert_eq!(divided.first_seen, seen, "place {place}, {threads} threads: the order first met");
                assert_eq!(divided.counts(), counts, "place {place}, {threads} threads: the counts");
            }
        }
    }
}
