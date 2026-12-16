//! A group over a cross product, grouped on one side of it.
//!
//! A `GROUP BY` whose pattern is parts that share no variable - a cross
//! product - and whose aggregates read one part alone, and give the same
//! value however many times each of its rows comes (`MIN`, `MAX`, and
//! `COUNT` of distinct values), groups that part alone on its own keys and
//! joins the groups with the distinct values the other parts give their
//! keys: each row of the product is one of the part's rows, as many times as
//! the other parts have rows, so a group of the product is a group of the
//! part, once for each distinct value of the other keys.
//!
//! OKN's `sockg` changes of SOC group 2,840 samples by field and the
//! irrigation of each of 774 treatments the pattern does not join them to,
//! 2.2 million rows for 18 groups: 2.6 s of the query's 3.8.
//!
//! Only where the part has a key of its own - with none, its one group over
//! no rows would be joined with the others' keys, where the product has no
//! row and no group - and where nothing in the pattern is asked again for each
//! row of the product: no `EXISTS`, and no expression that is not the same
//! each time it is asked (`RAND`, `BNODE`). What the parts are is read through
//! the group's filters, joins, `BIND`s and patterns of triples; anything
//! else - an `OPTIONAL`, a `UNION`, a subquery - is a part
//! whole, joined to the others by the variables in its scope.

use std::collections::HashSet;

use spargebra::algebra::{AggregateExpression, AggregateFunction, Expression, GraphPattern};
use spargebra::term::{TermPattern, TriplePattern, Variable};

use super::reorder::{conjuncts_of, expression_vars, has_exists, stable, visible};
use super::walk;

/// Rewrites every group of `pattern` that is such a group.
pub(super) fn query(pattern: &mut GraphPattern) {
    walk::patterns(pattern, &mut |p| {
        if let Some(apart) = grouped_apart(p) {
            *p = apart;
        }
    });
}

/// What joins one part to another: a variable, or a blank node of a pattern of triples.
#[derive(Clone, PartialEq, Eq, Hash)]
enum Name {
    Variable(Variable),
    Blank(String),
}

/// One thing in a group's pattern, with the names it is joined by.
struct Item {
    names: HashSet<Name>,
}

/// `p`, a group over a cross product grouped on one side, as that side's
/// groups joined with the others' keys; `None` where it is not one.
fn grouped_apart(p: &GraphPattern) -> Option<GraphPattern> {
    let GraphPattern::Group { inner, variables: keys, aggregates } = p else { return None };
    if aggregates.is_empty() || !aggregates.iter().all(|(_, a)| repeatable(a)) {
        return None;
    }
    let mut items = Vec::new();
    items_of(inner, &mut items)?;
    let part = parts(&items);
    let count = part.iter().copied().max().map_or(0, |m| m + 1);
    if count < 2 {
        return None;
    }
    // The part each name is in.
    let part_of = |n: &Name| items.iter().zip(&part).find(|(item, _)| item.names.contains(n)).map(|(_, &k)| k);
    // The aggregates' part: every variable they read in one part.
    let mut read = HashSet::new();
    for (_, a) in aggregates {
        if let AggregateExpression::FunctionCall { expr, .. } = a {
            expression_vars(expr, true, &mut read);
        }
    }
    let read: HashSet<usize> = read.iter().filter_map(|v| part_of(&Name::Variable(v.clone()))).collect();
    let [side] = read.into_iter().collect::<Vec<_>>()[..] else { return None };
    // Each key in a part; the side's keys at least one.
    let mut own = Vec::new();
    let mut others = Vec::new();
    for k in keys {
        match part_of(&Name::Variable(k.clone()))? {
            s if s == side => own.push(k.clone()),
            _ => others.push(k.clone()),
        }
    }
    if own.is_empty() {
        return None;
    }
    // An aggregate named as a variable of the other parts would join them.
    let outside: HashSet<&Name> = items.iter().zip(&part).filter(|(_, k)| **k != side).flat_map(|(i, _)| &i.names).collect();
    if aggregates.iter().any(|(v, _)| outside.contains(&Name::Variable(v.clone()))) {
        return None;
    }
    let mut next = 0;
    let this = only(inner, &|k| k == side, &part, &mut next);
    let mut next = 0;
    let rest = only(inner, &|k| k != side, &part, &mut next);
    let grouped = GraphPattern::Group { inner: Box::new(this), variables: own, aggregates: aggregates.clone() };
    let keyed = GraphPattern::Distinct { inner: Box::new(GraphPattern::Project { inner: Box::new(rest), variables: others }) };
    Some(GraphPattern::Join { left: Box::new(grouped), right: Box::new(keyed) })
}

/// Whether `a` gives the same value however many times each row comes.
fn repeatable(a: &AggregateExpression) -> bool {
    let AggregateExpression::FunctionCall { name, distinct, .. } = a else { return false };
    match name {
        AggregateFunction::Min | AggregateFunction::Max => true,
        AggregateFunction::Custom(n) => n.as_str() == super::stored::MIN || n.as_str() == super::stored::MAX,
        AggregateFunction::Count => *distinct,
        _ => false,
    }
}

/// The things of `p`, in the order [`only`] meets them: its filters'
/// conjuncts, its `BIND`s, its triples, and each other pattern whole. `None`
/// where one would be asked again for each row.
fn items_of(p: &GraphPattern, out: &mut Vec<Item>) -> Option<()> {
    match p {
        GraphPattern::Filter { expr, inner } => {
            let mut conjuncts = Vec::new();
            conjuncts_of(expr, &mut conjuncts);
            for c in &conjuncts {
                out.push(Item { names: expression_names(c)? });
            }
            items_of(inner, out)
        }
        GraphPattern::Join { left, right } => {
            items_of(left, out)?;
            items_of(right, out)
        }
        GraphPattern::Extend { inner, variable, expression } => {
            items_of(inner, out)?;
            let mut names = expression_names(expression)?;
            names.insert(Name::Variable(variable.clone()));
            out.push(Item { names });
            Some(())
        }
        GraphPattern::Bgp { patterns } => {
            for t in patterns {
                let mut names = HashSet::new();
                triple_names(t, &mut names);
                out.push(Item { names });
            }
            Some(())
        }
        other => {
            out.push(Item { names: visible(other).into_iter().map(Name::Variable).collect() });
            Some(())
        }
    }
}

/// The variables `e` reads; `None` where it is asked again for each row.
fn expression_names(e: &Expression) -> Option<HashSet<Name>> {
    if has_exists(e) || !stable(e) {
        return None;
    }
    let mut vars = HashSet::new();
    expression_vars(e, false, &mut vars);
    Some(vars.into_iter().map(Name::Variable).collect())
}

fn triple_names(t: &TriplePattern, out: &mut HashSet<Name>) {
    fn term(t: &TermPattern, out: &mut HashSet<Name>) {
        match t {
            TermPattern::Variable(v) => {
                out.insert(Name::Variable(v.clone()));
            }
            TermPattern::BlankNode(b) => {
                out.insert(Name::Blank(b.as_str().to_owned()));
            }
            TermPattern::Triple(t) => triple_names(t, out),
            TermPattern::NamedNode(_) | TermPattern::Literal(_) => {}
        }
    }
    term(&t.subject, out);
    if let spargebra::term::NamedNodePattern::Variable(v) = &t.predicate {
        out.insert(Name::Variable(v.clone()));
    }
    term(&t.object, out);
}

/// The part of each item: items that share a name are in one part. A
/// thing with no name - a filter of constants, a triple of terms - is in the
/// first item's part.
fn parts(items: &[Item]) -> Vec<usize> {
    let mut root: Vec<usize> = (0..items.len()).collect();
    fn find(root: &mut [usize], mut i: usize) -> usize {
        while root[i] != i {
            root[i] = root[root[i]];
            i = root[i];
        }
        i
    }
    for i in 0..items.len() {
        for j in 0..i {
            if !items[i].names.is_disjoint(&items[j].names) {
                let (a, b) = (find(&mut root, i), find(&mut root, j));
                if a != b {
                    root[a.max(b)] = a.min(b);
                }
            }
        }
        if items[i].names.is_empty() && i > 0 {
            let (a, b) = (find(&mut root, i), find(&mut root, 0));
            root[a.max(b)] = a.min(b);
        }
    }
    // Numbered from 0 in the order the parts first come.
    let mut numbers: Vec<Option<usize>> = vec![None; items.len()];
    let mut count = 0;
    (0..items.len())
        .map(|i| {
            let r = find(&mut root, i);
            *numbers[r].get_or_insert_with(|| {
                count += 1;
                count - 1
            })
        })
        .collect()
}

/// `p` with only the items of the parts `keep` takes: the others' triples,
/// `BIND`s and filters left out, an empty pattern where a whole one was, the
/// rest where it was. Its rows are the product's rows cut to the parts' own
/// variables: what is kept reads only those. Walks `p` as [`items_of`] does,
/// `next` the number of the item it is at.
fn only(p: &GraphPattern, keep: &dyn Fn(usize) -> bool, part: &[usize], next: &mut usize) -> GraphPattern {
    match p {
        GraphPattern::Filter { expr, inner } => {
            let mut conjuncts = Vec::new();
            conjuncts_of(expr, &mut conjuncts);
            let kept: Vec<Expression> = conjuncts
                .into_iter()
                .filter(|_| {
                    *next += 1;
                    keep(part[*next - 1])
                })
                .collect();
            let inner = only(inner, keep, part, next);
            match kept.into_iter().reduce(|a, b| Expression::And(Box::new(a), Box::new(b))) {
                Some(expr) => GraphPattern::Filter { expr, inner: Box::new(inner) },
                None => inner,
            }
        }
        GraphPattern::Join { left, right } => {
            let left = only(left, keep, part, next);
            let right = only(right, keep, part, next);
            match (empty(&left), empty(&right)) {
                (true, _) => right,
                (_, true) => left,
                _ => GraphPattern::Join { left: Box::new(left), right: Box::new(right) },
            }
        }
        GraphPattern::Extend { inner, variable, expression } => {
            let inner = only(inner, keep, part, next);
            *next += 1;
            if keep(part[*next - 1]) {
                GraphPattern::Extend { inner: Box::new(inner), variable: variable.clone(), expression: expression.clone() }
            } else {
                inner
            }
        }
        GraphPattern::Bgp { patterns } => {
            let patterns = patterns
                .iter()
                .filter(|_| {
                    *next += 1;
                    keep(part[*next - 1])
                })
                .cloned()
                .collect();
            GraphPattern::Bgp { patterns }
        }
        other => {
            *next += 1;
            if keep(part[*next - 1]) { other.clone() } else { GraphPattern::default() }
        }
    }
}

/// The pattern of one row and no variable.
fn empty(p: &GraphPattern) -> bool {
    matches!(p, GraphPattern::Bgp { patterns } if patterns.is_empty())
}
