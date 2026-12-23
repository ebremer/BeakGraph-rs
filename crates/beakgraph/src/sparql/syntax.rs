//! Where `spargebra` reads a query otherwise than the SPARQL grammar does.
//!
//! [`retry`] reads again a query `spargebra` refused, made into one it takes
//! that means the same:
//!
//! - `TRUE` and `False`: the grammar's keywords are case-insensitive,
//!   `spargebra`'s `true` and `false` lower case only;
//! - a `CONSTRUCT` with `GROUP BY`, which `spargebra` refuses whatever it
//!   holds: read as a `SELECT` of the template's variables, whose pattern
//!   the template is then built from;
//! - a `SELECT` expression that names the variable of one before it (`(COUNT(?v)
//!   AS ?n) (?n + 1 AS ?m)`, SPARQL 1.2): the earlier expression is written in
//!   its place.
//!
//! [`dotted_names`] escapes the dots of a prefixed name whose local part holds
//! two runs of them or more (`kwgr:administrativeRegion.USA.13`), before
//! `spargebra` reads the query: its `PN_LOCAL` takes one run and stops at the
//! second, where the grammar's takes a dot anywhere but at the end. An escaped
//! dot names the same IRI.
//!
//! [`spelling`] spells a query one way whatever its comments and spacing,
//! for the endpoint's cache to know it when it is asked again.
//!
//! [`check`] refuses what `spargebra` takes and the grammar does not:
//!
//! - `?x<?a&&?b>?y`, where the longest token is the IRI `<?a&&?b>`;
//! - a triple term whose subject is a literal or a triple term;
//! - an aggregate in an aggregate's argument.
//!
//! [`template_order`] puts a `CONSTRUCT` template's triples in the order
//! Jena's parser gives them, which is the order its answer is built in.

use spargebra::algebra::{AggregateExpression, GraphPattern};
use std::collections::{HashMap, HashSet};

use spargebra::term::{NamedNodePattern, TermPattern, TriplePattern, Variable};
use spargebra::{Query, SparqlParser};

use super::array::{Kind, Tok, lex};
use super::{depth, walk};
use crate::{Error, Result};

/// `text`, which `spargebra` refused, read again as described above; `None`
/// when that does not make a query of it, or one too deep for `stack` bytes
/// of stack ([`depth`]).
pub(super) fn retry(parser: &SparqlParser, text: &str, stack: usize) -> Option<Query> {
    // Each fix is tried on top of the one before; spargebra's message does not
    // say which is wanted (it names what it expected where it stopped).
    let lowered = booleans(text);
    let text = lowered.as_deref().unwrap_or(text);
    if lowered.is_some()
        && let Ok(query) = parser.clone().parse_query(text)
    {
        return Some(query);
    }
    let reused = reuse(text);
    let text = reused.as_deref().unwrap_or(text);
    // An expression written into the next is a bracket deeper there.
    depth::check_text(text, stack).ok()?;
    if reused.is_some()
        && let Ok(query) = parser.clone().parse_query(text)
    {
        return Some(query);
    }
    construct_grouped(parser, text)
}

/// `chars` with each range of `edits` (in characters, in order, apart)
/// replaced.
fn edit(chars: &[char], edits: &[(usize, usize, String)]) -> String {
    let mut out = String::with_capacity(chars.len());
    let mut at = 0;
    for (from, to, with) in edits {
        out.extend(&chars[at..*from]);
        out.push_str(with);
        at = *to;
    }
    out.extend(&chars[at..]);
    out
}

fn is_word(t: &Tok, word: &str) -> bool {
    t.kind == Kind::Word && t.text.eq_ignore_ascii_case(word)
}

fn is_punct(t: &Tok, punct: &str) -> bool {
    t.kind == Kind::Punct && t.text == punct
}

/// `text` with its booleans in lower case, if any is not.
fn booleans(text: &str) -> Option<String> {
    let toks = lex(text).ok()?;
    let edits: Vec<(usize, usize, String)> = toks
        .iter()
        .filter(|t| (is_word(t, "true") || is_word(t, "false")) && t.text.bytes().any(|b| b.is_ascii_uppercase()))
        .map(|t| (t.from, t.to, t.text.to_ascii_lowercase()))
        .collect();
    (!edits.is_empty()).then(|| edit(&text.chars().collect::<Vec<_>>(), &edits))
}

/// `text` with the dots of its prefixed names' local parts escaped (`\.`),
/// if one local part holds two runs of dots or more; `None` when none does.
pub(super) fn dotted_names(text: &str) -> Option<String> {
    let toks = lex(text).ok()?;
    let edits: Vec<(usize, usize, String)> = toks
        .iter()
        .filter(|t| t.kind == Kind::PName)
        .filter_map(|t| {
            let (prefix, local) = t.text.split_at(t.text.find(':')? + 1);
            if dot_runs(local) < 2 {
                return None;
            }
            let mut out = prefix.to_owned();
            let mut chars = local.chars();
            while let Some(c) = chars.next() {
                match c {
                    // An escape already there stays as it is.
                    '\\' => {
                        out.push(c);
                        out.extend(chars.next());
                    }
                    '.' => out.push_str("\\."),
                    c => out.push(c),
                }
            }
            Some((t.from, t.to, out))
        })
        .collect();
    (!edits.is_empty()).then(|| edit(&text.chars().collect::<Vec<_>>(), &edits))
}

/// `text` spelled one way whatever its comments and spacing: its tokens one
/// space apart, its keywords and function names (which the grammar reads in
/// any case) in upper case, its variables with `?`. Two queries spelled the
/// same are the same query; `None` when `text` does not lex.
#[cfg(feature = "endpoint")]
pub(super) fn spelling(text: &str) -> Option<String> {
    let toks = lex(text).ok()?;
    let mut out = String::with_capacity(text.len());
    for t in &toks {
        if !out.is_empty() {
            out.push(' ');
        }
        match t.kind {
            Kind::Word => out.push_str(&t.text.to_ascii_uppercase()),
            Kind::Var => {
                out.push('?');
                out.push_str(&t.text[1..]);
            }
            _ => out.push_str(&t.text),
        }
    }
    Some(out)
}

/// The runs of dots, not escaped, in a prefixed name's local part.
fn dot_runs(local: &str) -> usize {
    let (mut runs, mut in_run) = (0, false);
    let mut chars = local.chars();
    while let Some(c) = chars.next() {
        match c {
            '\\' => {
                chars.next();
                in_run = false;
            }
            '.' => {
                runs += usize::from(!in_run);
                in_run = true;
            }
            _ => in_run = false,
        }
    }
    runs
}

/// The index of the token that closes the bracket `open` opens at `at`.
fn closing(toks: &[Tok], at: usize, open: &str, close: &str) -> Option<usize> {
    let mut depth = 0usize;
    for (i, t) in toks.iter().enumerate().skip(at) {
        if is_punct(t, open) {
            depth += 1;
        } else if is_punct(t, close) {
            depth -= 1;
            if depth == 0 {
                return Some(i);
            }
        }
    }
    None
}

/// A `CONSTRUCT { template } ...` with `GROUP BY`: the template read on its
/// own, the rest as `SELECT` of the template's variables.
fn construct_grouped(parser: &SparqlParser, text: &str) -> Option<Query> {
    let toks = lex(text).ok()?;
    let chars: Vec<char> = text.chars().collect();
    let c = toks.iter().position(|t| is_word(t, "CONSTRUCT"))?;
    if !toks.get(c + 1).is_some_and(|t| is_punct(t, "{")) || !toks.iter().any(|t| is_word(t, "GROUP")) {
        return None;
    }
    let end = closing(&toks, c + 1, "{", "}")?;
    let prologue: String = chars[..toks[c].from].iter().collect();
    let template: String = chars[toks[c + 1].from..toks[end].to].iter().collect();
    let rest: String = chars[toks[end].to..].iter().collect();
    let Ok(Query::Construct { template, .. }) = parser.clone().parse_query(&format!("{prologue} CONSTRUCT {template} WHERE {{}}")) else {
        return None;
    };
    let mut variables: Vec<Variable> = Vec::new();
    for t in &template {
        template_variables(t, &mut variables);
    }
    if variables.is_empty() {
        return None;
    }
    let projection = variables.iter().map(ToString::to_string).collect::<Vec<_>>().join(" ");
    let Ok(Query::Select { dataset, pattern, base_iri }) = parser.clone().parse_query(&format!("{prologue} SELECT {projection} {rest}"))
    else {
        return None;
    };
    Some(Query::Construct { template, dataset, pattern, base_iri })
}

fn template_variables(t: &TriplePattern, out: &mut Vec<Variable>) {
    let mut add = |v: &Variable| {
        if !out.contains(v) {
            out.push(v.clone());
        }
    };
    if let TermPattern::Variable(v) = &t.subject {
        add(v);
    }
    if let NamedNodePattern::Variable(v) = &t.predicate {
        add(v);
    }
    match &t.object {
        TermPattern::Variable(v) => add(v),
        TermPattern::Triple(inner) => template_variables(inner, out),
        _ => {}
    }
    if let TermPattern::Triple(inner) = &t.subject {
        template_variables(inner, out);
    }
}

/// The first `SELECT` of `text` with each expression's mentions of an
/// earlier expression's variable replaced by that expression.
fn reuse(text: &str) -> Option<String> {
    let toks = lex(text).ok()?;
    let chars: Vec<char> = text.chars().collect();
    let mut i = toks.iter().position(|t| is_word(t, "SELECT"))? + 1;
    while toks.get(i).is_some_and(|t| is_word(t, "DISTINCT") || is_word(t, "REDUCED")) {
        i += 1;
    }
    let mut earlier: Vec<(String, String)> = Vec::new();
    let mut edits = Vec::new();
    while let Some(t) = toks.get(i) {
        if t.kind == Kind::Var {
            i += 1;
            continue;
        }
        if !is_punct(t, "(") {
            break;
        }
        let end = closing(&toks, i, "(", ")")?;
        let as_at = (i + 1..end).rev().find(|&k| is_word(&toks[k], "AS"))?;
        let variable = toks.get(as_at + 1).filter(|t| t.kind == Kind::Var)?;
        // The expression as it is to be written: the earlier ones in it put in.
        let mut expression = String::new();
        let mut at = toks[i + 1].from;
        for tok in &toks[i + 1..as_at] {
            if tok.kind == Kind::Var
                && let Some((_, e)) = earlier.iter().find(|(v, _)| *v == tok.text[1..])
            {
                expression.extend(&chars[at..tok.from]);
                expression.push_str(&format!("({e})"));
                at = tok.to;
            }
        }
        expression.extend(&chars[at..toks[as_at].from]);
        let original: String = chars[toks[i + 1].from..toks[as_at].from].iter().collect();
        if expression != original {
            edits.push((toks[i + 1].from, toks[as_at].from, format!("{expression} ")));
        }
        earlier.push((variable.text[1..].to_owned(), expression.trim().to_owned()));
        i = end + 1;
    }
    (!edits.is_empty()).then(|| edit(&chars, &edits))
}

/// Refuses `query`, which `spargebra` read from `text`, where the grammar
/// does not take `text`.
pub(super) fn check(text: &str, query: &Query) -> Result<()> {
    if let Ok(toks) = lex(text) {
        let mut written: Option<String> = None;
        // The brackets open: an expression's, a group's, a triple term's.
        let mut open: Vec<&str> = Vec::new();
        for (i, t) in toks.iter().enumerate() {
            if t.kind == Kind::Iri {
                let inner = &t.text[1..t.text.len() - 1];
                let looks_like_variable =
                    inner.starts_with(['?', '$']) && inner[1..].starts_with(|c: char| c.is_alphanumeric() || c == '_');
                if looks_like_variable {
                    let written = written.get_or_insert_with(|| query.to_string());
                    if !written.contains(&format!("{inner}>")) {
                        return Err(Error::Query(format!(
                            "{} is an IRI, the longest token there, not a comparison (SPARQL 1.1 §19.8)",
                            t.text
                        )));
                    }
                }
                continue;
            }
            if t.kind != Kind::Punct {
                continue;
            }
            // A triple term in an expression (ExprTripleTerm) has an IRI or a variable for subject;
            // in a pattern it may have a triple term.
            let in_expression = open.iter().rev().find(|b| !matches!(**b, "<<(" | "<<")) == Some(&"(");
            if t.text == "<<(" && in_expression {
                let subject = toks.get(i + 1);
                let literal_or_triple = subject.is_some_and(|s| {
                    matches!(s.kind, Kind::Str | Kind::Num)
                        || is_word(s, "true")
                        || is_word(s, "false")
                        || is_punct(s, "<<(")
                        || is_punct(s, "<<")
                        || ((is_punct(s, "+") || is_punct(s, "-")) && toks.get(i + 2).is_some_and(|n| n.kind == Kind::Num))
                });
                if literal_or_triple {
                    return Err(Error::Query("a triple term in an expression has an IRI or a variable for subject".into()));
                }
            }
            match t.text.as_str() {
                "(" | "{" | "[" | "<<(" | "<<" | "{|" => open.push(t.text.as_str()),
                ")" | "}" | "]" | ")>>" | ">>" | "|}" => {
                    open.pop();
                }
                _ => {}
            }
        }
    }
    let mut nested = false;
    let mut query = query.clone();
    walk::patterns(walk::pattern_of(&mut query), &mut |p| {
        if let GraphPattern::Group { aggregates, .. } = p {
            let outputs: Vec<&Variable> = aggregates.iter().map(|(v, _)| v).collect();
            for (_, a) in aggregates.iter() {
                if let AggregateExpression::FunctionCall { expr, .. } = a {
                    walk::expression_variables(expr, &mut |v| nested |= outputs.contains(&v));
                }
            }
        }
    });
    if nested {
        return Err(Error::Query("an aggregate's argument may not hold an aggregate".into()));
    }
    Ok(())
}

/// Puts the template of a `CONSTRUCT` that `spargebra` read from `text` in
/// the order Jena's parser gives it (`ARQParser`'s `Object`, `Collection` and
/// `Annotation`). Jena writes each triple and then what its object's `[ ... ]`
/// or `( ... )` holds, then its annotations: a reifier's `rdf:reifies` triple
/// and that reifier's `{| ... |}`. `spargebra` writes a statement's nested
/// triples first and its own triples last, each after its reifiers.
///
/// The order is rebuilt from the triples alone. A blank node the parser made
/// (for `[ ]`, `( )` or a reifier, not one written `_:label`) that is the
/// object of a triple is held by that triple, and so are the triples it is
/// the subject of. A made reifier's `rdf:reifies` triple that comes just
/// before the triple it reifies is that triple's annotation, and holds the
/// triples of the reifier's `{| ... |}`. A reifier written as a term (`~ :r`)
/// is made for this: the query is read again with a fresh blank node label in
/// its place, the order worked out on that reading. The triples held by none
/// keep their order, each followed by what it holds, in order.
pub(super) fn template_order(parser: &SparqlParser, text: &str, query: &mut Query) {
    let Query::Construct { template, .. } = query else { return };
    if template.len() < 2 {
        return;
    }
    let Ok(toks) = lex(text) else { return };
    // Each reifier written as a term, given a label of its own.
    let mut fresh = String::from("bgreifier");
    while text.contains(&fresh) {
        fresh.push('x');
    }
    let mut edits = Vec::new();
    for (i, t) in toks.iter().enumerate() {
        if is_punct(t, "~")
            && let Some(r) = toks.get(i + 1).filter(|r| matches!(r.kind, Kind::Var | Kind::Iri | Kind::PName | Kind::BNode))
        {
            edits.push((r.from, r.to, format!("_:{fresh}{}", edits.len())));
        }
    }
    let order = if edits.is_empty() {
        jena_order(template, &labels(&toks))
    } else {
        let chars: Vec<char> = text.chars().collect();
        let relabelled = edit(&chars, &edits);
        match (parser.clone().parse_query(&relabelled), lex(&relabelled)) {
            (Ok(Query::Construct { template: probe, .. }), Ok(toks)) if probe.len() == template.len() => {
                // The labels given here count as made, not written.
                let written = labels(&toks).into_iter().filter(|b| !b.starts_with(&fresh)).collect();
                jena_order(&probe, &written)
            }
            _ => return,
        }
    };
    let mut slots: Vec<Option<TriplePattern>> = std::mem::take(template).into_iter().map(Some).collect();
    *template = order.into_iter().filter_map(|i| slots[i].take()).collect();
}

/// The blank node labels written in `toks`: every other blank node the parser made.
pub(super) fn labels(toks: &[Tok]) -> HashSet<&str> {
    toks.iter().filter(|t| t.kind == Kind::BNode).map(|t| &t.text[2..]).collect()
}

/// The order of [`template_order`] for the triples `template`, as their
/// indexes. `written` is the blank node [`labels`] of the query; the other
/// blank nodes are ones the parser made.
pub(super) fn jena_order(template: &[TriplePattern], written: &HashSet<&str>) -> Vec<usize> {
    fn blank(t: &TermPattern) -> Option<&str> {
        match t {
            TermPattern::BlankNode(b) => Some(b.as_str()),
            _ => None,
        }
    }
    let made = |t: &TermPattern| blank(t).is_some_and(|b| !written.contains(b));
    let reifies = |t: &TriplePattern| matches!(&t.predicate, NamedNodePattern::NamedNode(p) if p.as_str() == "http://www.w3.org/1999/02/22-rdf-syntax-ns#reifies");
    let n = template.len();
    let mut parent: Vec<Option<usize>> = vec![None; n];
    // A made blank node, by the triple whose object it is.
    let mut holder: HashMap<&str, usize> = HashMap::new();
    for (i, t) in template.iter().enumerate() {
        if made(&t.object) {
            holder.insert(blank(&t.object).unwrap_or_default(), i);
        }
    }
    for (i, t) in template.iter().enumerate() {
        if let Some(&h) = blank(&t.subject).and_then(|b| holder.get(b))
            && h != i
        {
            parent[i] = Some(h);
        }
    }
    // Annotations: a made reifier's reifies triple just before the triple it reifies.
    let mut reifier: HashMap<&str, usize> = HashMap::new();
    for (i, t) in template.iter().enumerate() {
        let TermPattern::Triple(reified) = &t.object else { continue };
        if parent[i].is_some() || !reifies(t) || !made(&t.subject) {
            continue;
        }
        let mut j = i + 1;
        while j < n && reifies(&template[j]) && template[j].object == t.object {
            j += 1;
        }
        if j < n && template[j] == **reified {
            parent[i] = Some(j);
            reifier.insert(blank(&t.subject).unwrap_or_default(), i);
        }
    }
    // The reifier's `{| ... |}`, which no object holds.
    for (i, t) in template.iter().enumerate() {
        if parent[i].is_none()
            && !reifies(t)
            && let Some(&r) = blank(&t.subject).and_then(|b| reifier.get(b))
        {
            parent[i] = Some(r);
        }
    }
    let mut children: Vec<Vec<usize>> = vec![Vec::new(); n];
    for (i, p) in parent.iter().enumerate() {
        if let Some(p) = p {
            children[*p].push(i);
        }
    }
    let mut order = Vec::with_capacity(n);
    let mut seen = vec![false; n];
    for root in (0..n).filter(|&i| parent[i].is_none()) {
        let mut stack = vec![root];
        while let Some(i) = stack.pop() {
            if !std::mem::replace(&mut seen[i], true) {
                order.push(i);
                stack.extend(children[i].iter().rev());
            }
        }
    }
    // What a cycle would leave out (none should form) keeps its place, at the end.
    order.extend((0..n).filter(|&i| !seen[i]));
    order
}
