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
//!   replacement, 900 MB of 60 KB, in one call. [`REPLACE`] answers as
//!   `spareval`'s does, looks at the switch as it goes, and stops at the
//!   longest text a query may make ([`limits::made`]).

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};

use oxrdf as ox;
use regex::{Captures, Regex, RegexBuilder};
use spareval::QueryEvaluator;
use spargebra::Query;
use spargebra::algebra::{AggregateExpression, Expression, Function, GraphPattern};
use spargebra::term::{NamedNodePattern, TermPattern, TriplePattern, Variable};

use super::{limits, walk};

/// The function `REPLACE` is made into.
pub(super) const REPLACE: &str = "urn:x-beakgraph:replace";

/// The variables given to solutions that bind nothing are named so, and
/// numbered: with a space, so that no query names one.
const HIDDEN: &str = "beakgraph step ";

/// The compiled patterns of `REPLACE` that are kept.
const PATTERNS: usize = 64;

/// What `spareval` lets a compiled pattern take.
const PATTERN_SIZE: usize = 1_000_000;

/// Rewrites `query` (see the module's documentation); says whether it now
/// calls [`REPLACE`].
pub(super) fn query(query: &mut Query) -> bool {
    let mut replaces = false;
    walk::patterns(walk::pattern_of(query), &mut |p| {
        walk::own_expressions(p, &mut |e| {
            walk::expressions(e, &mut |e| {
                if let Expression::FunctionCall(f @ Function::Replace, _) = e {
                    *f = Function::Custom(ox::NamedNode::new_unchecked(REPLACE));
                    replaces = true;
                }
            });
        });
    });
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
    replaces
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

/// `evaluator` with [`REPLACE`].
pub(super) fn with_functions(evaluator: QueryEvaluator) -> QueryEvaluator {
    type Compiled = Arc<Mutex<HashMap<(String, String), Option<Regex>>>>;
    let compiled = Compiled::default();
    evaluator.with_custom_function(ox::NamedNode::new_unchecked(REPLACE), move |args| {
        let (text, pattern, replacement, flags) = match args {
            [ox::Term::Literal(text), pattern, replacement] => (text, simple(pattern)?, simple(replacement)?, ""),
            [ox::Term::Literal(text), pattern, replacement, flags] => (text, simple(pattern)?, simple(replacement)?, simple(flags)?),
            _ => return None,
        };
        if text.language().is_none() && text.datatype() != ox::vocab::xsd::STRING {
            return None;
        }
        let regex = {
            let mut compiled = compiled.lock().unwrap_or_else(|e| e.into_inner());
            let key = (pattern.to_owned(), flags.to_owned());
            match compiled.get(&key) {
                Some(regex) => regex.clone(),
                None => {
                    if compiled.len() >= PATTERNS {
                        compiled.clear();
                    }
                    let regex = compile(pattern, flags);
                    compiled.insert(key, regex.clone());
                    regex
                }
            }
        }?;
        let Some(replaced) = replace(&regex, text.value(), replacement) else { return Some(args[0].clone()) };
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

/// `pattern` with `flags`, as `spareval` compiles it.
fn compile(pattern: &str, flags: &str) -> Option<Regex> {
    let quoted = flags.contains('q').then(|| regex::escape(pattern));
    let mut builder = RegexBuilder::new(quoted.as_deref().unwrap_or(pattern));
    builder.size_limit(PATTERN_SIZE);
    for flag in flags.chars() {
        match flag {
            's' => builder.dot_matches_new_line(true),
            'm' => builder.multi_line(true),
            'i' => builder.case_insensitive(true),
            'x' => builder.ignore_whitespace(true),
            'q' => &mut builder,
            _ => return None,
        };
    }
    builder.build().ok()
}

/// `Regex::replace_all`, which this is but for the steps it takes and the
/// length it stops at; `None` where nothing matches.
fn replace(regex: &Regex, text: &str, replacement: &str) -> Option<String> {
    let pieces = pieces(replacement);
    let mut out = String::new();
    let (mut at, mut any) = (0, false);
    let mut add = |found: std::ops::Range<usize>, groups: Option<&Captures<'_>>| {
        limits::step();
        if groups.is_some() {
            limits::text(replacement.len());
        }
        any = true;
        out.push_str(&text[at..found.start]);
        for piece in &pieces {
            let before = out.len();
            match groups {
                Some(groups) if piece.starts_with('$') => groups.expand(piece, &mut out),
                _ => out.push_str(piece),
            }
            limits::text(out.len() - before);
            limits::made(out.len());
        }
        at = found.end;
    };
    if replacement.contains('$') {
        regex.captures_iter(text).for_each(|c| add(c.get_match().range(), Some(&c)));
    } else {
        regex.find_iter(text).for_each(|m| add(m.range(), None));
    }
    any.then(|| out + &text[at..])
}

/// `replacement` cut before each `$` that begins a group's name or `$$`: a
/// piece makes no more than one group's text and itself.
fn pieces(replacement: &str) -> Vec<&str> {
    let mut pieces = Vec::new();
    let mut rest = replacement;
    while !rest.is_empty() {
        // The name of a group in braces may hold a `$`.
        let named = if rest.starts_with("$$") {
            2
        } else if rest.starts_with("${") {
            rest.find('}').map_or(1, |end| end + 1)
        } else {
            usize::from(rest.starts_with('$'))
        };
        let end = rest[named..].find('$').map_or(rest.len(), |next| named + next);
        let (piece, after) = rest.split_at(end);
        pieces.push(piece);
        rest = after;
    }
    pieces
}

#[cfg(test)]
mod tests {
    use super::*;

    /// As the library's own does, whatever the replacement names.
    #[test]
    fn replaces_as_the_library_does() {
        let texts = ["", "abcabc", "aaa", "caf\u{e9} \u{1f600}\u{1f600}", "x$y", "line\nline"];
        let patterns = ["b", "(b)(c)?", "", "a*", "(?<n>[a-c])(?<m>.)", "zzz", "^", "$", "\\$", ".", "(?m)^l"];
        let replacements =
            ["", "-", "$0", "$1", "$1$2", "$n", "${n}x", "$nx", "$$", "$$$0$$", "a$", "${", "${n$m}", "$ {n}", "[$9]", "${1}${2}$", "$$$"];
        for pattern in patterns {
            let regex = compile(pattern, "").unwrap();
            for text in texts {
                for replacement in replacements {
                    let ours = replace(&regex, text, replacement);
                    assert_eq!(ours.is_none(), regex.find(text).is_none(), "{pattern} in {text:?}");
                    assert_eq!(
                        ours.as_deref().unwrap_or(text),
                        regex.replace_all(text, replacement),
                        "{pattern} in {text:?} by {replacement}"
                    );
                }
            }
        }
        assert!(compile("a", "z").is_none() && compile("(", "").is_none());
        assert_eq!(replace(&compile("A.", "iq").unwrap(), "xa.y", "-").as_deref(), Some("x-y"));
    }
}
