//! Numeric range filters read as ranges of ids (SPEC §10.4).
//!
//! Numbers are one block of the literals, ordered by exact value, so the
//! objects `FILTER(?v > 5)` can keep are one range of ids, and under a
//! predicate one range of rows: `?s <p> ?v` reads only those. The range is
//! wider than the filter: the evaluator compares mixed numeric types by
//! promotion (an integer against a double as doubles), which rounds, so each
//! bound is widened to the values that round onto it - two units in the last
//! place of a float and of a double either side - and the value-equal
//! cluster of the constant is read, not skipped. The filter itself still runs
//! on every row; the range only spares the rows it would reject.
//!
//! A range is used where it can only remove rows the filter removes:
//!
//! - the filter is a conjunction holding `?v op c`, `op` one of `>`, `>=`,
//!   `<`, `<=` and `c` a finite number, and `?v` is the object of a triple
//!   pattern `?s <p> ?v` that the filter is over - through joins, `OPTIONAL`
//!   (either side), `UNION`, `GRAPH`, `BIND`, the left of `MINUS`, nested
//!   filters; not through a subquery, an aggregate, `LIMIT`, `DISTINCT` or
//!   `ORDER BY`;
//! - `<p>` is the predicate of no other triple pattern and of no path, and no
//!   triple pattern of the query has a variable predicate: the evaluator asks
//!   the store for a pattern by its predicate, so the range is kept for that
//!   predicate, and another pattern that asked with it would be narrowed too.

use std::cmp::Ordering;
use std::collections::HashMap;

use oxrdf::{NamedNode, Variable};
use spargebra::Query;
use spargebra::algebra::{AggregateExpression, Expression, GraphPattern, OrderExpression, PropertyPathExpression};
use spargebra::term::{NamedNodePattern, TermPattern, TriplePattern};

use crate::order::number::Number;
use crate::order::{Value, value_of};
use crate::term::Literal;

/// The values a predicate's objects are narrowed to, each bound included.
#[derive(Clone, Debug, Default)]
pub(super) struct Values {
    pub low: Option<Number>,
    pub high: Option<Number>,
}

/// The ranges the filters of `query` narrow predicates' objects to.
pub(super) fn ranges(query: &Query) -> HashMap<NamedNode, Values> {
    let pattern = match query {
        Query::Select { pattern, .. } | Query::Construct { pattern, .. } | Query::Describe { pattern, .. } | Query::Ask { pattern, .. } => {
            pattern
        }
    };
    let mut uses = Uses::default();
    uses.pattern(pattern);
    if uses.variable_predicate {
        return HashMap::new();
    }
    let mut found = HashMap::new();
    narrow(pattern, &[], &uses.predicates, &mut found);
    found
}

/// One conjunct of a filter: `?v op c`.
#[derive(Clone, Debug)]
struct Bound {
    variable: Variable,
    /// `?v` above (`>`, `>=`) or below (`<`, `<=`) `c`.
    above: bool,
    constant: oxrdf::Literal,
}

fn narrow(pattern: &GraphPattern, active: &[Bound], uses: &HashMap<NamedNode, usize>, found: &mut HashMap<NamedNode, Values>) {
    match pattern {
        GraphPattern::Bgp { patterns } => {
            for t in patterns {
                let (NamedNodePattern::NamedNode(p), TermPattern::Variable(v)) = (&t.predicate, &t.object) else { continue };
                if uses.get(p) != Some(&1) {
                    continue;
                }
                let mut values = Values::default();
                let mut any = false;
                for bound in active.iter().filter(|b| b.variable == *v) {
                    if let Some(edge) = edge(&bound.constant, bound.above) {
                        any = true;
                        if bound.above {
                            values.low = Some(tighter(values.low.take(), edge, Ordering::Greater));
                        } else {
                            values.high = Some(tighter(values.high.take(), edge, Ordering::Less));
                        }
                    }
                }
                if any {
                    found.insert(p.clone(), values);
                }
            }
        }
        GraphPattern::Filter { expr, inner } => {
            let mut active = active.to_vec();
            conjuncts(expr, &mut active);
            narrow(inner, &active, uses, found);
        }
        GraphPattern::Join { left, right }
        | GraphPattern::LeftJoin { left, right, .. }
        | GraphPattern::Union { left, right }
        | GraphPattern::Lateral { left, right } => {
            narrow(left, active, uses, found);
            narrow(right, active, uses, found);
        }
        GraphPattern::Minus { left, right } => {
            narrow(left, active, uses, found);
            narrow(right, &[], uses, found);
        }
        GraphPattern::Graph { inner, .. } | GraphPattern::Extend { inner, .. } => narrow(inner, active, uses, found),
        GraphPattern::Project { inner, .. }
        | GraphPattern::Distinct { inner }
        | GraphPattern::Reduced { inner }
        | GraphPattern::Slice { inner, .. }
        | GraphPattern::OrderBy { inner, .. }
        | GraphPattern::Group { inner, .. } => narrow(inner, &[], uses, found),
        GraphPattern::Path { .. } | GraphPattern::Values { .. } | GraphPattern::Service { .. } => {}
    }
}

/// The greater (`keep` Greater) or lesser of two edges.
fn tighter(old: Option<Number>, new: Number, keep: Ordering) -> Number {
    match old {
        Some(old) if old.exact_cmp(&new) == keep => old,
        _ => new,
    }
}

/// The `?v op c` conjuncts of `e`.
fn conjuncts(e: &Expression, out: &mut Vec<Bound>) {
    let (above, a, b) = match e {
        Expression::And(a, b) => {
            conjuncts(a, out);
            conjuncts(b, out);
            return;
        }
        Expression::Greater(a, b) | Expression::GreaterOrEqual(a, b) => (true, a, b),
        Expression::Less(a, b) | Expression::LessOrEqual(a, b) => (false, a, b),
        _ => return,
    };
    match (a.as_ref(), b.as_ref()) {
        (Expression::Variable(v), c) => {
            if let Some(constant) = constant(c) {
                out.push(Bound { variable: v.clone(), above, constant });
            }
        }
        (c, Expression::Variable(v)) => {
            if let Some(constant) = constant(c) {
                out.push(Bound { variable: v.clone(), above: !above, constant });
            }
        }
        _ => {}
    }
}

/// A constant of an expression: a literal, or a number with a minus before it
/// (`-0.1` is parsed as the negation of `0.1`).
fn constant(e: &Expression) -> Option<oxrdf::Literal> {
    match e {
        Expression::Literal(l) => Some(l.clone()),
        Expression::UnaryMinus(inner) => {
            let Expression::Literal(l) = inner.as_ref() else { return None };
            let lexical = l.value().trim();
            let negated = match lexical.strip_prefix('-') {
                Some(positive) => positive.to_owned(),
                None => format!("-{}", lexical.strip_prefix('+').unwrap_or(lexical)),
            };
            Some(oxrdf::Literal::new_typed_literal(negated, l.datatype().into_owned()))
        }
        _ => None,
    }
}

/// The least (`above`) or greatest value a stored number can have and still
/// compare above or below `constant`, or nothing when `constant` is not a
/// finite number: its own value, widened by two units in the last place of
/// the float and the double nearest it, either way.
fn edge(constant: &oxrdf::Literal, above: bool) -> Option<Number> {
    if constant.language().is_some() {
        return None;
    }
    let exact = match value_of(&Literal::typed(constant.value(), constant.datatype().as_str())) {
        Value::Number(n @ (Number::Int(_) | Number::Dec { .. } | Number::Bin(_))) => n,
        _ => return None,
    };
    let lexical = constant.value().trim();
    let double: f64 = lexical.parse().ok()?;
    let float: f32 = lexical.parse().ok()?;
    let candidates = if above {
        [Number::from_f64(double.next_down().next_down()), Number::from_f64(f64::from(float.next_down().next_down()))]
    } else {
        [Number::from_f64(double.next_up().next_up()), Number::from_f64(f64::from(float.next_up().next_up()))]
    };
    let keep = if above { Ordering::Less } else { Ordering::Greater };
    Some(candidates.into_iter().fold(exact, |edge, c| if c.exact_cmp(&edge) == keep { c } else { edge }))
}

/// How often each predicate is asked for, and whether some triple pattern
/// asks with a variable one.
#[derive(Default)]
struct Uses {
    predicates: HashMap<NamedNode, usize>,
    variable_predicate: bool,
}

impl Uses {
    fn triple(&mut self, t: &TriplePattern) {
        match &t.predicate {
            NamedNodePattern::NamedNode(p) => *self.predicates.entry(p.clone()).or_default() += 1,
            NamedNodePattern::Variable(_) => self.variable_predicate = true,
        }
    }

    fn path(&mut self, path: &PropertyPathExpression) {
        match path {
            // A path asks for its predicates any number of times.
            PropertyPathExpression::NamedNode(p) => *self.predicates.entry(p.clone()).or_default() += 2,
            PropertyPathExpression::Reverse(p)
            | PropertyPathExpression::ZeroOrMore(p)
            | PropertyPathExpression::OneOrMore(p)
            | PropertyPathExpression::ZeroOrOne(p) => self.path(p),
            PropertyPathExpression::Sequence(a, b) | PropertyPathExpression::Alternative(a, b) => {
                self.path(a);
                self.path(b);
            }
            PropertyPathExpression::NegatedPropertySet(set) => {
                for p in set {
                    *self.predicates.entry(p.clone()).or_default() += 2;
                }
                // It is asked for with no predicate, and every one is read.
                self.variable_predicate = true;
            }
        }
    }

    fn pattern(&mut self, pattern: &GraphPattern) {
        match pattern {
            GraphPattern::Bgp { patterns } => patterns.iter().for_each(|t| self.triple(t)),
            GraphPattern::Path { path, .. } => self.path(path),
            GraphPattern::Join { left, right }
            | GraphPattern::Union { left, right }
            | GraphPattern::Minus { left, right }
            | GraphPattern::Lateral { left, right } => {
                self.pattern(left);
                self.pattern(right);
            }
            GraphPattern::LeftJoin { left, right, expression } => {
                self.pattern(left);
                self.pattern(right);
                if let Some(e) = expression {
                    self.expression(e);
                }
            }
            GraphPattern::Filter { expr, inner } => {
                self.expression(expr);
                self.pattern(inner);
            }
            GraphPattern::Extend { inner, expression, .. } => {
                self.pattern(inner);
                self.expression(expression);
            }
            GraphPattern::OrderBy { inner, expression } => {
                self.pattern(inner);
                for o in expression {
                    match o {
                        OrderExpression::Asc(e) | OrderExpression::Desc(e) => self.expression(e),
                    }
                }
            }
            GraphPattern::Group { inner, aggregates, .. } => {
                self.pattern(inner);
                for (_, a) in aggregates {
                    if let AggregateExpression::FunctionCall { expr, .. } = a {
                        self.expression(expr);
                    }
                }
            }
            GraphPattern::Graph { inner, .. }
            | GraphPattern::Project { inner, .. }
            | GraphPattern::Distinct { inner }
            | GraphPattern::Reduced { inner }
            | GraphPattern::Slice { inner, .. }
            | GraphPattern::Service { inner, .. } => self.pattern(inner),
            GraphPattern::Values { .. } => {}
        }
    }

    fn expression(&mut self, e: &Expression) {
        match e {
            Expression::Exists(p) => self.pattern(p),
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
                self.expression(a);
                self.expression(b);
            }
            Expression::In(a, list) => {
                self.expression(a);
                list.iter().for_each(|e| self.expression(e));
            }
            Expression::UnaryPlus(a) | Expression::UnaryMinus(a) | Expression::Not(a) => self.expression(a),
            Expression::If(a, b, c) => {
                self.expression(a);
                self.expression(b);
                self.expression(c);
            }
            Expression::Coalesce(list) | Expression::FunctionCall(_, list) => list.iter().for_each(|e| self.expression(e)),
            Expression::NamedNode(_) | Expression::Literal(_) | Expression::Variable(_) | Expression::Bound(_) => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use spargebra::SparqlParser;

    fn ranges_of(q: &str) -> Vec<(String, Option<String>, Option<String>)> {
        let query = SparqlParser::new().parse_query(q).unwrap();
        let mut out: Vec<_> = ranges(&query)
            .into_iter()
            .map(|(p, v)| (p.as_str().to_owned(), v.low.map(|n| format!("{n:?}")), v.high.map(|n| format!("{n:?}"))))
            .collect();
        out.sort();
        out
    }

    #[test]
    fn where_a_filter_narrows_and_where_it_does_not() {
        let p = "http://ex/p";
        assert_eq!(ranges_of("SELECT * { ?s <http://ex/p> ?o FILTER(?o > 5 && ?o <= 10) }").len(), 1);
        assert_eq!(ranges_of("SELECT * { ?s <http://ex/p> ?o OPTIONAL { ?s <http://ex/q> ?w } FILTER(?o > 5) }")[0].0, p);
        // The constant first.
        assert_eq!(ranges_of("SELECT * { ?s <http://ex/p> ?o FILTER(5 < ?o) }").len(), 1);
        // Not a number, a string, a disjunction, inside a subquery, after a LIMIT.
        assert!(ranges_of(r#"SELECT * { ?s <http://ex/p> ?o FILTER(?o > "5") }"#).is_empty());
        assert!(ranges_of("SELECT * { ?s <http://ex/p> ?o FILTER(?o > 5 || ?o < 2) }").is_empty());
        assert!(ranges_of("SELECT * { { SELECT ?o { ?s <http://ex/p> ?o } LIMIT 1 } FILTER(?o > 5) }").is_empty());
        assert!(ranges_of("SELECT * { ?s <http://ex/p> ?o FILTER(?o > 5e400) }").is_empty());
        // Another pattern or a path with the predicate, or a variable predicate anywhere.
        assert!(ranges_of("SELECT * { ?s <http://ex/p> ?o . ?o <http://ex/p> ?x FILTER(?o > 5) }").is_empty());
        assert!(ranges_of("SELECT * { ?s <http://ex/p> ?o . ?o <http://ex/p>* ?x FILTER(?o > 5) }").is_empty());
        assert!(ranges_of("SELECT * { ?s <http://ex/p> ?o . ?o ?q ?x FILTER(?o > 5) }").is_empty());
        // The right of MINUS.
        assert!(ranges_of("SELECT * { ?s <http://ex/q> ?x MINUS { ?s <http://ex/p> ?o } FILTER(?o > 5) }").is_empty());
    }

    #[test]
    fn bounds_are_widened_by_promotion() {
        let one = |q: &str| ranges_of(q).remove(0);
        // An integer: two doubles below 5, and two floats below - the floats' are wider.
        let (_, low, high) = one("SELECT * { ?s <http://ex/p> ?o FILTER(?o >= 5) }");
        assert_eq!(low.unwrap(), format!("{:?}", Number::Bin(f64::from(5f32.next_down().next_down()))));
        assert_eq!(high, None);
        let (_, low, high) = one("SELECT * { ?s <http://ex/p> ?o FILTER(?o < 0.1 && ?o > -0.1) }");
        assert!(low.is_some() && high.is_some());
    }
}
