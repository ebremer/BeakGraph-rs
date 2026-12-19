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
//! - **`GROUP_CONCAT`** gives a simple literal of the strings `STR` makes of
//!   its values (Jena's `AccGroupConcat`): `spareval` keeps a language tag its
//!   values share, and fails on a value that is not a string.

use std::collections::HashMap;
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
                    if let Expression::FunctionCall(Function::BNode, args) = e {
                        if let [arg] = args.as_slice() {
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
                    }
                });
            }
            GraphPattern::Group { aggregates, .. } => {
                for (_, a) in aggregates {
                    if let AggregateExpression::FunctionCall { name: AggregateFunction::GroupConcat { .. }, expr, .. } = a {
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
/// dataset has no graph `<g>`.
pub(super) fn graphs(query: &mut Query, names: &[ox::NamedNode], is_graph: &dyn Fn(&ox::NamedNode) -> bool) {
    walk::patterns(walk::pattern_of(query), &mut |p| {
        if let GraphPattern::Graph { name: NamedNodePattern::NamedNode(name), inner } = p {
            if blind(inner) && !is_graph(name) {
                *p = GraphPattern::Values { variables: Vec::new(), bindings: Vec::new() };
            }
            return;
        }
        let GraphPattern::Graph { name: NamedNodePattern::Variable(g), inner } = p else { return };
        if !blind(inner) && !walk::mentions(inner, g) {
            return;
        }
        let g = g.clone();
        let mut inner = std::mem::replace(&mut **inner, GraphPattern::Bgp { patterns: Vec::new() });
        super::limits::copying(walk::size(&mut inner), names.len());
        let branches: Vec<_> = names
            .iter()
            .map(|name| GraphPattern::Join {
                left: Box::new(GraphPattern::Values {
                    variables: vec![g.clone()],
                    bindings: vec![vec![Some(GroundTerm::NamedNode(name.clone()))]],
                }),
                right: Box::new(GraphPattern::Graph { name: NamedNodePattern::NamedNode(name.clone()), inner: Box::new(inner.clone()) }),
            })
            .collect();
        *p = union(branches).unwrap_or(GraphPattern::Values { variables: vec![g], bindings: Vec::new() });
    });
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
