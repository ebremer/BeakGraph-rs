//! Where `spareval` evaluates a query otherwise than SPARQL does - and the
//! reference's Jena, which follows the W3C suites there - made right by
//! rewriting the query before it is evaluated.
//!
//! - **`GRAPH ?g { P }`.** SPARQL evaluates `P` in each named graph and joins
//!   the graph's name to what it gives; inside `P`, `?g` is not bound.
//!   `spareval` instead puts `?g` in the graph position of each triple of
//!   `P`, which is the same only when every solution of `P` comes from its
//!   triples and `P` does not mention `?g`. Where it does not - a `VALUES`, a
//!   subquery, a `MINUS`, a nested `GRAPH`, `?g` itself in a filter or an
//!   `OPTIONAL` - [`graphs`] spells out the evaluation: a union over the
//!   named graphs of `GRAPH <g> { P }` joined with `VALUES ?g { <g> }`.
//! - **A zero-length path from a constant.** `<a> :p* ?x` holds `?x = <a>`
//!   even when `<a>` is in no triple; `spareval` gives nothing then. The
//!   rewrite adds the constant to the path's answers ([`query`]).
//! - **`BNODE(str)`** is one blank node for a string within one solution, a
//!   new one in the next (Jena's `E_BNode`, keyed on the binding); `spareval`
//!   keeps one node for a string across solutions. [`BNODE`] is keyed on the
//!   string and on the values of the solution it is evaluated in.
//! - **A subquery's own variable.** One it does not select is another than the
//!   one of that name outside it. `sparopt` takes it for bound where the
//!   subquery is run once a row that has a value for the other, and applies a
//!   filter that reads it before the pattern that binds it. [`subqueries`] gives
//!   it a name of its own (Jena's `TransformScopeRename`).
//! - **`GROUP_CONCAT`** gives a simple literal of the strings `STR` makes of
//!   its values (Jena's `AccGroupConcat`): `spareval` keeps a language tag its
//!   values share, and fails on a value that is not a string.

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};

use oxrdf as ox;
use spareval::QueryEvaluator;
use spargebra::Query;
use spargebra::algebra::{AggregateExpression, AggregateFunction, Expression, Function, GraphPattern, PropertyPathExpression};
use spargebra::term::{GroundTerm, NamedNodePattern, TermPattern, Variable};

use super::walk;

/// The function `BNODE(s)` is made into: `BNODE` of `s` in the solution the
/// arguments after `s` are the values of.
pub(super) const BNODE: &str = "urn:x-beakgraph:bnode";

/// The datatype of what stands for an unbound variable among [`BNODE`]'s
/// arguments.
const UNBOUND: &str = "urn:x-beakgraph:unbound";

const XSD_STRING: &str = "http://www.w3.org/2001/XMLSchema#string";

/// Rewrites the paths, `BNODE` and `GROUP_CONCAT` of `query`; says whether it
/// now calls [`BNODE`].
pub(super) fn query(query: &mut Query) -> bool {
    let mut bnode = false;
    walk::patterns(walk::pattern_of(query), &mut |p| {
        if matches!(p, GraphPattern::Path { .. }) {
            return zero_length(p);
        }
        match p {
            GraphPattern::Extend { inner, expression, .. } => {
                let mut base: &GraphPattern = inner;
                while let GraphPattern::Extend { inner, .. } = base {
                    base = inner;
                }
                let mut keys = Vec::new();
                base.on_in_scope_variable(|v| keys.push(v.clone()));
                keys.sort_by(|a, b| a.as_str().cmp(b.as_str()));
                walk::expressions(expression, &mut |e| {
                    if let Expression::FunctionCall(Function::BNode, args) = e
                        && let [arg] = args.as_slice()
                    {
                        let mut call = vec![arg.clone()];
                        call.extend(keys.iter().map(|v| {
                            Expression::Coalesce(vec![
                                Expression::Variable(v.clone()),
                                Expression::Literal(ox::Literal::new_typed_literal("", ox::NamedNode::new_unchecked(UNBOUND))),
                            ])
                        }));
                        *e = Expression::FunctionCall(Function::Custom(ox::NamedNode::new_unchecked(BNODE)), call);
                        bnode = true;
                    }
                });
            }
            GraphPattern::Group { aggregates, .. } => {
                for (_, a) in aggregates {
                    if let AggregateExpression::FunctionCall { name: AggregateFunction::GroupConcat { .. }, expr, distinct } = a {
                        // DISTINCT is of the terms, and `STR` makes one of two: `stored`'s.
                        if *distinct {
                            continue;
                        }
                        let value = std::mem::replace(expr, Expression::Variable(Variable::new_unchecked("_")));
                        *expr = Expression::FunctionCall(Function::Str, vec![value]);
                    }
                }
            }
            _ => {}
        }
    });
    bnode
}

/// Gives each variable a subquery of `query` does not select, and that is
/// named as one outside of it, a name of its own: with a space, so that no
/// query has it.
pub(super) fn subqueries(query: &mut Query) {
    let count = |p: &GraphPattern| {
        let mut uses: HashMap<Variable, usize> = HashMap::new();
        walk::variables(p, &mut |v| *uses.entry(v.clone()).or_default() += 1);
        uses
    };
    let p = walk::pattern_of(query);
    let mut all = count(p);
    let mut renamed = 0usize;
    walk::patterns(p, &mut |p| {
        let GraphPattern::Project { inner, variables } = p else { return };
        let selected: HashSet<&Variable> = variables.iter().collect();
        let mut own: Vec<(Variable, usize)> =
            count(inner).into_iter().filter(|(v, uses)| !selected.contains(v) && all.get(v).is_some_and(|all| all > uses)).collect();
        own.sort_unstable_by(|(a, _), (b, _)| a.as_str().cmp(b.as_str()));
        let mut names = HashMap::new();
        for (v, uses) in own {
            renamed += 1;
            let name = Variable::new_unchecked(format!("{} subquery {renamed}", v.as_str()));
            all.entry(v.clone()).and_modify(|all| *all -= uses);
            all.insert(name.clone(), uses);
            names.insert(v, name);
        }
        if !names.is_empty() {
            walk::rename(inner, &names);
        }
    });
}

/// A constant, as a path's end may be one.
fn constant(t: &TermPattern) -> Option<GroundTerm> {
    match t {
        TermPattern::NamedNode(n) => Some(GroundTerm::NamedNode(n.clone())),
        TermPattern::Literal(l) => Some(GroundTerm::Literal(l.clone())),
        _ => None,
    }
}

/// `p`, a path pattern, with what its zero-length step gives from a constant
/// end that is in no triple.
fn zero_length(p: &mut GraphPattern) {
    let GraphPattern::Path { subject, path, object } = &*p else { return };
    let (one_or_more, inner) = match path {
        PropertyPathExpression::ZeroOrMore(inner) => (true, (**inner).clone()),
        PropertyPathExpression::ZeroOrOne(inner) => (false, (**inner).clone()),
        _ => return,
    };
    // The path's answers and the constant, each once.
    let with = |v: &Variable, c: GroundTerm| GraphPattern::Distinct {
        inner: Box::new(GraphPattern::Union {
            left: Box::new(p.clone()),
            right: Box::new(GraphPattern::Values { variables: vec![v.clone()], bindings: vec![vec![Some(c)]] }),
        }),
    };
    let rewritten = match (constant(subject), constant(object), subject, object) {
        // Two constants: the same one always matches; two others through a step or more.
        (Some(s), Some(o), _, _) if s == o => GraphPattern::Bgp { patterns: Vec::new() },
        (Some(_), Some(_), _, _) => GraphPattern::Path {
            subject: subject.clone(),
            path: if one_or_more { PropertyPathExpression::OneOrMore(Box::new(inner)) } else { inner },
            object: object.clone(),
        },
        (Some(c), None, _, TermPattern::Variable(v)) | (None, Some(c), TermPattern::Variable(v), _) => with(v, c),
        _ => return,
    };
    *p = rewritten;
}

/// `evaluator` with [`BNODE`].
pub(super) fn with_bnode(evaluator: QueryEvaluator) -> QueryEvaluator {
    type Nodes = Arc<Mutex<HashMap<Vec<ox::Term>, ox::BlankNode>>>;
    let nodes = Nodes::default();
    evaluator.with_custom_function(ox::NamedNode::new_unchecked(BNODE), move |args| {
        // Jena takes an xsd:string only.
        match args.first() {
            Some(ox::Term::Literal(l)) if l.datatype().as_str() == XSD_STRING => {}
            _ => return None,
        }
        let mut nodes = nodes.lock().unwrap_or_else(|e| e.into_inner());
        Some(nodes.entry(args.to_vec()).or_default().clone().into())
    })
}

/// Rewrites each `GRAPH ?g { P }` of `query` that `spareval` would evaluate
/// otherwise than SPARQL into a union over `names`, the dataset's named
/// graphs (see the module's documentation); and a `GRAPH <g> { P }` whose
/// `P` gives solutions without triples into nothing, when `is_graph` says the
/// dataset has no graph `<g>`. An error where that would make more than
/// [`PATTERNS`] patterns: one within another is made as often as there are
/// graphs, for each of them.
pub(super) fn graphs(query: &mut Query, names: &[ox::NamedNode], is_graph: &dyn Fn(&ox::NamedNode) -> bool) -> crate::Result<()> {
    graphs_past(SMALL, query, names, is_graph)
}

/// [`graphs`], a `GRAPH ?g` made into more than `small` patterns taken [`apart`].
fn graphs_past(small: usize, query: &mut Query, names: &[ox::NamedNode], is_graph: &dyn Fn(&ox::NamedNode) -> bool) -> crate::Result<()> {
    let mut made = 0usize;
    walk::patterns(walk::pattern_of(query), &mut |p| {
        if let GraphPattern::Graph { name: NamedNodePattern::NamedNode(name), inner } = p {
            if blind(inner) && !is_graph(name) {
                *p = GraphPattern::Values { variables: Vec::new(), bindings: Vec::new() };
            }
            return;
        }
        let GraphPattern::Graph { name: NamedNodePattern::Variable(g), inner } = p else { return };
        if made > PATTERNS || (!blind(inner) && !walk::mentions(inner, g)) {
            return;
        }
        let g = g.clone();
        let mut inner = std::mem::replace(&mut **inner, GraphPattern::Bgp { patterns: Vec::new() });
        let small = walk::size(&mut inner).saturating_mul(names.len()) <= small;
        *p = if small { in_each(&g, inner, names, &mut made) } else { apart(&g, inner, names, &mut made) };
    });
    if made > PATTERNS {
        return Err(crate::Error::Query(format!(
            "the query is too long to evaluate: its GRAPH ?g within one another are {made} patterns or more over {} graphs",
            names.len()
        )));
    }
    Ok(())
}

/// The patterns [`graphs`] may make of a query's. The evaluator plans each,
/// which no switch stops.
const PATTERNS: usize = 1 << 19;

/// The patterns a `GRAPH ?g` may be made into as it is written, before what in
/// it no graph changes is taken out ([`apart`]).
const SMALL: usize = 1 << 12;

/// `GRAPH ?g { inner }` as the union of `inner` in each graph of `names`,
/// joined with its name; how many patterns that is added to `made`, and none
/// of them made past [`PATTERNS`].
fn in_each(g: &Variable, mut inner: GraphPattern, names: &[ox::NamedNode], made: &mut usize) -> GraphPattern {
    let size = walk::size(&mut inner);
    *made = made.saturating_add(size.saturating_mul(names.len()));
    let nothing = || GraphPattern::Values { variables: vec![g.clone()], bindings: Vec::new() };
    if *made > PATTERNS {
        return nothing();
    }
    super::limits::copying(size, names.len());
    let branches = names.iter().map(|name| GraphPattern::Join {
        left: Box::new(named(g, std::slice::from_ref(name))),
        right: Box::new(GraphPattern::Graph { name: NamedNodePattern::NamedNode(name.clone()), inner: Box::new(inner.clone()) }),
    });
    union(branches.collect()).unwrap_or_else(nothing)
}

/// `VALUES ?g` of `names`.
fn named(g: &Variable, names: &[ox::NamedNode]) -> GraphPattern {
    let bindings = names.iter().map(|name| vec![Some(GroundTerm::NamedNode(name.clone()))]).collect();
    GraphPattern::Values { variables: vec![g.clone()], bindings }
}

/// `GRAPH ?g { inner }` with what is the same in every graph, a `GRAPH` in it
/// first of all, once and beside it: `GRAPH ?g { A GRAPH ?h { B } }` is
/// `GRAPH ?g { A }` joined with `GRAPH ?h { B }`, which over 300 graphs is
/// not made 300 times, each of them 300 patterns.
fn apart(g: &Variable, inner: GraphPattern, names: &[ox::NamedNode], made: &mut usize) -> GraphPattern {
    // Read where `?g` is bound, where it was not: only what does not name it.
    let free = |e: &Expression| {
        let mut named = reads(e);
        walk::expression_variables(e, &mut |v| named |= v == g);
        !named
    };
    let beside = |p: &GraphPattern| anywhere(p) && !walk::mentions(p, g);
    match inner {
        p if anywhere(&p) => GraphPattern::Join { left: Box::new(named(g, names)), right: Box::new(p) },
        GraphPattern::Join { left, right } if anywhere(&right) => {
            GraphPattern::Join { left: Box::new(apart(g, *left, names, made)), right }
        }
        GraphPattern::Join { left, right } if anywhere(&left) => {
            GraphPattern::Join { left, right: Box::new(apart(g, *right, names, made)) }
        }
        GraphPattern::LeftJoin { left, right, expression } if beside(&right) && expression.as_ref().is_none_or(free) => {
            GraphPattern::LeftJoin { left: Box::new(apart(g, *left, names, made)), right, expression }
        }
        GraphPattern::Minus { left, right } if beside(&right) => {
            GraphPattern::Minus { left: Box::new(apart(g, *left, names, made)), right }
        }
        GraphPattern::Filter { expr, inner } if free(&expr) => {
            GraphPattern::Filter { expr, inner: Box::new(apart(g, *inner, names, made)) }
        }
        GraphPattern::Extend { inner, variable, expression } if variable != *g && free(&expression) => {
            GraphPattern::Extend { inner: Box::new(apart(g, *inner, names, made)), variable, expression }
        }
        inner if !blind(&inner) && !walk::mentions(&inner, g) => {
            GraphPattern::Graph { name: NamedNodePattern::Variable(g.clone()), inner: Box::new(inner) }
        }
        inner => in_each(g, inner, names, made),
    }
}

/// Whether `p` gives the same in every graph: each triple it reads is in a
/// `GRAPH` of its own, and it makes nothing that is new each time it is made.
fn anywhere(p: &GraphPattern) -> bool {
    let all = |e: &Expression| !reads(e) && !makes_new(e);
    match p {
        GraphPattern::Bgp { patterns } => patterns.is_empty(),
        GraphPattern::Path { .. } => false,
        GraphPattern::Values { .. } | GraphPattern::Graph { .. } => true,
        GraphPattern::Join { left, right }
        | GraphPattern::Union { left, right }
        | GraphPattern::Minus { left, right }
        | GraphPattern::Lateral { left, right } => anywhere(left) && anywhere(right),
        GraphPattern::LeftJoin { left, right, expression } => anywhere(left) && anywhere(right) && expression.as_ref().is_none_or(all),
        GraphPattern::Filter { expr, inner } => anywhere(inner) && all(expr),
        GraphPattern::Extend { inner, expression, .. } => anywhere(inner) && all(expression),
        // A subquery is left as it is written.
        _ => false,
    }
}

/// Whether `e` calls what gives another value each time: a graph's is not the next one's.
fn makes_new(e: &Expression) -> bool {
    let mut found = false;
    walk::expressions(&mut e.clone(), &mut |e| {
        found |= match e {
            Expression::FunctionCall(Function::Rand | Function::Uuid | Function::StrUuid | Function::BNode, _) => true,
            Expression::FunctionCall(Function::Custom(f), _) => f.as_str() == BNODE,
            _ => false,
        };
    });
    found
}

/// Whether `e` reads triples: it holds an `EXISTS`.
fn reads(e: &Expression) -> bool {
    let mut found = false;
    walk::exists(&mut e.clone(), &mut |_| found = true);
    found
}

/// The union of `branches`, in their order, no deeper than it must be: one
/// for each graph of a store of thousands, each inside the next, is deeper
/// than the stack of what reads it.
fn union(mut branches: Vec<GraphPattern>) -> Option<GraphPattern> {
    while branches.len() > 1 {
        let mut pairs = Vec::with_capacity(branches.len().div_ceil(2));
        let mut each = branches.into_iter();
        while let Some(left) = each.next() {
            pairs.push(match each.next() {
                Some(right) => GraphPattern::Union { left: Box::new(left), right: Box::new(right) },
                None => left,
            });
        }
        branches = pairs;
    }
    branches.pop()
}

/// Whether `p` holds what gives solutions without its triples, or what
/// `spareval` evaluates outside the graph `GRAPH` names: a `VALUES`, a
/// subquery, a `MINUS`, another `GRAPH`, a `SERVICE`, in it or in an `EXISTS`
/// in it.
fn blind(p: &GraphPattern) -> bool {
    match p {
        GraphPattern::Bgp { .. } | GraphPattern::Path { .. } => false,
        GraphPattern::Join { left, right } | GraphPattern::Union { left, right } | GraphPattern::Lateral { left, right } => {
            blind(left) || blind(right)
        }
        GraphPattern::LeftJoin { left, right, expression } => {
            blind(left) || blind(right) || expression.as_ref().is_some_and(blind_expression)
        }
        GraphPattern::Filter { expr, inner } => blind(inner) || blind_expression(expr),
        GraphPattern::Extend { inner, expression, .. } => blind(inner) || blind_expression(expression),
        _ => true,
    }
}

fn blind_expression(e: &Expression) -> bool {
    match e {
        Expression::Exists(p) => blind(p),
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
        | Expression::Divide(a, b) => blind_expression(a) || blind_expression(b),
        Expression::In(a, list) => blind_expression(a) || list.iter().any(blind_expression),
        Expression::UnaryPlus(a) | Expression::UnaryMinus(a) | Expression::Not(a) => blind_expression(a),
        Expression::If(a, b, c) => blind_expression(a) || blind_expression(b) || blind_expression(c),
        Expression::Coalesce(list) | Expression::FunctionCall(_, list) => list.iter().any(blind_expression),
        Expression::NamedNode(_) | Expression::Literal(_) | Expression::Variable(_) | Expression::Bound(_) => false,
    }
}

#[cfg(test)]
mod tests {
    use spareval::{QueryEvaluator, QueryResults};
    use spargebra::SparqlParser;

    use super::*;

    /// What is taken out of a `GRAPH ?g` and put beside it gives the answers
    /// it gives in each graph.
    #[test]
    fn a_graph_taken_apart_gives_what_it_gives_in_each() {
        let iri = |s: &str| ox::NamedNode::new_unchecked(format!("urn:{s}"));
        let mut data = ox::Dataset::new();
        for (s, p, o, g) in [
            ("a", "p", "b", "g1"),
            ("b", "p", "c", "g1"),
            ("a", "q", "g2", "g1"),
            ("b", "p", "c", "g2"),
            ("c", "q", "a", "g2"),
            ("c", "p", "a", "g3"),
            ("a", "p", "g1", "g3"),
        ] {
            data.insert(&ox::Quad::new(iri(s), iri(p), iri(o), iri(g)));
        }
        let names = ["g1", "g2", "g3"].map(iri);
        let solutions = |small: usize, text: &str| {
            let mut query = SparqlParser::new().parse_query(text).unwrap_or_else(|e| panic!("{text}: {e}"));
            graphs_past(small, &mut query, &names, &|g| names.contains(g)).unwrap();
            let size = walk::size(walk::pattern_of(&mut query));
            let QueryResults::Solutions(rows) = QueryEvaluator::new().prepare(&query).execute(&data).unwrap() else { panic!("a SELECT") };
            let mut rows: Vec<String> = rows
                .map(|row| {
                    let row = row.unwrap();
                    let mut row: Vec<String> = row.iter().map(|(v, t)| format!("{v}={t}")).collect();
                    row.sort();
                    row.join(" ")
                })
                .collect();
            rows.sort();
            (rows, size)
        };
        for inner in [
            "GRAPH ?h { ?s <urn:p> ?o }",
            "GRAPH ?g { ?s <urn:p> ?o }",
            "GRAPH ?g { GRAPH ?g { ?s <urn:q> ?o } }",
            "?s <urn:p> ?o GRAPH ?h { ?o <urn:p> ?z MINUS { ?z <urn:q> ?y } }",
            "?s <urn:p> ?o GRAPH ?g { ?o ?q ?z MINUS { ?z <urn:q> ?y } }",
            "GRAPH ?h { ?o ?q ?z } ?s <urn:p> ?o",
            "?s <urn:p> ?o GRAPH ?h { ?o <urn:p> ?z } FILTER(?z != ?s)",
            "?s <urn:p> ?o GRAPH ?h { ?o <urn:p> ?z } FILTER(!BOUND(?g))",
            "?s <urn:p> ?o GRAPH ?h { ?o <urn:p> ?z } FILTER EXISTS { ?z <urn:p> ?s }",
            "?s <urn:p> ?o GRAPH ?h { ?o <urn:p> ?z } BIND(STR(?z) AS ?n)",
            "?s <urn:p> ?o GRAPH ?h { ?o <urn:p> ?z } BIND(COALESCE(?g, 1) AS ?n)",
            "?s <urn:p> ?o OPTIONAL { GRAPH ?h { ?o <urn:q> ?z } FILTER(?s != ?z) }",
            "?s <urn:p> ?o OPTIONAL { GRAPH ?h { ?o <urn:q> ?g } }",
            "?s <urn:p> ?o OPTIONAL { GRAPH ?h { ?o <urn:q> ?z } FILTER(BOUND(?g)) }",
            "?s <urn:p> ?o MINUS { GRAPH ?h { ?o <urn:q> ?z } }",
            "?s <urn:p> ?o MINUS { GRAPH ?g { ?o <urn:q> ?z } }",
            "?s <urn:p> ?o MINUS { GRAPH ?g { ?x <urn:q> ?z } }",
            "{ ?s <urn:p> ?o } UNION { GRAPH ?h { ?s <urn:q> ?o } }",
            "{ GRAPH ?g { ?s <urn:p> ?o } } UNION { GRAPH ?h { ?s <urn:q> ?o } }",
            "?s <urn:q> ?g GRAPH ?h { ?o <urn:p> ?z }",
            "VALUES ?s { <urn:a> UNDEF } GRAPH ?h { ?s <urn:p> ?z }",
            "?s <urn:p> ?o { SELECT ?o { GRAPH ?h { ?o <urn:p> ?z } } }",
            "GRAPH <urn:g2> { ?s <urn:p> ?o } GRAPH <urn:none> { ?a <urn:p> ?b }",
            "",
        ] {
            let text = format!("SELECT * {{ GRAPH ?g {{ {inner} }} }}");
            let ((each, _), (apart, _)) = (solutions(usize::MAX, &text), solutions(0, &text));
            assert_eq!(apart, each, "{inner}");
        }
        // What is new each time is new in each graph, and in each solution.
        for (inner, new) in [
            ("BIND(STRUUID() AS ?x)", 3),
            ("{ BIND(STRUUID() AS ?x) } GRAPH ?h { ?s <urn:q> ?o }", 3),
            ("?s <urn:p> ?o GRAPH <urn:g1> { ?a <urn:q> ?b } BIND(STRUUID() AS ?x)", 5),
        ] {
            let text = format!("SELECT DISTINCT ?x {{ GRAPH ?g {{ {inner} }} }}");
            assert_eq!((solutions(usize::MAX, &text).0.len(), solutions(0, &text).0.len()), (new, new), "{inner}");
        }
        // One within another is made once, not three times.
        let deep =
            |n: usize| format!("SELECT * {{ {}?s ?p ?o MINUS {{ ?s <urn:q> ?o }}{} }}", "GRAPH ?g { ?s ?p ?o . ".repeat(n), " }".repeat(n));
        let ((each, larger), (apart, smaller)) = (solutions(usize::MAX, &deep(5)), solutions(0, &deep(5)));
        assert!(apart == each && !each.is_empty() && smaller * 10 < larger, "{smaller} {larger}");
        assert!(graphs_past(SMALL, &mut SparqlParser::new().parse_query(&deep(200)).unwrap(), &names, &|_| true).is_ok());
    }
}
