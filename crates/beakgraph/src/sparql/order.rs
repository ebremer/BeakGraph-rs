//! A query's `ORDER BY` as Jena orders.
//!
//! Jena compares two solutions (`BindingComparator`) by each of the query's
//! order conditions, a condition's values by `NodeValue.compareAlways`: first
//! by the rank of their value spaces (`ValueSpace`: blank nodes, IRIs,
//! strings, language-tagged strings, numbers, booleans, date-times, dates,
//! times, durations, composite literals, triple terms; literals of a datatype
//! it does not know last), then by value within a space - a language-tagged
//! string by its tag, case aside, then its text - and where values are equal,
//! or not comparable, by their syntax (`NodeCmp.compareRDFTerms`). Where every
//! condition ties, it compares the whole solutions: each variable, in the
//! order of their names, by syntax (`compareBindingsSyntactic`). Its sort is
//! stable. `spareval` orders literals by value groups of its own (strings and
//! language-tagged strings by their text first, numbers among the first), and
//! leaves ties in the order its sort, not a stable one, leaves them.
//!
//! So the `ORDER BY` of a `SELECT`, under the projection and what follows it
//! (`DISTINCT` or `REDUCED`, `OFFSET`, `LIMIT`), is taken out of the query
//! ([`take`]): `spareval` evaluates the rest, projected to what the sort reads
//! too - each condition's value, bound by an `Extend` where it is no variable,
//! and the variables the solutions have - and [`Top::apply`] sorts the
//! solutions as Jena does, then projects them, drops duplicates and cuts the
//! slice. Each solution's keys are made once. Where every condition reads only
//! selected variables, Jena drops the duplicates before it sorts
//! (`TransformOrderByDistinctApplication`), so do we: then its solutions hold
//! the selected variables only, and break ties by them alone; and its
//! `REDUCED`, which drops a solution the same as the one just before
//! (`QueryIterReduced`), sees them in the order the pattern gave them. An aggregate's variable is named
//! for the order of names as Jena names it, `.1`, `.2`, ... in the order of
//! the aggregates (`spareval`'s are random). The solutions are sorted by
//! Java's sort itself ([`super::timsort`]), comparison for comparison: Jena's
//! comparator is no total order - dates, times and durations compare by
//! value where they can and by syntax where not ([`super::temporal`]) - and
//! where it is not, only the same comparisons give the same order. A
//! sub-SELECT's `ORDER BY` is sorted so too, the subquery evaluated on its
//! own (`BeakGraph::sorted_subqueries`). Sequences (SPARQL-array) come after
//! every other term, in the store's order of them (SPEC §7.6b).
//!
//! Where this is not Jena's order: composite literals by their syntax; and
//! where the comparator is no order, solutions that come to the sort in
//! another order than Jena's (from a join `spareval` makes another way).

use std::cmp::Ordering;
use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use oxrdf as ox;
use spareval::{QueryEvaluationError, QueryResults, QuerySolution, QuerySolutionIter};
use spargebra::Query;
use spargebra::algebra::{Expression, GraphPattern, OrderExpression};
use spargebra::term::Variable;

use super::numeric::Number;
use super::temporal::{Space, Temporal};
use crate::order::{CDT_LIST, CDT_MAP, number, utf16};

/// The prefix of the variables a condition's value is bound to: not
/// `array::INTERNAL`, whose variables a projection drops.
const VALUE: &str = "__bgorder";

const XSD: &str = "http://www.w3.org/2001/XMLSchema#";

// ValueSpace's comparison order.
const BLANK: i64 = 12;
const IRI: i64 = 13;
const STRING: i64 = 50;
const LANG: i64 = 55;
const NUMBER: i64 = 110;
const BOOLEAN: i64 = 120;
const DATE_TIME: i64 = 130;
const DATE: i64 = 131;
const TIME: i64 = 135;
const DURATION: i64 = 160;
const LIST: i64 = 300;
const MAP: i64 = 301;
const TRIPLE: i64 = 999;
const UNKNOWN: i64 = 6000;
/// RDF-array sequences: after every other term, among themselves in the
/// store's order (SPEC §7.6b), as SPARQL-array orders them.
const SEQUENCE: i64 = 6001;

/// The sort of a `SELECT`, and the modifiers after it, taken out of the query.
pub(super) struct Top {
    /// The variables the query selects.
    selected: Vec<Variable>,
    /// Each condition's variable, and whether it is descending.
    conditions: Vec<(Variable, bool)>,
    /// The variables compared when every condition ties, in the order of
    /// Jena's names for them.
    ties: Vec<Variable>,
    distinct: bool,
    reduced: bool,
    /// Whether duplicates go before the sort (see the module's documentation).
    early: bool,
    start: usize,
    length: Option<usize>,
}

/// Takes the top `ORDER BY` out of `query`, a `SELECT` whose pattern is
/// `[OFFSET/LIMIT] [DISTINCT|REDUCED] [projection] ORDER BY`; `None`, and
/// `query` as it was, for another.
pub(super) fn take(query: &mut Query) -> Option<Top> {
    let Query::Select { pattern, .. } = query else { return None };
    let mut p = &*pattern;
    if let GraphPattern::Slice { inner, .. } = p {
        p = inner;
    }
    if let GraphPattern::Distinct { inner } | GraphPattern::Reduced { inner } = p {
        p = inner;
    }
    if let GraphPattern::Project { inner, .. } = p {
        p = inner;
    }
    if !matches!(p, GraphPattern::OrderBy { .. }) {
        return None;
    }
    let whole = std::mem::replace(pattern, GraphPattern::Bgp { patterns: Vec::new() });
    let (start, length, p) = match whole {
        GraphPattern::Slice { inner, start, length } => (start, length, *inner),
        other => (0, None, other),
    };
    let (distinct, reduced, p) = match p {
        GraphPattern::Distinct { inner } => (true, false, *inner),
        GraphPattern::Reduced { inner } => (false, true, *inner),
        other => (false, false, other),
    };
    let (selected, p) = match p {
        GraphPattern::Project { inner, variables } => (Some(variables), *inner),
        other => (None, other),
    };
    let GraphPattern::OrderBy { inner, expression } = p else { unreachable!("the shape was checked") };
    let mut in_scope = Vec::new();
    inner.on_in_scope_variable(|v| {
        if !in_scope.contains(v) {
            in_scope.push(v.clone());
        }
    });
    let selected = selected.unwrap_or_else(|| in_scope.clone());
    let aggregates = aggregate_names(&inner);
    let early = (distinct || reduced)
        && expression.iter().all(|c| {
            let (OrderExpression::Asc(e) | OrderExpression::Desc(e)) = c;
            let mut read = true;
            super::walk::expression_variables(e, &mut |v| read &= selected.contains(v));
            read
        });
    let mut pattern_out = *inner;
    let mut conditions = Vec::new();
    for (i, condition) in expression.into_iter().enumerate() {
        let (e, descending) = match condition {
            OrderExpression::Asc(e) => (e, false),
            OrderExpression::Desc(e) => (e, true),
        };
        let variable = match e {
            Expression::Variable(v) => v,
            e => {
                let variable = Variable::new_unchecked(format!("{VALUE}{i}"));
                pattern_out = GraphPattern::Extend { inner: Box::new(pattern_out), variable: variable.clone(), expression: e };
                variable
            }
        };
        conditions.push((variable, descending));
    }
    // Where every condition ties, a variable that is one has one term.
    let mut ties: Vec<Variable> = (if early { &selected } else { &in_scope })
        .iter()
        .filter(|v| !v.as_str().starts_with(super::array::INTERNAL) && !conditions.iter().any(|(c, _)| c == *v))
        .cloned()
        .collect();
    let name = |v: &Variable| aggregates.get(v).cloned().unwrap_or_else(|| v.as_str().to_owned());
    ties.sort_by(|a, b| utf16::cmp(&name(a), &name(b)));
    let mut read: Vec<Variable> = selected.clone();
    for v in conditions.iter().map(|(v, _)| v).chain(&ties) {
        if !read.contains(v) {
            read.push(v.clone());
        }
    }
    *pattern = GraphPattern::Project { inner: Box::new(pattern_out), variables: read };
    Some(Top { selected, conditions, ties, distinct, reduced, early, start, length })
}

/// The variables a sub-SELECT `p` selects, if it is one with an `ORDER BY`:
/// `[OFFSET/LIMIT] [DISTINCT|REDUCED] projection ORDER BY`.
pub(super) fn sorted_select(p: &GraphPattern) -> Option<Vec<Variable>> {
    let mut p = p;
    if let GraphPattern::Slice { inner, .. } = p {
        p = inner;
    }
    if let GraphPattern::Distinct { inner } | GraphPattern::Reduced { inner } = p {
        p = inner;
    }
    match p {
        GraphPattern::Project { inner, variables } if matches!(**inner, GraphPattern::OrderBy { .. }) => Some(variables.clone()),
        _ => None,
    }
}

/// The sub-SELECT `select` ([`sorted_select`]) in the graph `name`: the
/// graph around what its `ORDER BY` sorts, which is the same.
pub(super) fn in_graph(select: &GraphPattern, name: spargebra::term::NamedNodePattern) -> GraphPattern {
    let mut select = select.clone();
    let mut p = &mut select;
    loop {
        match p {
            GraphPattern::Slice { inner, .. }
            | GraphPattern::Distinct { inner }
            | GraphPattern::Reduced { inner }
            | GraphPattern::Project { inner, .. } => p = inner,
            GraphPattern::OrderBy { inner, .. } => {
                let sorted = std::mem::take(&mut **inner);
                **inner = GraphPattern::Graph { name, inner: Box::new(sorted) };
                return select;
            }
            _ => unreachable!("a sorted sub-SELECT"),
        }
    }
}

/// The aggregates' variables of the grouping `p` ends in, by the names Jena
/// gives them.
fn aggregate_names(p: &GraphPattern) -> HashMap<Variable, String> {
    match p {
        GraphPattern::Group { aggregates, .. } => {
            aggregates.iter().enumerate().map(|(i, (v, _))| (v.clone(), format!(".{}", i + 1))).collect()
        }
        GraphPattern::Extend { inner, .. } | GraphPattern::Filter { inner, .. } => aggregate_names(inner),
        _ => HashMap::new(),
    }
}

/// A solution as [`Top::apply`] sorts it.
struct Row {
    keys: Vec<Option<Key>>,
    ties: Vec<Option<String>>,
    values: Vec<Option<ox::Term>>,
}

impl Top {
    /// The solutions of the query [`take`] made, sorted, projected, without
    /// duplicates where asked, and cut.
    pub(super) fn apply(self, results: QueryResults<'_>) -> Result<QueryResults<'_>, QueryEvaluationError> {
        let QueryResults::Solutions(solutions) = results else { return Ok(results) };
        let read: Vec<Variable> = solutions.variables().to_vec();
        let at = |v: &Variable| read.iter().position(|w| w == v);
        let conditions: Vec<(Option<usize>, bool)> = self.conditions.iter().map(|(v, descending)| (at(v), *descending)).collect();
        let ties: Vec<Option<usize>> = self.ties.iter().map(at).collect();
        let selected: Vec<Option<usize>> = self.selected.iter().map(at).collect();
        let mut rows = Vec::new();
        let mut seen = HashSet::new();
        for solution in solutions {
            let solution = solution?;
            let value = |i: &Option<usize>| i.and_then(|i| solution.values().get(i).cloned().flatten());
            let values: Vec<Option<ox::Term>> = selected.iter().map(value).collect();
            if self.early {
                let fresh =
                    if self.distinct { seen.insert(values.clone()) } else { rows.last().is_none_or(|last: &Row| last.values != values) };
                if !fresh {
                    continue;
                }
            }
            rows.push(Row {
                keys: conditions.iter().map(|(i, _)| value(i).as_ref().map(Key::of)).collect(),
                ties: ties.iter().map(|i| value(i).as_ref().map(syntax)).collect(),
                values,
            });
        }
        // Java's sort (Arrays.sort, as SortedDataBag calls it), comparison for
        // comparison: Jena's comparator is no total order.
        let mut order: Vec<usize> = (0..rows.len()).collect();
        let sorted = super::timsort::sort(&mut order, &mut |&i: &usize, &j: &usize| {
            let (a, b) = (&rows[i], &rows[j]);
            for (k, (_, descending)) in conditions.iter().enumerate() {
                let order = match (&a.keys[k], &b.keys[k]) {
                    (None, None) => Ordering::Equal,
                    (None, Some(_)) => Ordering::Less,
                    (Some(_), None) => Ordering::Greater,
                    (Some(x), Some(y)) => x.compare(y),
                };
                let order = if *descending { order.reverse() } else { order };
                if order != Ordering::Equal {
                    return order;
                }
            }
            a.ties.cmp(&b.ties)
        });
        if sorted.is_err() {
            return Err(QueryEvaluationError::Service("Comparison method violates its general contract!".into()));
        }
        let mut rows: Vec<Option<Row>> = rows.into_iter().map(Some).collect();
        let mut values: Vec<Vec<Option<ox::Term>>> = order.into_iter().map(|i| rows[i].take().expect("each row once").values).collect();
        if !self.early {
            if self.distinct {
                let mut seen = HashSet::new();
                values.retain(|v| seen.insert(v.clone()));
            } else if self.reduced {
                values.dedup();
            }
        }
        let variables: Arc<[Variable]> = self.selected.into();
        let names = Arc::clone(&variables);
        let cut = values.into_iter().skip(self.start).take(self.length.unwrap_or(usize::MAX));
        Ok(QueryResults::Solutions(QuerySolutionIter::new(variables, cut.map(move |v| Ok(QuerySolution::from((Arc::clone(&names), v)))))))
    }
}

/// A condition's value as Jena compares it.
pub(super) struct Key {
    rank: i64,
    value: Value,
    /// Its syntax (`NodeCmp.compareRDFTerms`), which also tells one term from another.
    syntax: String,
}

/// The value within a space.
pub(super) enum Value {
    /// None that is compared (Jena's order is the syntax's).
    None,
    Number(Number),
    Boolean(bool),
    Temporal(Box<Temporal>),
    /// Compared as text: a string, an IRI, a blank node's label, a
    /// language-tagged string's tag (case aside), text and tag.
    Text(String),
    Triple(Box<[Key; 3]>),
    Sequence(crate::Term),
}

impl Key {
    pub(super) fn of(t: &ox::Term) -> Key {
        let rank = rank(t);
        let value = match t {
            ox::Term::BlankNode(b) => Value::Text(units(b.as_str())),
            ox::Term::NamedNode(n) => Value::Text(units(n.as_str())),
            ox::Term::Triple(triple) => Value::Triple(Box::new([
                Key::of(&triple.subject.clone().into()),
                Key::of(&triple.predicate.clone().into()),
                Key::of(&triple.object),
            ])),
            ox::Term::Literal(l) if rank == SEQUENCE => {
                super::seq::sequence_of(&ox::Term::Literal(l.clone())).map_or(Value::None, Value::Sequence)
            }
            ox::Term::Literal(l) => match rank {
                STRING => Value::Text(units(l.value())),
                LANG => {
                    let language = l.language().unwrap_or_default();
                    Value::Text(format!("{}\0{}\0{}", units(&language.to_lowercase()), units(l.value()), units(language)))
                }
                NUMBER => Number::of(t).map_or(Value::None, Value::Number),
                BOOLEAN => number::parse_boolean(l.value()).map_or(Value::None, Value::Boolean),
                DATE_TIME | DATE | TIME | DURATION => Temporal::of(t).map_or(Value::None, |v| Value::Temporal(Box::new(v))),
                _ => Value::None,
            },
        };
        Key { rank, value, syntax: syntax(t) }
    }

    /// `NVCompare.compareWithOrdering`.
    pub(super) fn compare(&self, other: &Key) -> Ordering {
        if self.syntax == other.syntax {
            return Ordering::Equal;
        }
        let by_rank = self.rank.cmp(&other.rank);
        if by_rank != Ordering::Equal {
            return by_rank;
        }
        let by_value = match (&self.value, &other.value) {
            (Value::Number(a), Value::Number(b)) => Some(a.compare(b)),
            (Value::Boolean(a), Value::Boolean(b)) => Some(a.cmp(b)),
            (Value::Temporal(a), Value::Temporal(b)) => a.compare(b),
            (Value::Text(a), Value::Text(b)) => Some(a.cmp(b)),
            (Value::Sequence(a), Value::Sequence(b)) => Some(crate::order::compare(a, b)),
            (Value::Triple(a), Value::Triple(b)) => {
                Some(a.iter().zip(b.iter()).map(|(x, y)| x.compare(y)).find(|o| *o != Ordering::Equal).unwrap_or(Ordering::Equal))
            }
            _ => None,
        };
        match by_value {
            Some(o @ (Ordering::Less | Ordering::Greater)) => o,
            _ => self.syntax.cmp(&other.syntax),
        }
    }
}

/// `ValueSpace.valueSpace`'s rank of `t`'s space. A literal not in its
/// datatype's lexical space is of no space Jena knows.
fn rank(t: &ox::Term) -> i64 {
    let l = match t {
        ox::Term::BlankNode(_) => return BLANK,
        ox::Term::NamedNode(_) => return IRI,
        ox::Term::Triple(_) => return TRIPLE,
        ox::Term::Literal(l) => l,
    };
    if l.language().is_some() {
        return LANG;
    }
    let datatype = l.datatype().as_str();
    let lexical = l.value();
    let Some(local) = datatype.strip_prefix(XSD) else {
        return match datatype {
            CDT_LIST => LIST,
            CDT_MAP => MAP,
            super::seq::SEQUENCE => SEQUENCE,
            _ => UNKNOWN,
        };
    };
    let valid = match local {
        "string" => return STRING,
        "decimal" => number::parse_decimal(lexical).is_some(),
        "float" => number::parse_float(lexical).is_some(),
        "double" => number::parse_double(lexical).is_some(),
        "boolean" => return if number::parse_boolean(lexical).is_some() { BOOLEAN } else { UNKNOWN },
        // The gregorian types are date-times to Jena, as Jena reads them.
        "gYear" | "gYearMonth" | "gMonth" | "gMonthDay" | "gDay" | "dateTime" | "dateTimeStamp" | "date" | "time" | "duration"
        | "dayTimeDuration" | "yearMonthDuration" => {
            return match Temporal::of(t) {
                Some(Temporal::Calendar { space: Space::DateTime, .. }) => DATE_TIME,
                Some(Temporal::Calendar { space: Space::Date, .. }) => DATE,
                Some(Temporal::Calendar { space: Space::Time, .. }) => TIME,
                Some(Temporal::Duration(_)) => DURATION,
                None => UNKNOWN,
            };
        }
        integer => number::parse_integer_of(integer, lexical).is_some(),
    };
    if valid { NUMBER } else { UNKNOWN }
}

/// `NodeCmp.compareRDFTerms` as a string: blank nodes, IRIs, literals, triple
/// terms; among literals simple strings, then language-tagged ones by tag
/// (case aside), text and tag, then the rest by text and datatype.
fn syntax(t: &ox::Term) -> String {
    let mut key = String::new();
    syntax_key(t, &mut key);
    key
}

fn syntax_key(t: &ox::Term, key: &mut String) {
    match t {
        ox::Term::BlankNode(b) => {
            key.push('1');
            key.push_str(&units(b.as_str()));
        }
        ox::Term::NamedNode(n) => {
            key.push('2');
            key.push_str(&units(n.as_str()));
        }
        ox::Term::Literal(l) => {
            key.push('3');
            if let Some(language) = l.language() {
                key.push('1');
                key.push_str(&units(&language.to_lowercase()));
                key.push('\0');
                key.push_str(&units(l.value()));
                key.push('\0');
                key.push_str(&units(language));
            } else if l.datatype().as_str() == "http://www.w3.org/2001/XMLSchema#string" {
                key.push('0');
                key.push_str(&units(l.value()));
            } else {
                key.push('2');
                key.push_str(&units(l.value()));
                key.push('\0');
                key.push_str(&units(l.datatype().as_str()));
            }
        }
        ox::Term::Triple(triple) => {
            key.push('4');
            syntax_key(&triple.subject.clone().into(), key);
            key.push('\u{1}');
            syntax_key(&triple.predicate.clone().into(), key);
            key.push('\u{1}');
            syntax_key(&triple.object, key);
        }
    }
}

/// `s` as characters that compare by code point as `s` does by UTF-16 unit
/// (Java's `String.compareTo`): a unit below the surrogates as itself, a
/// surrogate or a unit above them past the basic plane, in order.
fn units(s: &str) -> String {
    if s.is_ascii() {
        return s.to_owned();
    }
    s.encode_utf16()
        .map(|u| {
            let c = if u < 0xD800 { u32::from(u) } else { 0x1_0000 + u32::from(u - 0xD800) };
            char::from_u32(c).expect("below U+10000 + 0x2800 is a scalar value")
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lit(v: &str, dt: &str) -> ox::Term {
        ox::Literal::new_typed_literal(v, ox::NamedNode::new_unchecked(format!("{XSD}{dt}"))).into()
    }

    #[test]
    fn spaces_rank_as_jenas() {
        let lang: ox::Term = ox::Literal::new_language_tagged_literal_unchecked("a", "en").into();
        let ranks: Vec<i64> = [
            ox::Term::from(ox::BlankNode::default()),
            ox::NamedNode::new_unchecked("http://x").into(),
            ox::Literal::new_simple_literal("a").into(),
            lang,
            lit("1", "int"),
            lit("0.1234567890123456789012", "decimal"),
            lit("true", "boolean"),
            lit("2020-01-01T00:00:00", "dateTime"),
            lit("2020", "gYear"),
            lit("2020-01-01", "date"),
            lit("P1D", "duration"),
            lit("abc", "integer"),
        ]
        .iter()
        .map(rank)
        .collect();
        assert_eq!(ranks, vec![BLANK, IRI, STRING, LANG, NUMBER, NUMBER, BOOLEAN, DATE_TIME, DATE_TIME, DATE, DURATION, UNKNOWN]);
    }

    #[test]
    fn values_compare_as_jenas() {
        let c = |a: &ox::Term, b: &ox::Term| Key::of(a).compare(&Key::of(b));
        // Equal values by their text: "01" before "1" before "1.0".
        assert_eq!(c(&lit("01", "integer"), &lit("1", "integer")), Ordering::Less);
        assert_eq!(c(&lit("1", "integer"), &lit("1.0", "decimal")), Ordering::Less);
        assert_eq!(c(&lit("2", "integer"), &lit("10", "integer")), Ordering::Less);
        // A language tag first, case aside.
        let tagged = |v: &str, t: &str| ox::Term::from(ox::Literal::new_language_tagged_literal_unchecked(v, t));
        assert_eq!(c(&tagged("z", "de"), &tagged("a", "en")), Ordering::Less);
        // A string before a language-tagged one, before a number.
        assert_eq!(c(&ox::Literal::new_simple_literal("z").into(), &tagged("a", "aa")), Ordering::Less);
        assert_eq!(c(&tagged("a", "aa"), &lit("0", "integer")), Ordering::Less);
        // U+FF5E is above U+1F600 by character, below by UTF-16 unit.
        let s = |v: &str| ox::Term::from(ox::Literal::new_simple_literal(v));
        assert_eq!(c(&s("\u{FF5E}"), &s("\u{1F600}")), Ordering::Greater);
        // NaN after everything, -0 before 0.
        assert_eq!(c(&lit("NaN", "double"), &lit("INF", "double")), Ordering::Greater);
        assert_eq!(c(&lit("-0.0", "double"), &lit("0.0", "double")), Ordering::Less);
    }
}
