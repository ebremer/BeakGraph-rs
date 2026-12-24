//! What an evaluation would do for long without a step, made to take steps
//! (see `limits`), so that its switch stops it.
//!
//! - **Solutions that bind nothing.** Joining two copies no term, so the
//!   joins of `VALUES ?v { UNDEF UNDEF ... }`, of `{} UNION {}` and of
//!   subqueries for a variable that is never bound ran on whatever the time
//!   limit: four blocks of 300 rows are 8 * 10^9 of them. Where both sides of
//!   a join may give several, one is given a variable of its own, bound to a
//!   constant ([`HIDDEN`]): no query can name it, nothing reads it, and each
//!   of the join's solutions is a copy of it.
//! - **`REPLACE`**, which makes a text as long as its matches times its
//!   replacement, 900 MB of 60 KB, in one call. [`REPLACE`] looks at the
//!   switch as it goes, and stops at the longest text a query may make
//!   ([`limits::made`]). Its patterns are those of `REGEX` (`pattern`), its
//!   replacement is read as XPath's `fn:replace` does, and the reference since
//!   Jena 6.4.0: `$1x` is the group 1 and an `x`, `$12` the group 1 and a `2`
//!   where there are not twelve, `$9` nothing where there are not nine, `\$` a
//!   dollar sign and `\\` a backslash. Any other `$` or `\` is an error,
//!   whether something matches or not; with the flag `q` each stands for
//!   itself. A match of nothing is replaced where it is the first, and is left
//!   where it is not (`XSDFuncOp.replaceAll`): `REPLACE("abab", "z*", "-")` is
//!   `-abab`.
//! - **`REGEX`**, whose pattern is made one `spareval`'s engine reads; [`REGEX`]
//!   is for one it does not, and for one that is not written in the query.
//!
//! A pattern written in the query that is none, `"("`, is an error of the
//! query, as in the reference, and not of the expression: it is so for every
//! solution.

use std::collections::HashSet;

use oxrdf as ox;
use spareval::QueryEvaluator;
use spargebra::Query;
use spargebra::algebra::{AggregateExpression, Expression, Function, GraphPattern};
use spargebra::term::{NamedNodePattern, TermPattern, TriplePattern, Variable};

use super::pattern::{self, Pattern, Patterns};
use super::{limits, walk};

/// The function `REPLACE` is made into.
pub(super) const REPLACE: &str = "urn:x-beakgraph:replace";
/// The function `REGEX` is made into, where `spareval` does not have the pattern.
pub(super) const REGEX: &str = "urn:x-beakgraph:regex";

/// The variables given to solutions that bind nothing are named so, and
/// numbered: with a space, so that no query names one.
const HIDDEN: &str = "beakgraph step ";

/// Rewrites `query` (see the module's documentation); says whether it now
/// calls [`REPLACE`] or [`REGEX`]. An error for a pattern written in it that is none.
pub(super) fn query(query: &mut Query) -> crate::Result<bool> {
    let mut calls = false;
    let mut checked = Ok(());
    walk::patterns(walk::pattern_of(query), &mut |p| {
        walk::own_expressions(p, &mut |e| {
            walk::expressions(e, &mut |e| {
                if let Expression::FunctionCall(f @ (Function::Regex | Function::Replace), args) = e
                    && checked.is_ok()
                {
                    checked = check(args, if *f == Function::Regex { 2 } else { 3 });
                }
                let own = match e {
                    Expression::FunctionCall(f @ Function::Replace, _) => Some((f, REPLACE)),
                    Expression::FunctionCall(f @ Function::Regex, args) => (!native(args)).then_some((f, REGEX)),
                    _ => None,
                };
                if let Some((f, own)) = own {
                    *f = Function::Custom(ox::NamedNode::new_unchecked(own));
                    calls = true;
                }
            });
        });
    });
    checked?;
    let mut hidden = 0;
    let select = matches!(query, Query::Select { .. });
    let top = walk::pattern_of(query);
    let mut variables = Vec::new();
    if select {
        top.on_in_scope_variable(|v| {
            if !variables.contains(v) {
                variables.push(v.clone());
            }
        });
    }
    given(top, &mut hidden);
    // A pattern with no SELECT of its own around it (a CONSTRUCT's) answers with all it binds.
    if hidden > 0 && select {
        project(top, variables);
    }
    Ok(calls)
}

/// The string written in the query that `e` is.
fn written(e: &Expression) -> Option<&str> {
    match e {
        Expression::Literal(l) if l.datatype() == ox::vocab::xsd::STRING => Some(l.value()),
        _ => None,
    }
}

/// An error if the second of `args` is written in the query and is no pattern,
/// or the one at `flags` no flags.
fn check(args: &[Expression], flags: usize) -> crate::Result<()> {
    let flags = args.get(flags).map_or(Some(""), written);
    args.get(1).and_then(written).zip(flags).map_or(Ok(()), |(pattern, flags)| pattern::check(pattern, flags))
}

/// Whether the pattern of a `REGEX` is written in the query and is one for
/// `spareval`'s engine: `args` are then as that reads them.
fn native(args: &mut Vec<Expression>) -> bool {
    let flags = args.get(2).map_or(Some(""), written);
    let made = args.get(1).and_then(written).zip(flags).and_then(|(pattern, flags)| pattern::native(pattern, flags));
    let Some((pattern, flags)) = made else { return false };
    args.truncate(1);
    args.extend([pattern, flags].map(|s| Expression::Literal(ox::Literal::new_simple_literal(s))));
    true
}

/// How many solutions that bind nothing a pattern may give.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Empty {
    None,
    One,
    /// More than one, but no more than the query has rows and branches written
    /// in it, or its patterns give solutions that took a step each.
    Many,
}

/// What is known of a pattern's solutions, whatever the data.
struct Given {
    empty: Empty,
    /// There is one at the most.
    single: bool,
    /// The variables each of them binds.
    bound: HashSet<Variable>,
}

impl Given {
    /// Those of one solution that binds nothing, or of none.
    fn one() -> Self {
        Given { empty: Empty::One, single: true, bound: HashSet::new() }
    }

    fn of(bound: HashSet<Variable>) -> Self {
        Given { empty: if bound.is_empty() { Empty::Many } else { Empty::None }, single: false, bound }
    }
}

/// What `p` gives, the joins in it rewritten (see the module's
/// documentation), `hidden` the variables given so far.
fn given(p: &mut GraphPattern, hidden: &mut usize) -> Given {
    // The patterns of its EXISTS are joined with nothing.
    walk::own_expressions(p, &mut |e| {
        walk::exists(e, &mut |p| {
            given(p, hidden);
        });
    });
    match p {
        GraphPattern::Bgp { patterns } => {
            let mut bound = HashSet::new();
            let open = patterns.iter().fold(false, |open, t| binds(t, &mut bound) | open);
            // Without a variable it is found once or not at all; a blank node is bound as one is.
            if open { Given { empty: Empty::None, single: false, bound } } else { Given::one() }
        }
        GraphPattern::Path { subject, object, .. } => {
            let mut bound = HashSet::new();
            let open = term(subject, &mut bound) | term(object, &mut bound);
            if open { Given { empty: Empty::None, single: false, bound } } else { Given::one() }
        }
        GraphPattern::Values { variables, bindings } => {
            let empty = match bindings.iter().filter(|row| row.iter().all(Option::is_none)).count() {
                0 => Empty::None,
                1 => Empty::One,
                _ => Empty::Many,
            };
            let always = |i: usize| bindings.iter().all(|row| row.get(i).is_some_and(Option::is_some));
            let bound = variables.iter().enumerate().filter(|(i, _)| always(*i)).map(|(_, v)| v.clone()).collect();
            Given { empty, single: bindings.len() <= 1, bound }
        }
        GraphPattern::Join { left, right } | GraphPattern::Lateral { left, right } => {
            let (l, r) = (given(left, hidden), given(right, hidden));
            let empty = joined(left, l.empty, r.empty, hidden);
            Given { empty, single: l.single && r.single, bound: l.bound.into_iter().chain(r.bound).collect() }
        }
        GraphPattern::LeftJoin { left, right, .. } => {
            let (l, r) = (given(left, hidden), given(right, hidden));
            // One alone where it joins with none.
            let empty = joined(left, l.empty, r.empty.max(Empty::One), hidden);
            Given { empty, single: l.single && r.single, bound: l.bound }
        }
        GraphPattern::Union { left, right } => {
            let (l, r) = (given(left, hidden), given(right, hidden));
            let empty = match (l.empty, r.empty) {
                (Empty::None, n) | (n, Empty::None) => n,
                _ => Empty::Many,
            };
            Given { empty, single: false, bound: l.bound.into_iter().filter(|v| r.bound.contains(v)).collect() }
        }
        GraphPattern::Minus { left, right } => {
            given(right, hidden);
            given(left, hidden)
        }
        GraphPattern::Filter { inner, .. }
        | GraphPattern::OrderBy { inner, .. }
        | GraphPattern::Distinct { inner }
        | GraphPattern::Reduced { inner } => given(inner, hidden),
        GraphPattern::Slice { inner, length, .. } => {
            let g = given(inner, hidden);
            Given { single: g.single || length.is_some_and(|n| n <= 1), ..g }
        }
        GraphPattern::Extend { inner, variable, expression } => {
            let mut g = given(inner, hidden);
            // An expression that fails binds nothing.
            let always = match expression {
                Expression::Literal(_) | Expression::NamedNode(_) => true,
                Expression::Variable(v) => g.bound.contains(v),
                _ => false,
            };
            if always {
                g.bound.insert(variable.clone());
                g.empty = Empty::None;
            }
            g
        }
        GraphPattern::Graph { name, inner } => {
            let mut g = given(inner, hidden);
            if let NamedNodePattern::Variable(v) = name {
                g.bound.insert(v.clone());
                (g.empty, g.single) = (Empty::None, false);
            }
            g
        }
        GraphPattern::Project { inner, variables } => {
            let g = given(inner, hidden);
            // What a solution bound may be left out of it.
            let bound: HashSet<Variable> = variables.iter().filter(|v| g.bound.contains(*v)).cloned().collect();
            if g.single { Given { empty: Empty::One, single: true, bound } } else { Given::of(bound) }
        }
        GraphPattern::Group { inner, variables, aggregates } => {
            let before = *hidden;
            let mut all = Vec::new();
            inner.on_in_scope_variable(|v| all.push(v.clone()));
            let g = given(inner, hidden);
            let counts_distinct = |a: &AggregateExpression| matches!(a, AggregateExpression::CountSolutions { distinct: true });
            if *hidden > before && aggregates.iter().any(|(_, a)| counts_distinct(a)) {
                // Two solutions that differ in a hidden variable only are one to `COUNT(DISTINCT *)`.
                project(inner, all);
            }
            // Its solutions differ in what they are grouped by, so that one at the most has none of it.
            Given {
                empty: Empty::One,
                single: variables.is_empty(),
                bound: variables.iter().filter(|v| g.bound.contains(*v)).cloned().collect(),
            }
        }
        // No endpoint is called from here: a SERVICE SILENT is one solution that binds nothing.
        GraphPattern::Service { .. } => Given::one(),
    }
}

/// How many solutions of a join bind nothing, `left` with `l` of them and
/// what it is joined with with `r`: `left` given a hidden variable where both
/// have many, so that each of the join's takes a step.
fn joined(left: &mut GraphPattern, l: Empty, r: Empty, hidden: &mut usize) -> Empty {
    match (l, r) {
        (Empty::None, _) | (_, Empty::None) => Empty::None,
        (Empty::One, n) | (n, Empty::One) => n,
        (Empty::Many, Empty::Many) => {
            let inner = std::mem::replace(left, GraphPattern::Bgp { patterns: Vec::new() });
            *left = GraphPattern::Extend {
                inner: Box::new(inner),
                variable: Variable::new_unchecked(format!("{HIDDEN}{hidden}")),
                expression: Expression::Literal(ox::Literal::from(0)),
            };
            *hidden += 1;
            Empty::None
        }
    }
}

/// `p` as a subquery for `variables`, unless it is one already.
fn project(p: &mut GraphPattern, variables: Vec<Variable>) {
    let mut inside = &*p;
    while let GraphPattern::Slice { inner, .. } | GraphPattern::Distinct { inner } | GraphPattern::Reduced { inner } = inside {
        inside = inner;
    }
    if !matches!(inside, GraphPattern::Project { .. }) {
        let inner = std::mem::replace(p, GraphPattern::Bgp { patterns: Vec::new() });
        *p = GraphPattern::Project { inner: Box::new(inner), variables };
    }
}

/// Whether a solution of `t` binds something; the variables it does added to `bound`.
fn binds(t: &TriplePattern, bound: &mut HashSet<Variable>) -> bool {
    let predicate = match &t.predicate {
        NamedNodePattern::Variable(v) => {
            bound.insert(v.clone());
            true
        }
        NamedNodePattern::NamedNode(_) => false,
    };
    term(&t.subject, bound) | term(&t.object, bound) | predicate
}

fn term(t: &TermPattern, bound: &mut HashSet<Variable>) -> bool {
    match t {
        TermPattern::Variable(v) => {
            bound.insert(v.clone());
            true
        }
        TermPattern::BlankNode(_) => true,
        TermPattern::Triple(t) => binds(t, bound),
        TermPattern::NamedNode(_) | TermPattern::Literal(_) => false,
    }
}

/// `evaluator` with [`REPLACE`] and [`REGEX`].
pub(super) fn with_functions(evaluator: QueryEvaluator) -> QueryEvaluator {
    let patterns = Patterns::default();
    let of_replace = patterns.clone();
    let evaluator = evaluator.with_custom_function(ox::NamedNode::new_unchecked(REGEX), move |args| {
        let (text, pattern, flags) = match args {
            [ox::Term::Literal(text), pattern] => (text, simple(pattern)?, ""),
            [ox::Term::Literal(text), pattern, flags] => (text, simple(pattern)?, simple(flags)?),
            _ => return None,
        };
        if text.language().is_none() && text.datatype() != ox::vocab::xsd::STRING {
            return None;
        }
        limits::text(text.value().len());
        Some(ox::Literal::from(patterns.get(pattern, flags)?.matches(text.value())).into())
    });
    evaluator.with_custom_function(ox::NamedNode::new_unchecked(REPLACE), move |args| {
        let (text, pattern, replacement, flags) = match args {
            [ox::Term::Literal(text), pattern, replacement] => (text, simple(pattern)?, simple(replacement)?, ""),
            [ox::Term::Literal(text), pattern, replacement, flags] => (text, simple(pattern)?, simple(replacement)?, simple(flags)?),
            _ => return None,
        };
        if text.language().is_none() && text.datatype() != ox::vocab::xsd::STRING {
            return None;
        }
        let pattern = of_replace.get(pattern, flags)?;
        let replacement = if flags.contains('q') { vec![Piece::Text(replacement)] } else { read(replacement, pattern.len())? };
        let Some(replaced) = replace(&pattern, text.value(), &replacement) else { return Some(args[0].clone()) };
        Some(
            match (text.language(), text.direction()) {
                (Some(language), Some(direction)) => {
                    ox::Literal::new_directional_language_tagged_literal_unchecked(replaced, language, direction)
                }
                (Some(language), None) => ox::Literal::new_language_tagged_literal_unchecked(replaced, language),
                (None, _) => ox::Literal::new_simple_literal(replaced),
            }
            .into(),
        )
    })
}

/// The string `t` is.
fn simple(t: &ox::Term) -> Option<&str> {
    match t {
        ox::Term::Literal(l) if l.language().is_none() && l.datatype() == ox::vocab::xsd::STRING => Some(l.value()),
        _ => None,
    }
}

/// `text` with what `pattern` matches in it made `replacement`, as Jena does it
/// (see the module's documentation); `None` where nothing matches.
fn replace(pattern: &Pattern, text: &str, replacement: &[Piece<'_>]) -> Option<String> {
    let mut groups = pattern.groups();
    let grouped = replacement.iter().any(|p| matches!(p, Piece::Group(_)));
    // As long as it is written, whatever its groups hold.
    let written = replacement.iter().map(|p| if let Piece::Text(text) = p { text.len() } else { 2 }).sum();
    let mut out = String::new();
    // What is copied so far, and where the next match is looked for.
    let (mut copied, mut from, mut matched) = (0, 0, false);
    while from <= text.len() {
        limits::step();
        let Some(found) = pattern.find(text, from, grouped.then_some(&mut groups)) else { break };
        // Past a match of nothing, the next begins at least a character on.
        from = if found.is_empty() { found.end + text[found.end..].chars().next().map_or(1, char::len_utf8) } else { found.end };
        if found.is_empty() && matched {
            continue;
        }
        matched = true;
        out.push_str(&text[copied..found.start]);
        limits::text(written);
        for piece in replacement {
            let piece = match piece {
                Piece::Text(text) => text,
                // One that is no part of the match gives nothing.
                Piece::Group(n) => groups.get(*n).map_or("", |at| &text[at]),
            };
            out.push_str(piece);
            limits::text(piece.len());
            limits::made(out.len());
        }
        copied = found.end;
    }
    matched.then(|| out + &text[copied..])
}

/// A part of a replacement: text, or what a group of the match holds.
enum Piece<'r> {
    Text(&'r str),
    Group(usize),
}

/// `replacement` as XPath's `fn:replace` reads it for a pattern of `groups`
/// groups, the match itself the first; `None` where it is none: a `\` before
/// anything but a `\` or a `$`, a `$` before what is no digit.
fn read(replacement: &str, groups: usize) -> Option<Vec<Piece<'_>>> {
    let mut pieces = Vec::new();
    let mut rest = replacement;
    while !rest.is_empty() {
        let next = rest.find(['\\', '$']).unwrap_or(rest.len());
        if next > 0 {
            pieces.push(Piece::Text(&rest[..next]));
            rest = &rest[next..];
        } else if let Some(escaped) = rest.strip_prefix('\\') {
            if !escaped.starts_with(['\\', '$']) {
                return None;
            }
            pieces.push(Piece::Text(&escaped[..1]));
            rest = &escaped[1..];
        } else {
            // The first digit is a group's; one more is its number's as long as there is such a group.
            let digits = rest[1..].bytes().take_while(u8::is_ascii_digit).map(|b| usize::from(b - b'0'));
            let (mut group, mut taken) = (None, 0);
            for digit in digits {
                let number = group.unwrap_or(0) * 10 + digit;
                if group.is_some() && number >= groups {
                    break;
                }
                (group, taken) = (Some(number), taken + 1);
                if number >= groups {
                    break;
                }
            }
            // A group there is not holds nothing.
            pieces.extend(Some(group?).filter(|&n| n < groups).map(Piece::Group));
            rest = &rest[1 + taken..];
        }
    }
    Some(pieces)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What a table's field stands for.
    fn plain(s: &str) -> String {
        let mut out = String::new();
        let mut chars = s.chars();
        while let Some(c) = chars.next() {
            out.push(match c {
                '\\' => match chars.next().unwrap() {
                    't' => '\t',
                    'r' => '\r',
                    'n' => '\n',
                    c => c,
                },
                c => c,
            });
        }
        out
    }

    /// `text` with `replacement` as a query has it; `None` for an error.
    fn made(pattern: &Pattern, text: &str, replacement: &str) -> Option<String> {
        Some(replace(pattern, text, &read(replacement, pattern.len())?).unwrap_or_else(|| text.to_owned()))
    }

    /// As the reference's own does (`testdata/java/Replace.java`), whatever
    /// the replacement names and wherever a match is empty.
    #[test]
    fn replaces_as_the_reference_does() {
        let table = include_str!("../../../../testdata/java/replace.txt");
        let mut errors = 0;
        for line in table.lines() {
            let [text, pattern, replacement, expected] = line.split('\t').collect::<Vec<_>>()[..] else { panic!("{line}") };
            let (text, pattern, replacement) = (plain(text), plain(pattern), plain(replacement));
            let ours = made(&Pattern::new(&pattern, "").unwrap(), &text, &replacement);
            errors += usize::from(ours.is_none());
            assert_eq!(ours, (expected != "!").then(|| plain(expected)), "{line}");
        }
        assert!(table.lines().count() > 5_000 && errors > 1_000, "{errors}");
    }

    /// Patterns as the reference reads them (`testdata/java/Regex.java`, which
    /// says what is read otherwise on purpose).
    #[test]
    fn finds_what_the_reference_does() {
        let table = include_str!("../../../../testdata/java/regex.txt");
        let mut wrong = Vec::new();
        let mut errors = 0;
        for line in table.lines() {
            let [text, pattern, flags, expected] = line.split('\t').collect::<Vec<_>>()[..] else { panic!("{line}") };
            let text = plain(text);
            let ours = Pattern::new(&plain(pattern), flags).and_then(|p| made(&p, &text, "[$0|$1]"));
            errors += usize::from(expected == "!");
            if ours != (expected != "!").then(|| plain(expected)) {
                wrong.push(format!("{line}\t{ours:?}"));
            }
        }
        assert!(wrong.is_empty(), "{} of {}:\n{}", wrong.len(), table.lines().count(), wrong[..wrong.len().min(20)].join("\n"));
        assert!(table.lines().count() > 10_000 && errors > 1_000, "{errors}");
    }

    #[test]
    fn flags_and_patterns_that_are_none() {
        assert!(Pattern::new("a", "z").is_none() && Pattern::new("(", "").is_none());
        assert_eq!(made(&Pattern::new("A.", "iq").unwrap(), "xa.y", "-").unwrap(), "x-y");
        // Characters of more than one byte, a match of nothing before each.
        assert_eq!(made(&Pattern::new("x*", "").unwrap(), "\u{1f600}\u{1f600}x", "-").unwrap(), "-\u{1f600}\u{1f600}-");
    }
}
