//! A long chain of patterns that each run once a row of those before it,
//! nested for the evaluator's optimizer.
//!
//! The planner makes an `OPTIONAL` a `LATERAL` over all that is before it
//! ([`super::reorder`]), and several of them nest to the left, the last one
//! outermost. For each `LATERAL`, `sparopt` finds the types of the variables of
//! its whole left side anew, in each of its three passes, and copies the types
//! it has at each `OPTIONAL` there. That is the cube of their number where each
//! binds a variable of its own: 400 took 2.7 s before the first row, 800 took
//! 20 s.
//!
//! `(A lateral B) lateral C` has the rows of `A lateral (B lateral C)`, in the
//! same order, and each pattern has the same variables set where it runs. So
//! a chain of more than [`LONG`] is nested as a balanced tree, in which the
//! optimizer reads each pattern again only as often as the tree is high. A
//! shorter one stays as it is, and with it the plan of every query that is not
//! long. Only the sides of a `UNION` may change places, one in a long chain or
//! one with such a chain in a side: `sparopt` puts them in the order of a hash
//! of what they are, whatever the order they are written in.
//!
//! What is no such chain is not changed: `OPTIONAL`s within one another, and
//! those the planner has found once each, on their own, and joined.

use spargebra::Query;
use spargebra::algebra::{Expression, GraphPattern};
use spargebra::term::Variable;

use super::walk;

/// The `LATERAL`s of a chain that is left as it is: the optimizer takes a few
/// milliseconds for them.
const LONG: usize = 32;

/// The steps at a leaf of the tree, nested to the left as they were.
const LEAF: usize = 4;

/// What a chain adds to the rows of what is before it.
enum Step {
    /// The rows of a pattern, run once a row: the right side of a `LATERAL`.
    Rows(GraphPattern),
    /// A `BIND`.
    Bind(Variable, Expression),
}

/// Nests the long chains of `query`, wherever they are in it.
pub(super) fn query(query: &mut Query) {
    chains(walk::pattern_of(query));
}

/// Nests the long chains of `p`, from the outermost in: what is outside a
/// chain sees it whole.
pub(super) fn chains(p: &mut GraphPattern) {
    super::limits::step();
    if laterals(p) > LONG {
        nest(p);
    } else {
        walk::inside(p, &mut chains);
    }
}

/// How many `LATERAL`s the chain that ends in `p` has, its `BIND`s passed by.
fn laterals(mut p: &GraphPattern) -> usize {
    let mut n = 0;
    loop {
        p = match p {
            GraphPattern::Lateral { left, .. } => {
                n += 1;
                left
            }
            GraphPattern::Extend { inner, .. } => inner,
            _ => return n,
        };
    }
}

/// Nests the chain that ends in `p` as a balanced tree, and the long ones in its steps.
fn nest(p: &mut GraphPattern) {
    let mut steps = Vec::new();
    let mut first = std::mem::take(p);
    loop {
        first = match first {
            GraphPattern::Lateral { left, right } => {
                steps.push(Step::Rows(*right));
                *left
            }
            GraphPattern::Extend { inner, variable, expression } => {
                steps.push(Step::Bind(variable, expression));
                *inner
            }
            first => {
                steps.reverse();
                *p = first;
                break;
            }
        }
    }
    chains(p);
    for step in &mut steps {
        match step {
            Step::Rows(p) => chains(p),
            Step::Bind(_, e) => walk::exists(e, &mut chains),
        }
    }
    *p = tree(Some(std::mem::take(p)), steps);
}

/// `steps` after `first`, or after the row they are run for where there is none.
fn tree(first: Option<GraphPattern>, mut steps: Vec<Step>) -> GraphPattern {
    if steps.len() > LEAF {
        let after = steps.split_off(steps.len() / 2);
        return GraphPattern::Lateral { left: Box::new(tree(first, steps)), right: Box::new(tree(None, after)) };
    }
    let begun = steps.into_iter().fold(first, |before, step| {
        Some(match (before, step) {
            // An `OPTIONAL` stays the right side of a `LATERAL`, which `spareval` runs as a loop.
            (None, Step::Rows(p)) if !matches!(p, GraphPattern::LeftJoin { .. }) => p,
            (before, Step::Rows(p)) => GraphPattern::Lateral { left: Box::new(before.unwrap_or_else(one_row)), right: Box::new(p) },
            (before, Step::Bind(variable, expression)) => {
                GraphPattern::Extend { inner: Box::new(before.unwrap_or_else(one_row)), variable, expression }
            }
        })
    });
    begun.unwrap_or_else(one_row)
}

/// The pattern of one row that binds nothing. Not the empty block of triples:
/// in a `GRAPH` that has a row for each graph.
fn one_row() -> GraphPattern {
    GraphPattern::Values { variables: Vec::new(), bindings: vec![Vec::new()] }
}

#[cfg(test)]
mod tests {
    use super::*;
    use spargebra::term::{NamedNode, NamedNodePattern, TermPattern, TriplePattern};

    fn variable(name: &str) -> Variable {
        Variable::new_unchecked(name)
    }

    fn triple(object: &str) -> GraphPattern {
        GraphPattern::Bgp {
            patterns: vec![TriplePattern {
                subject: TermPattern::Variable(variable("s")),
                predicate: NamedNodePattern::NamedNode(NamedNode::new_unchecked("http://ex/p")),
                object: TermPattern::Variable(variable(object)),
            }],
        }
    }

    /// `n` steps after a triple: an `OPTIONAL`, a triple and a `BIND` in turn, nested to the left.
    fn chain(n: usize) -> GraphPattern {
        (0..n).fold(triple("first"), |before, i| {
            let (left, own) = (Box::new(before), format!("v{i}"));
            match i % 3 {
                0 => {
                    let optional = GraphPattern::LeftJoin { left: Box::default(), right: Box::new(triple(&own)), expression: None };
                    GraphPattern::Lateral { left, right: Box::new(optional) }
                }
                1 => GraphPattern::Lateral { left, right: Box::new(triple(&own)) },
                _ => GraphPattern::Extend { inner: left, variable: variable(&own), expression: Expression::Variable(variable("s")) },
            }
        })
    }

    /// The steps of `p` in the order they run, a row that binds nothing left out.
    fn steps(p: &GraphPattern, out: &mut Vec<String>) {
        match p {
            GraphPattern::Lateral { left, right } => {
                steps(left, out);
                steps(right, out);
            }
            GraphPattern::Extend { inner, variable, expression } => {
                steps(inner, out);
                out.push(format!("{variable} {expression}"));
            }
            p if *p == one_row() => {}
            p => out.push(p.to_string()),
        }
    }

    fn height(p: &GraphPattern) -> usize {
        match p {
            GraphPattern::Lateral { left, right } => 1 + height(left).max(height(right)),
            GraphPattern::Extend { inner, .. } => 1 + height(inner),
            _ => 0,
        }
    }

    /// Every `OPTIONAL` is the right side of a `LATERAL`, as the planner left it.
    fn optionals_loop(p: &GraphPattern) -> bool {
        match p {
            GraphPattern::Lateral { left, right } => {
                optionals_loop(left) && (matches!(**right, GraphPattern::LeftJoin { .. }) || optionals_loop(right))
            }
            GraphPattern::Extend { inner, .. } => optionals_loop(inner),
            p => !matches!(p, GraphPattern::LeftJoin { .. }),
        }
    }

    #[test]
    fn a_long_chain_is_a_tree_of_the_same_steps() {
        for n in [60, 61, 62, 600] {
            let before = chain(n);
            let mut after = before.clone();
            chains(&mut after);
            let (mut wanted, mut got) = (Vec::new(), Vec::new());
            steps(&before, &mut wanted);
            steps(&after, &mut got);
            assert_eq!(got, wanted, "{n}");
            assert_eq!(got.len(), n + 1);
            assert!(height(&after) <= LEAF + 1 + n.ilog2() as usize, "{n}: {}", height(&after));
            assert!(optionals_loop(&after), "{n}");
        }
    }

    #[test]
    fn a_short_chain_stays_as_it_is_and_a_long_one_is_found_anywhere() {
        let short = chain(LONG);
        let mut after = short.clone();
        chains(&mut after);
        assert_eq!(after, short);

        let long = chain(100);
        let mut nested = long.clone();
        chains(&mut nested);
        assert_ne!(nested, long);
        let filter = |p: &GraphPattern| GraphPattern::Filter {
            expr: Expression::Exists(Box::new(p.clone())),
            inner: Box::new(GraphPattern::Union { left: Box::new(short.clone()), right: Box::new(p.clone()) }),
        };
        let mut after = filter(&long);
        chains(&mut after);
        assert_eq!(after, filter(&nested));
    }
}
