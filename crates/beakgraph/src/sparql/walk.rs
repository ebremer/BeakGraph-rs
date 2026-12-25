//! Walks over a query's algebra, for the rewrites that need to reach every
//! pattern or every expression of it.

use std::collections::HashMap;

use spargebra::Query;
use spargebra::algebra::{AggregateExpression, Expression, Function, GraphPattern, OrderExpression};
use spargebra::term::{NamedNodePattern, TermPattern, TriplePattern, Variable};

/// The pattern of `query` (a `CONSTRUCT`'s template is not one).
pub(super) fn pattern_of(query: &mut Query) -> &mut GraphPattern {
    match query {
        Query::Select { pattern, .. } | Query::Construct { pattern, .. } | Query::Describe { pattern, .. } | Query::Ask { pattern, .. } => {
            pattern
        }
    }
}

/// Calls `f` on every pattern of `p` - those of `EXISTS` too - inner ones
/// first and `p` last, so that `f` may replace each.
pub(super) fn patterns(p: &mut GraphPattern, f: &mut dyn FnMut(&mut GraphPattern)) {
    super::limits::step();
    match p {
        GraphPattern::Bgp { .. } | GraphPattern::Path { .. } | GraphPattern::Values { .. } => {}
        GraphPattern::Join { left, right }
        | GraphPattern::Union { left, right }
        | GraphPattern::Minus { left, right }
        | GraphPattern::Lateral { left, right } => {
            patterns(left, f);
            patterns(right, f);
        }
        GraphPattern::LeftJoin { left, right, expression } => {
            patterns(left, f);
            patterns(right, f);
            if let Some(e) = expression {
                expression_patterns(e, f);
            }
        }
        GraphPattern::Filter { expr, inner } => {
            patterns(inner, f);
            expression_patterns(expr, f);
        }
        GraphPattern::Extend { inner, expression, .. } => {
            patterns(inner, f);
            expression_patterns(expression, f);
        }
        GraphPattern::OrderBy { inner, expression } => {
            patterns(inner, f);
            for o in expression {
                match o {
                    OrderExpression::Asc(e) | OrderExpression::Desc(e) => expression_patterns(e, f),
                }
            }
        }
        GraphPattern::Group { inner, aggregates, .. } => {
            patterns(inner, f);
            for (_, a) in aggregates {
                if let AggregateExpression::FunctionCall { expr, .. } = a {
                    expression_patterns(expr, f);
                }
            }
        }
        GraphPattern::Graph { inner, .. }
        | GraphPattern::Project { inner, .. }
        | GraphPattern::Distinct { inner }
        | GraphPattern::Reduced { inner }
        | GraphPattern::Slice { inner, .. }
        | GraphPattern::Service { inner, .. } => patterns(inner, f),
    }
    f(p);
}

/// Calls `f` on each pattern right inside `p`, those of the `EXISTS` in its
/// own expressions too, and not on those inside them.
pub(super) fn inside(p: &mut GraphPattern, f: &mut dyn FnMut(&mut GraphPattern)) {
    match p {
        GraphPattern::Bgp { .. } | GraphPattern::Path { .. } | GraphPattern::Values { .. } => {}
        GraphPattern::Join { left, right }
        | GraphPattern::Union { left, right }
        | GraphPattern::Minus { left, right }
        | GraphPattern::Lateral { left, right }
        | GraphPattern::LeftJoin { left, right, .. } => {
            f(left);
            f(right);
        }
        GraphPattern::Filter { inner, .. }
        | GraphPattern::Extend { inner, .. }
        | GraphPattern::OrderBy { inner, .. }
        | GraphPattern::Group { inner, .. }
        | GraphPattern::Graph { inner, .. }
        | GraphPattern::Project { inner, .. }
        | GraphPattern::Distinct { inner }
        | GraphPattern::Reduced { inner }
        | GraphPattern::Slice { inner, .. }
        | GraphPattern::Service { inner, .. } => f(inner),
    }
    own_expressions(p, &mut |e| exists(e, &mut *f));
}

/// How many places in `p` bind each variable: triples, paths, `VALUES`,
/// `GRAPH`, `BIND` and aggregates, in every scope and in `EXISTS`.
pub(super) fn bindings(p: &mut GraphPattern) -> HashMap<Variable, usize> {
    let mut bound: HashMap<Variable, usize> = HashMap::new();
    let mut one = |v: &Variable| *bound.entry(v.clone()).or_default() += 1;
    patterns(p, &mut |p| match p {
        GraphPattern::Bgp { .. } | GraphPattern::Path { .. } | GraphPattern::Values { .. } => variables(p, &mut one),
        GraphPattern::Graph { name: NamedNodePattern::Variable(v), .. } | GraphPattern::Extend { variable: v, .. } => one(v),
        GraphPattern::Group { aggregates, .. } => aggregates.iter().for_each(|(v, _)| one(v)),
        _ => {}
    });
    bound
}

/// How many patterns `p` is made of.
pub(super) fn size(p: &mut GraphPattern) -> usize {
    let mut n = 0;
    patterns(p, &mut |_| n += 1);
    n
}

/// Calls `f` on the pattern of each `EXISTS` of `e`, not on those inside it.
pub(super) fn exists(e: &mut Expression, f: &mut dyn FnMut(&mut GraphPattern)) {
    match e {
        Expression::Exists(p) => f(p),
        _ => children(e, &mut |c| exists(c, &mut *f)),
    }
}

/// The patterns of the `EXISTS` in `e`, walked as [`patterns`] walks.
fn expression_patterns(e: &mut Expression, f: &mut dyn FnMut(&mut GraphPattern)) {
    match e {
        Expression::Exists(p) => patterns(p, f),
        _ => children(e, &mut |c| expression_patterns(c, &mut *f)),
    }
}

/// Calls `f` on each expression right inside `e`.
pub(super) fn children(e: &mut Expression, f: &mut dyn FnMut(&mut Expression)) {
    match e {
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
            f(a);
            f(b);
        }
        Expression::In(a, list) => {
            f(a);
            list.iter_mut().for_each(f);
        }
        Expression::UnaryPlus(a) | Expression::UnaryMinus(a) | Expression::Not(a) => f(a),
        Expression::If(a, b, c) => {
            f(a);
            f(b);
            f(c);
        }
        Expression::Coalesce(list) | Expression::FunctionCall(_, list) => list.iter_mut().for_each(f),
        Expression::Exists(_) | Expression::NamedNode(_) | Expression::Literal(_) | Expression::Variable(_) | Expression::Bound(_) => {}
    }
}

/// How much of a query's expressions a rewrite may still copy. A comparison
/// is made into a call for what `spareval` compares otherwise, and itself for
/// the rest, its operands copied; and where an operand holds comparisons, as
/// an `IF` may, they are copied with it, three times as many at each level.
pub(super) struct Copies(usize);

impl Copies {
    /// The expressions a rewrite may copy: a query as long as it may well be
    /// has fewer, and they are some hundred megabytes.
    pub(super) fn of_a_query() -> Self {
        Self::of(1 << 20)
    }

    /// `expressions` of them.
    pub(super) fn of(expressions: usize) -> Self {
        Copies(expressions)
    }

    /// Takes the size of `e`, about to be copied; says whether it may be.
    pub(super) fn take(&mut self, e: &mut Expression) -> bool {
        let mut size = 0;
        expressions(e, &mut |_| size += 1);
        let left = self.0.checked_sub(size);
        self.0 = left.unwrap_or(0);
        left.is_some()
    }

    /// The error where it may not.
    pub(super) fn refused() -> crate::Error {
        crate::Error::Query("the query is too long to evaluate, its comparisons within one another".into())
    }
}

/// Whether a function of SPARQL's own gives none of its arguments, nor a
/// date, a time or a duration: a string, a number, a boolean, an IRI.
pub(super) fn gives_plain(f: &Function) -> bool {
    !matches!(
        f,
        Function::Custom(_)
            | Function::StrDt
            | Function::Now
            | Function::Timezone
            | Function::Adjust
            | Function::Triple
            | Function::Subject
            | Function::Predicate
            | Function::Object
    )
}

/// Calls `f` on every expression of `e` (not into `EXISTS`), inner ones first
/// and `e` last.
pub(super) fn expressions(e: &mut Expression, f: &mut dyn FnMut(&mut Expression)) {
    children(e, &mut |c| expressions(c, &mut *f));
    f(e);
}

/// Calls `f` on the expressions written in `p` itself, not in the patterns
/// inside it: a filter's, an `OPTIONAL`'s, a `BIND`'s, an `ORDER BY`'s, the
/// aggregates' arguments.
pub(super) fn own_expressions(p: &mut GraphPattern, f: &mut dyn FnMut(&mut Expression)) {
    match p {
        GraphPattern::LeftJoin { expression: Some(e), .. }
        | GraphPattern::Filter { expr: e, .. }
        | GraphPattern::Extend { expression: e, .. } => f(e),
        GraphPattern::OrderBy { expression, .. } => {
            for o in expression {
                match o {
                    OrderExpression::Asc(e) | OrderExpression::Desc(e) => f(e),
                }
            }
        }
        GraphPattern::Group { aggregates, .. } => {
            for (_, a) in aggregates {
                if let AggregateExpression::FunctionCall { expr, .. } = a {
                    f(expr);
                }
            }
        }
        _ => {}
    }
}

/// Calls `f` on every variable `p` mentions, wherever: its patterns, its
/// expressions, the `EXISTS` in them, the names of graphs, `VALUES`, `BIND`,
/// projections, groups.
pub(super) fn variables(p: &GraphPattern, f: &mut dyn FnMut(&Variable)) {
    match p {
        GraphPattern::Bgp { patterns } => patterns.iter().for_each(|t| triple_variables(t, f)),
        GraphPattern::Path { subject, object, .. } => {
            term_variables(subject, f);
            term_variables(object, f);
        }
        GraphPattern::Values { variables, .. } => variables.iter().for_each(&mut *f),
        GraphPattern::Join { left, right }
        | GraphPattern::Union { left, right }
        | GraphPattern::Minus { left, right }
        | GraphPattern::Lateral { left, right } => {
            variables(left, f);
            variables(right, f);
        }
        GraphPattern::LeftJoin { left, right, expression } => {
            variables(left, f);
            variables(right, f);
            if let Some(e) = expression {
                expression_variables(e, f);
            }
        }
        GraphPattern::Filter { expr, inner } => {
            variables(inner, f);
            expression_variables(expr, f);
        }
        GraphPattern::Extend { inner, variable, expression } => {
            variables(inner, f);
            f(variable);
            expression_variables(expression, f);
        }
        GraphPattern::OrderBy { inner, expression } => {
            variables(inner, f);
            for o in expression {
                match o {
                    OrderExpression::Asc(e) | OrderExpression::Desc(e) => expression_variables(e, f),
                }
            }
        }
        GraphPattern::Group { inner, variables: keys, aggregates } => {
            variables(inner, f);
            keys.iter().for_each(&mut *f);
            for (v, a) in aggregates {
                f(v);
                if let AggregateExpression::FunctionCall { expr, .. } = a {
                    expression_variables(expr, f);
                }
            }
        }
        GraphPattern::Graph { name, inner } => {
            if let NamedNodePattern::Variable(v) = name {
                f(v);
            }
            variables(inner, f);
        }
        GraphPattern::Project { inner, variables: projected } => {
            variables(inner, f);
            projected.iter().for_each(&mut *f);
        }
        GraphPattern::Service { name, inner, .. } => {
            if let NamedNodePattern::Variable(v) = name {
                f(v);
            }
            variables(inner, f);
        }
        GraphPattern::Distinct { inner } | GraphPattern::Reduced { inner } | GraphPattern::Slice { inner, .. } => variables(inner, f),
    }
}

/// Calls `f` on every variable of `e`, those of its `EXISTS` too.
pub(super) fn expression_variables(e: &Expression, f: &mut dyn FnMut(&Variable)) {
    match e {
        Expression::Variable(v) | Expression::Bound(v) => f(v),
        Expression::Exists(p) => variables(p, f),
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
            expression_variables(a, f);
            expression_variables(b, f);
        }
        Expression::In(a, list) => {
            expression_variables(a, f);
            list.iter().for_each(|e| expression_variables(e, f));
        }
        Expression::UnaryPlus(a) | Expression::UnaryMinus(a) | Expression::Not(a) => expression_variables(a, f),
        Expression::If(a, b, c) => {
            expression_variables(a, f);
            expression_variables(b, f);
            expression_variables(c, f);
        }
        Expression::Coalesce(list) | Expression::FunctionCall(_, list) => list.iter().for_each(|e| expression_variables(e, f)),
        Expression::NamedNode(_) | Expression::Literal(_) => {}
    }
}

/// Calls `f` on each variable of `t`, as often as it is there.
pub(super) fn triple_variables(t: &TriplePattern, f: &mut dyn FnMut(&Variable)) {
    term_variables(&t.subject, f);
    if let NamedNodePattern::Variable(v) = &t.predicate {
        f(v);
    }
    term_variables(&t.object, f);
}

fn term_variables(t: &TermPattern, f: &mut dyn FnMut(&Variable)) {
    match t {
        TermPattern::Variable(v) => f(v),
        TermPattern::Triple(t) => triple_variables(t, f),
        _ => {}
    }
}

/// Calls each variable of `p` that `names` has another name for by that name,
/// wherever `p` mentions it (see [`variables`]).
pub(super) fn rename(p: &mut GraphPattern, names: &HashMap<Variable, Variable>) {
    let variable = |v: &mut Variable| {
        if let Some(name) = names.get(v) {
            *v = name.clone();
        }
    };
    let named = |n: &mut NamedNodePattern| {
        if let NamedNodePattern::Variable(v) = n {
            variable(v);
        }
    };
    fn term(t: &mut TermPattern, variable: &dyn Fn(&mut Variable), named: &dyn Fn(&mut NamedNodePattern)) {
        match t {
            TermPattern::Variable(v) => variable(v),
            TermPattern::Triple(t) => triple(t, variable, named),
            _ => {}
        }
    }
    fn triple(t: &mut TriplePattern, variable: &dyn Fn(&mut Variable), named: &dyn Fn(&mut NamedNodePattern)) {
        term(&mut t.subject, variable, named);
        named(&mut t.predicate);
        term(&mut t.object, variable, named);
    }
    patterns(p, &mut |q| {
        match q {
            GraphPattern::Bgp { patterns } => patterns.iter_mut().for_each(|t| triple(t, &variable, &named)),
            GraphPattern::Path { subject, object, .. } => {
                term(subject, &variable, &named);
                term(object, &variable, &named);
            }
            GraphPattern::Values { variables, .. } | GraphPattern::Project { variables, .. } => variables.iter_mut().for_each(variable),
            GraphPattern::Extend { variable: v, .. } => variable(v),
            GraphPattern::Group { variables, aggregates, .. } => {
                variables.iter_mut().for_each(variable);
                aggregates.iter_mut().for_each(|(v, _)| variable(v));
            }
            GraphPattern::Graph { name, .. } | GraphPattern::Service { name, .. } => named(name),
            _ => {}
        }
        own_expressions(q, &mut |e| {
            expressions(e, &mut |e| {
                if let Expression::Variable(v) | Expression::Bound(v) = e {
                    variable(v);
                }
            });
        });
    });
}

/// Whether `p` mentions `v` anywhere (see [`variables`]).
pub(super) fn mentions(p: &GraphPattern, v: &Variable) -> bool {
    let mut found = false;
    variables(p, &mut |w| found |= w == v);
    found
}
