//! Refusing a query too deep for the stack it is read and evaluated on.
//!
//! `spargebra`, `sparopt`, `spareval` and the rewrites here go down a query
//! by calling themselves, and a thread that runs out of stack ends the
//! process: nothing catches it. What makes a query deep is not only what is
//! written within what: `{ } UNION { } UNION ...`, one `OPTIONAL` after the
//! other, `?a || ?b || ...` and the triple patterns of a block are each a
//! chain, every link one level down. So a query is measured, without going
//! down it, against the stack its store's queries have
//! ([`BeakGraph::set_query_stack`](crate::BeakGraph::set_query_stack)), and
//! one that may need more is an error:
//!
//! - its text before a parser reads it ([`check_text`]): the brackets open at
//!   once, which the parser goes down, and the links of the chains, which it
//!   does not - but what it makes of them is dropped a level at a time;
//! - its algebra after ([`check`]): what the rewrites, the optimizer and the
//!   evaluator go down.
//!
//! The costs are the stack each level was measured to take, and a third as
//! much again or more (`tests/sparql_depth.rs` goes to the limit in each way
//! known, on a quarter less than it is measured against).

use spargebra::Query;
use spargebra::algebra::{AggregateExpression, Expression, Function, GraphPattern, OrderExpression, PropertyPathExpression};
use spargebra::term::{NamedNodePattern, TermPattern, TriplePattern};

use super::array::{Kind, Tok, is_marker, lex};
use super::seq::MATCH;
use crate::{Error, Result};

/// The bytes a level takes: `optimized` KiB in a release build - and in one
/// with any optimization, which measures the same - and `not` in one with
/// none, whose frames keep every temporary, some of them fifty times as much.
/// The second is what a debug build is held to, as cargo makes one unless told
/// otherwise; nothing says how a crate is optimized but a build script.
const fn level(optimized: usize, not: usize) -> usize {
    (if cfg!(debug_assertions) { not } else { optimized }) << 10
}

/// Stack the parser takes for a bracket it is within: 6.2 KiB for an
/// `EXISTS {` or a function's `(`, 2.6 for a `(` or a `{`; 51, 9 and 12
/// without optimization.
const BRACKET: usize = level(10, 68);
/// For a `!` or a sign before another: 0.6 KiB; 3.6.
const SIGN: usize = level(1, 5);
/// For a link of a chain of patterns or of a path, whose variables the
/// parser looks for: 0.5 KiB; 2.6.
const LINK: usize = level(1, 4);
/// For any other, dropped: 0.07 KiB.
const TOKEN: usize = level(1, 8) / 8;

/// Stack an evaluation takes for a graph pattern it is within: 3.3 KiB for a
/// `VALUES` or a `GRAPH` joined, 2.6 for a `UNION`, an `OPTIONAL`, a `BIND`,
/// 3.9 for an `OPTIONAL` in another; 30 at the most.
const PATTERN: usize = level(5, 40);
/// For a triple pattern of a block, joined to those before it, and a triple
/// term it is within: 1.9 KiB; 20.
const TRIPLE: usize = level(3, 26);
/// For an `||`, an `&&`, a `!`, a step of a path: 1.1 KiB; 7.
const CHOICE: usize = level(2, 10);
/// For any other operator, a function's call, an `IF`, a `COALESCE`: 1.1 KiB; 45.
const CALL: usize = level(2, 60);

fn refused(needs: usize, stack: usize) -> Error {
    Error::Query(format!(
        "the query is too deep, its brackets within one another or its patterns or operators one after the other too many: \
         it may need {} KiB of stack, and has {}",
        needs.div_ceil(1024),
        stack / 1024
    ))
}

/// Refuses `text` where reading it may take more than `stack` bytes of stack.
pub(super) fn check_text(text: &str, stack: usize) -> Result<()> {
    // However it is read, it is no deeper than it has brackets and characters: most queries end here.
    let brackets = text.bytes().filter(|b| matches!(b, b'(' | b'[' | b'{')).count() + text.matches("<<").count();
    if brackets * BRACKET + text.len() * LINK <= stack {
        return Ok(());
    }
    let toks = lex(text).map_err(|()| Error::Query("the query is not SPARQL: a string left open, or a stray character".into()))?;
    let needs = text_needs(&toks)?;
    if needs > stack { Err(refused(needs, stack)) } else { Ok(()) }
}

/// What is open at a place of a query's text: a bracket, or the query itself.
struct Scope {
    /// The stack the chains right within it take, since its last comma if it is a `(`.
    chains: usize,
    /// The most those before a comma took: each argument is a chain of its own.
    longest: usize,
    /// The most a bracket within it takes.
    most: usize,
    /// Whether it is a `(`, within which an expression may be read.
    round: bool,
    /// Whether it is, or is within, the rows of a `VALUES`: no chain of any kind.
    data: bool,
}

impl Scope {
    fn needs(&self) -> usize {
        self.chains.max(self.longest) + self.most
    }
}

/// The stack reading `toks` may take.
fn text_needs(toks: &[Tok]) -> Result<usize> {
    let scope = |round, data| Scope { chains: 0, longest: 0, most: 0, round, data };
    let mut open = vec![scope(false, false)];
    let close = |open: &mut Vec<Scope>| {
        let inner = open.pop().expect("one is open");
        let needs = BRACKET + inner.needs();
        match open.last_mut() {
            Some(outer) => {
                outer.most = outer.most.max(needs);
                outer.chains += if outer.data { 0 } else { LINK };
            }
            // Closed more often than opened, which is no query: what follows is in the whole.
            None => open.push(Scope { most: needs, ..scope(false, false) }),
        }
    };
    let (mut values, mut describes) = (false, false);
    for (i, t) in toks.iter().enumerate() {
        ambiguous(toks, i, open.last().is_some_and(|s| s.round && !s.data))?;
        let whole = open.len() == 1;
        let here = open.last_mut().expect("one is open");
        match (t.kind, t.text.as_str()) {
            (Kind::Punct, "(" | "[" | "{" | "{|" | "<<" | "<<(") => {
                let data = here.data || (values && t.text == "{");
                values &= t.text != "{";
                open.push(scope(t.text == "(", data));
            }
            (Kind::Punct, ")" | "]" | "}" | "|}" | ">>" | ")>>") => close(&mut open),
            (Kind::Punct, ",") if here.round => here.longest = here.longest.max(std::mem::take(&mut here.chains)),
            _ => {
                values |= t.kind == Kind::Word && t.text.eq_ignore_ascii_case("VALUES");
                describes |= t.kind == Kind::Word && t.text.eq_ignore_ascii_case("DESCRIBE");
                here.chains += match t.kind {
                    _ if here.data => 0,
                    // Each may be over all that follows it.
                    Kind::Punct if t.text == "!" || (matches!(t.text.as_str(), "+" | "-") && !follows_operand(toks, i)) => SIGN,
                    // The steps of a path are its links, and an expression's operators; the triples
                    // of a block are none, nor what a term is written with.
                    Kind::Punct if matches!(t.text.as_str(), "/" | "|" | "^") => LINK,
                    Kind::Punct if matches!(t.text.as_str(), "." | ";" | "," | "^^") => 0,
                    Kind::Punct => TOKEN,
                    // What a DESCRIBE is asked for is a chain without a sign.
                    _ => usize::from(whole && describes) * TOKEN,
                };
            }
        }
    }
    while open.len() > 1 {
        close(&mut open);
    }
    let whole = open.pop().expect("the query's own");
    Ok(whole.needs())
}

/// Whether token `i` comes after what ends an operand: a `-` there takes one
/// number from another, and is the sign of what follows anywhere else.
fn follows_operand(toks: &[Tok], i: usize) -> bool {
    i.checked_sub(1).map(|j| &toks[j]).is_some_and(|t| t.kind != Kind::Punct || matches!(t.text.as_str(), ")" | "]"))
}

/// Refuses the text where its token `i` may be read by the parser, which
/// takes a character at a time, as something else than the token it is, so
/// that what comes after - brackets in what are strings here - is too. It is
/// no query, or none the grammar takes (see `syntax::check`); in a small one
/// ([`check_text`]) it does not matter.
fn ambiguous(toks: &[Tok], i: usize, in_expression: bool) -> Result<()> {
    let t = &toks[i];
    let otherwise = match t.kind {
        // A long string ends at its first three quotes, whatever quotes run on.
        Kind::Str if t.text.starts_with("\"\"\"") || t.text.starts_with("'''") => {
            let inner = &t.text[3..t.text.len() - 3];
            let quote = t.text.as_bytes()[0];
            let run = inner.bytes().rev().take_while(|b| *b == quote).count();
            let escapes = inner.bytes().rev().skip(run).take_while(|b| *b == b'\\').count();
            run > escapes % 2
        }
        // After an operand `<` may be read as less than, and what follows it as a string or a comment.
        Kind::Iri if in_expression && t.text.contains(['\'', '#', '(', '[']) => {
            i.checked_sub(1).map(|j| &toks[j]).is_some_and(|before| match before.kind {
                Kind::Punct => before.text == ")",
                Kind::Word => before.text.eq_ignore_ascii_case("true") || before.text.eq_ignore_ascii_case("false"),
                _ => true,
            })
        }
        _ => false,
    };
    if otherwise { Err(Error::Query(format!("{} is not one token", t.text))) } else { Ok(()) }
}

/// A part of a query's algebra.
enum Part<'q> {
    Pattern(&'q GraphPattern),
    Expression(&'q Expression, Wanted),
    Path(&'q PropertyPathExpression),
    Term(&'q TermPattern),
}

/// What is wanted of an expression, by which `wide` has it computed again
/// where it may give a number that `spareval` does not hold.
#[derive(Clone, Copy)]
enum Wanted {
    /// A number to compute with or to compare, by what is computed again itself.
    Number,
    Value,
    /// Its effective boolean value.
    Truth,
}

/// Refuses `query` where evaluating it may take more than `stack` bytes of
/// stack: over a store, `sequences`, which takes the patterns that spell its
/// sequences out first (`array::finish`), or as it is.
pub(super) fn check(query: &Query, sequences: bool, stack: usize) -> Result<()> {
    let needs = needs(query, sequences);
    if needs > stack {
        return Err(refused(needs, stack));
    }
    let (Query::Select { pattern, .. } | Query::Construct { pattern, .. } | Query::Describe { pattern, .. } | Query::Ask { pattern, .. }) =
        query;
    if optimizing(pattern).again > OPTIMIZED {
        return Err(Error::Query("the query is too long to plan, its subqueries with a GROUP BY within one another".into()));
    }
    Ok(())
}

/// The patterns the evaluator's optimizer may read again for the groups they
/// are in: less than a second of it.
const OPTIMIZED: u64 = 1 << 20;

/// What the optimizer reads of a pattern and what is in it.
#[derive(Clone, Copy)]
struct Optimizing {
    /// The patterns there are.
    patterns: u64,
    /// Those read to find the types of its variables once.
    types: u64,
    /// Those read more than there are, each time the types are found.
    again: u64,
}

/// What optimizing `p` reads. `sparopt` finds the types of the variables of a
/// pattern anew wherever it plans one over it, and reads the pattern of a
/// group twice to (`infer_graph_pattern_types`), so that groups within one
/// another take twice as long for each. What is long and has no groups in
/// one another reads nothing `again`. Called once [`needs`] has found `p` not
/// too deep.
fn optimizing(p: &GraphPattern) -> Optimizing {
    let of = |parts: &[&GraphPattern]| {
        parts.iter().map(|p| optimizing(p)).fold(Optimizing { patterns: 1, types: 1, again: 0 }, |a, b| Optimizing {
            patterns: a.patterns.saturating_add(b.patterns),
            types: a.types.saturating_add(b.types),
            again: a.again.saturating_add(b.again),
        })
    };
    // The types of what is in it are found, to plan it.
    let found = |o: Optimizing| Optimizing { again: o.again.saturating_add(o.types - o.patterns), ..o };
    match p {
        GraphPattern::Bgp { .. } | GraphPattern::Path { .. } | GraphPattern::Values { .. } | GraphPattern::Service { .. } => of(&[]),
        GraphPattern::Join { left, right }
        | GraphPattern::Union { left, right }
        | GraphPattern::Minus { left, right }
        | GraphPattern::Lateral { left, right }
        | GraphPattern::LeftJoin { left, right, .. } => found(of(&[left, right])),
        GraphPattern::Filter { inner, .. } | GraphPattern::Extend { inner, .. } | GraphPattern::OrderBy { inner, .. } => {
            found(of(&[inner]))
        }
        GraphPattern::Group { inner, .. } => {
            let o = of(&[inner]);
            Optimizing { types: o.types.saturating_mul(2), ..o }
        }
        GraphPattern::Graph { inner, .. }
        | GraphPattern::Project { inner, .. }
        | GraphPattern::Distinct { inner }
        | GraphPattern::Reduced { inner }
        | GraphPattern::Slice { inner, .. } => of(&[inner]),
    }
}

/// The stack evaluating `query` may take: over its parts from the whole
/// down, those still to be looked at kept on the heap.
fn needs(query: &Query, sequences: bool) -> usize {
    let (Query::Select { pattern, .. } | Query::Construct { pattern, .. } | Query::Describe { pattern, .. } | Query::Ask { pattern, .. }) =
        query;
    let mut most = 0;
    let mut left = vec![(Part::Pattern(pattern), 0)];
    while let Some((part, above)) = left.pop() {
        // What this part takes itself, and what is within it.
        let own = match &part {
            Part::Pattern(p) => pattern_needs(p, sequences),
            Part::Expression(e, wanted) => expression_needs(e, *wanted),
            Part::Path(_) => CHOICE,
            Part::Term(_) => TRIPLE,
        };
        let at = above + own;
        most = most.max(at);
        let mut within = |part| left.push((part, at));
        match part {
            Part::Pattern(p) => pattern_parts(p, &mut within),
            Part::Expression(e, wanted) => expression_parts(e, wanted, &mut within),
            Part::Path(p) => match p {
                PropertyPathExpression::NamedNode(_) | PropertyPathExpression::NegatedPropertySet(_) => {}
                PropertyPathExpression::Reverse(a)
                | PropertyPathExpression::ZeroOrMore(a)
                | PropertyPathExpression::OneOrMore(a)
                | PropertyPathExpression::ZeroOrOne(a) => within(Part::Path(a)),
                PropertyPathExpression::Sequence(a, b) | PropertyPathExpression::Alternative(a, b) => {
                    within(Part::Path(a));
                    within(Part::Path(b));
                }
            },
            Part::Term(t) => {
                if let TermPattern::Triple(t) = t {
                    within(Part::Term(&t.subject));
                    within(Part::Term(&t.object));
                }
            }
        }
    }
    most
}

/// What `p` takes itself: its triple patterns are joined one to the other,
/// the values a `GROUP BY` or an `ORDER BY` reads are each a pattern over the one before.
fn pattern_needs(p: &GraphPattern, sequences: bool) -> usize {
    match p {
        GraphPattern::Bgp { patterns } if sequences => PATTERN + patterns.iter().map(triple_needs).sum::<usize>(),
        GraphPattern::Bgp { patterns } => PATTERN + patterns.len() * TRIPLE,
        GraphPattern::Group { variables, aggregates, .. } => (1 + variables.len() + aggregates.len()) * PATTERN,
        GraphPattern::OrderBy { expression, .. } => (1 + expression.len()) * PATTERN,
        // Its right side is evaluated anew for each row of its left.
        GraphPattern::Lateral { .. } => 2 * PATTERN,
        _ => PATTERN,
    }
}

fn expression_needs(e: &Expression, wanted: Wanted) -> usize {
    let own = match e {
        // In an `IF` of `temporal`'s or `wide`'s, in a `COALESCE` of `wide`'s.
        Expression::Equal(..)
        | Expression::Less(..)
        | Expression::LessOrEqual(..)
        | Expression::Greater(..)
        | Expression::GreaterOrEqual(..) => 3 * CALL,
        // Its comparisons in as many `||` as its list may be halved, each in a `COALESCE`
        // and an `IF`; all of them in another of each.
        Expression::In(_, list) => 5 * CALL + (usize::BITS - list.len().leading_zeros()) as usize * CHOICE,
        // As it is in an `IF`; again in a `COALESCE` and another in that.
        Expression::FunctionCall(Function::IsNumeric, _) => 4 * CALL,
        Expression::Or(..) | Expression::And(..) | Expression::Not(_) => CHOICE,
        // Read, not gone down.
        Expression::NamedNode(_) | Expression::Literal(_) | Expression::Variable(_) | Expression::Bound(_) => 0,
        // In a `COALESCE` of `stored`'s, or of `wide`'s.
        Expression::FunctionCall(f, _) if super::stored::deepens(f) => 2 * CALL,
        _ => CALL,
    };
    own + match (e, wanted) {
        // What is wanted of it is wanted of what it gives.
        (Expression::If(..), _) | (_, Wanted::Number) => 0,
        // In a `COALESCE`, an `IF` and a function of `wide`'s.
        (Expression::Variable(_) | Expression::Literal(_) | Expression::Coalesce(_), Wanted::Truth) => 3 * CALL,
        (e, Wanted::Truth) if super::wide::computes(e) || super::wide::may_have_language(e) => 3 * CALL,
        (Expression::FunctionCall(f, _), Wanted::Value) if super::stored::deepens(f) => 0,
        (e, Wanted::Value) if super::wide::computes(e) => CALL,
        _ => 0,
    }
}

/// What a triple pattern takes once `array::finish` has made the sequence
/// patterns: an element that is a variable is a `BIND`, a constant nothing,
/// and the matches of a pattern are a sub-select joined.
fn triple_needs(t: &TriplePattern) -> usize {
    match (&t.predicate, &t.object) {
        (_, TermPattern::NamedNode(_) | TermPattern::Literal(_)) if is_marker(t) => 0,
        _ if is_marker(t) => PATTERN,
        (NamedNodePattern::NamedNode(n), _) if n.as_str().starts_with(MATCH) => TRIPLE + 3 * PATTERN,
        _ => TRIPLE,
    }
}

fn pattern_parts<'q>(p: &'q GraphPattern, within: &mut dyn FnMut(Part<'q>)) {
    match p {
        GraphPattern::Bgp { patterns } => {
            for t in patterns {
                for term in [&t.subject, &t.object] {
                    if matches!(term, TermPattern::Triple(_)) {
                        within(Part::Term(term));
                    }
                }
            }
        }
        GraphPattern::Path { path, .. } => within(Part::Path(path)),
        GraphPattern::Values { .. } => {}
        GraphPattern::Join { left, right }
        | GraphPattern::Union { left, right }
        | GraphPattern::Minus { left, right }
        | GraphPattern::Lateral { left, right } => {
            within(Part::Pattern(left));
            within(Part::Pattern(right));
        }
        GraphPattern::LeftJoin { left, right, expression } => {
            within(Part::Pattern(left));
            within(Part::Pattern(right));
            if let Some(e) = expression {
                within(Part::Expression(e, Wanted::Truth));
            }
        }
        GraphPattern::Filter { expr, inner } => {
            within(Part::Expression(expr, Wanted::Truth));
            within(Part::Pattern(inner));
        }
        GraphPattern::Extend { inner, expression, .. } => {
            within(Part::Expression(expression, Wanted::Value));
            within(Part::Pattern(inner));
        }
        GraphPattern::OrderBy { inner, expression } => {
            for o in expression {
                let (OrderExpression::Asc(e) | OrderExpression::Desc(e)) = o;
                within(Part::Expression(e, Wanted::Value));
            }
            within(Part::Pattern(inner));
        }
        GraphPattern::Group { inner, aggregates, .. } => {
            for (_, a) in aggregates {
                if let AggregateExpression::FunctionCall { expr, .. } = a {
                    within(Part::Expression(expr, Wanted::Value));
                }
            }
            within(Part::Pattern(inner));
        }
        GraphPattern::Graph { inner, .. }
        | GraphPattern::Project { inner, .. }
        | GraphPattern::Distinct { inner }
        | GraphPattern::Reduced { inner }
        | GraphPattern::Slice { inner, .. }
        | GraphPattern::Service { inner, .. } => within(Part::Pattern(inner)),
    }
}

fn expression_parts<'q>(e: &'q Expression, wanted: Wanted, within: &mut dyn FnMut(Part<'q>)) {
    match e {
        Expression::Or(a, b) | Expression::And(a, b) => {
            within(Part::Expression(a, Wanted::Truth));
            within(Part::Expression(b, Wanted::Truth));
        }
        Expression::Not(a) => within(Part::Expression(a, Wanted::Truth)),
        Expression::Equal(a, b)
        | Expression::Greater(a, b)
        | Expression::GreaterOrEqual(a, b)
        | Expression::Less(a, b)
        | Expression::LessOrEqual(a, b)
        | Expression::Add(a, b)
        | Expression::Subtract(a, b)
        | Expression::Multiply(a, b)
        | Expression::Divide(a, b) => {
            within(Part::Expression(a, Wanted::Number));
            within(Part::Expression(b, Wanted::Number));
        }
        Expression::SameTerm(a, b) => {
            within(Part::Expression(a, Wanted::Value));
            within(Part::Expression(b, Wanted::Value));
        }
        Expression::In(a, list) => {
            within(Part::Expression(a, if list.is_empty() { Wanted::Value } else { Wanted::Number }));
            list.iter().for_each(|e| within(Part::Expression(e, Wanted::Number)));
        }
        Expression::UnaryPlus(a) | Expression::UnaryMinus(a) => within(Part::Expression(a, Wanted::Number)),
        Expression::If(condition, a, b) => {
            within(Part::Expression(condition, Wanted::Truth));
            within(Part::Expression(a, wanted));
            within(Part::Expression(b, wanted));
        }
        Expression::Coalesce(list) => list.iter().for_each(|e| within(Part::Expression(e, Wanted::Value))),
        Expression::FunctionCall(f, args) => {
            let number = matches!(f, Function::IsNumeric) || super::wide::computes(e);
            let wanted = if number { Wanted::Number } else { Wanted::Value };
            args.iter().for_each(|e| within(Part::Expression(e, wanted)));
        }
        Expression::Exists(p) => within(Part::Pattern(p)),
        Expression::NamedNode(_) | Expression::Literal(_) | Expression::Variable(_) | Expression::Bound(_) => {}
    }
}
