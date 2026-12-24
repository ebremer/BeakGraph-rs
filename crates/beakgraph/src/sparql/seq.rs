//! RDF-array sequences in SPARQL (SPARQL-array; the reference's `RDFARRY.md`
//! §1 item 7-9, §3.7): sequence patterns matched on ids, `UNNEST`, and the
//! sequence functions.
//!
//! `spareval` has no sequence term, so a sequence travels through it in
//! three forms:
//!
//! - as an internal node: a stored sequence is its object id, as any term is,
//!   and one the store does not hold is [`Node::Seq`], its elements' nodes -
//!   so that equal sequences are equal nodes, which joins, `DISTINCT` and
//!   `GROUP BY` compare;
//! - in an expression: a literal of the datatype [`VALUE`] whose lexical form
//!   is a handle, `#` and the id for a stored sequence, `$` and the spelling
//!   for another, after a first character no other literal starts with, so
//!   that sequences order after every other literal and stored ones in the
//!   order of their ids, which is the order of SPARQL-array (SPEC §7.6b). The
//!   functions read a handle's elements from the query's [`Values`];
//! - in results: a literal of the datatype [`SEQUENCE`] whose lexical form is
//!   the sequence in N-Triples-array syntax, which [`sequence_of`] reads back
//!   and the results writers write as sequences.
//!
//! A triple term may have a sequence as its object: in the third form in a node
//! and in results, so that equal triple terms are equal nodes, in the second
//! in an expression, so that `OBJECT` gives the functions what they read.
//!
//! A sequence pattern is a match on ids against the stored sequences, as the
//! reference's `SequenceMatcher` makes it (rdf-undef §3): a constant element
//! matches the same term, `undef` only a slot; a variable at a slot stays
//! unbound, and one bound before in the pattern is compatible with a slot; a
//! gap takes every run of elements, a row a placement, but the last gap's
//! run is what the elements after it leave; a named gap binds its run as a
//! sequence. The dataset answers a reserved predicate with the matches, each a
//! tuple [`Node::Tuple`] of the pattern's variables' values, which the
//! function [`GET`] hands out one by one.

use std::collections::HashMap;
use std::rc::Rc;
use std::sync::{Arc, Mutex};

use oxrdf as ox;
use spareval::{ExpressionTerm, QueryEvaluator};

use super::{Dataset, Node, node_of, stored};
use crate::dict::IdSpace;
use crate::interop::Mode;
use crate::term::Term;
use crate::{Error, Result};

/// The datatype of a sequence written out in results: its N-Triples-array spelling.
pub const SEQUENCE: &str = "urn:x-beakgraph:sequence";
/// The datatype of a sequence in an expression: a handle.
pub(super) const VALUE: &str = "urn:x-beakgraph:sequence-value";
/// The datatype of a match in an expression: which of its values are bound.
const TUPLE: &str = "urn:x-beakgraph:match";
/// The namespace of the markers and reserved predicates a translated query holds.
pub(super) const NS: &str = "urn:x-beakgraph:seq#";
/// An empty slot, as an argument of [`MAKE`].
pub(super) const UNDEF: &str = "urn:x-beakgraph:seq#undef";
/// A slice's missing end.
pub(super) const OPEN: &str = "urn:x-beakgraph:seq#open";
/// The reserved predicate of pattern `k`'s matches: `MATCH` and `k`.
pub(super) const MATCH: &str = "urn:x-beakgraph:seq#match/";
/// The reserved predicate of `UNNEST`'s members.
pub(super) const UNNEST: &str = "urn:x-beakgraph:seq#unnest";
/// The value `i` of the match last given to an expression: `PART` and `i`.
const PART: &str = "urn:x-beakgraph:seq#part/";

/// The namespace of the sequence functions.
pub(super) const FUNCTIONS: &str = "urn:x-beakgraph:fn#";
/// `SEQ(e, ...)`.
pub(super) const MAKE: &str = "urn:x-beakgraph:fn#seq";
/// `SEQLEN(s)`.
pub(super) const LEN: &str = "urn:x-beakgraph:fn#seqlen";
/// `isSEQ(x)`.
pub(super) const IS: &str = "urn:x-beakgraph:fn#isseq";
/// `s[i]`.
pub(super) const AT: &str = "urn:x-beakgraph:fn#at";
/// `s[m...n]`.
pub(super) const SLICE: &str = "urn:x-beakgraph:fn#slice";
/// `x IN s`.
pub(super) const IN: &str = "urn:x-beakgraph:fn#in";
/// Whether either of two values is a sequence, or a triple term with one in it.
pub(super) const EITHER: &str = "urn:x-beakgraph:fn#either";
/// `=` where a sequence is compared.
pub(super) const EQ: &str = "urn:x-beakgraph:fn#eq";
/// `sameTerm` where a sequence is compared.
pub(super) const SAME: &str = "urn:x-beakgraph:fn#same";
/// `isLITERAL` where its argument may be a sequence, which no literal is.
pub(super) const LITERAL: &str = "urn:x-beakgraph:fn#literal";
/// Its argument, but an error for a sequence: what `LANG` reads.
pub(super) const TERM: &str = "urn:x-beakgraph:fn#term";
/// Value `i` of a match.
pub(super) const GET: &str = "urn:x-beakgraph:fn#get";

/// The elements of a sequence as expressions see them: terms, a nested
/// sequence, or one in a triple term, as its handle, `None` an empty slot.
pub(super) type Elements = Arc<Vec<Option<ox::Term>>>;

/// What the sequence functions of one query share with its dataset: each
/// handle's elements.
#[derive(Default)]
pub(super) struct Values {
    elements: HashMap<String, Elements>,
}

/// The values of one query, shared by its functions and its dataset.
pub(super) type Shared = Arc<Mutex<Values>>;

/// The first character of a handle: no other literal's lexical form starts
/// with it, so a sequence orders after them.
const FIRST: char = '\u{10FFFF}';

/// The handle of the stored sequence with object id `id`.
pub(super) fn stored_handle(id: u64) -> String {
    format!("{FIRST}#{id:020}")
}

/// A literal holding `handle`.
fn handle_literal(handle: String) -> ox::Term {
    ox::Literal::new_typed_literal(handle, ox::NamedNode::new_unchecked(VALUE)).into()
}

/// The handle `term` is, if it is one.
pub(super) fn handle_of(term: &ox::Term) -> Option<&str> {
    match term {
        ox::Term::Literal(l) if l.datatype().as_str() == VALUE => Some(l.value()),
        _ => None,
    }
}

impl Values {
    /// Records the elements of a handle.
    pub(super) fn put(&mut self, handle: String, elements: Vec<Option<ox::Term>>) -> ox::Term {
        self.elements.entry(handle.clone()).or_insert_with(|| Arc::new(elements));
        handle_literal(handle)
    }

    /// The handle of a sequence a function made: its spelling, so equal ones are one handle.
    fn make(&mut self, elements: Vec<Option<ox::Term>>) -> ox::Term {
        let mut spelled = String::new();
        spell_elements(&elements, &mut spelled, &|t| {
            if matches!(t, ox::Term::Triple(_)) && has_handle(t) {
                let mut s = String::new();
                spell(&self.term(t), &mut s);
                return Some(s);
            }
            self.elements.get(handle_of(t)?).map(|e| {
                let mut s = String::new();
                spell_elements(e, &mut s, &|_| None);
                s
            })
        });
        let handle = format!("{FIRST}${spelled}");
        self.put(handle, elements)
    }

    /// Whether `handle` is known.
    pub(super) fn has(&self, handle: &str) -> bool {
        self.elements.contains_key(handle)
    }

    /// The elements of `term`, if it is a sequence's handle.
    pub(super) fn get(&self, term: &ox::Term) -> Option<Elements> {
        self.elements.get(handle_of(term)?).cloned()
    }

    /// The term `value` stands for in an expression: a handle's sequence, in a
    /// triple term too.
    pub(super) fn term(&self, value: &ox::Term) -> Term {
        match value {
            ox::Term::Triple(t) => triple_with(t, self.term(&t.object)),
            _ => match self.get(value) {
                Some(elements) => Term::Sequence(elements.iter().map(|e| e.as_ref().map(|e| self.term(e))).collect()),
                None => term_of(value),
            },
        }
    }

    /// `term`, as a node or a result has it, as an expression has it: a
    /// sequence's handle, in a triple term too.
    pub(super) fn value(&mut self, term: ox::Term) -> ox::Term {
        match term {
            ox::Term::Triple(mut t) => {
                t.object = self.value(t.object);
                t.into()
            }
            term => match sequence_of(&term) {
                Some(Term::Sequence(elements)) => self.handle(elements),
                _ => term,
            },
        }
    }

    /// The handle of a sequence of `elements`.
    fn handle(&mut self, elements: Vec<Option<Term>>) -> ox::Term {
        let elements = elements
            .into_iter()
            .map(|e| {
                e.map(|e| match e {
                    Term::Sequence(inner) => self.handle(inner),
                    e => {
                        let e = spelled(&e).unwrap_or_else(|_| ox::Literal::new_simple_literal(e.to_string()).into());
                        self.value(e)
                    }
                })
            })
            .collect();
        self.make(elements)
    }
}

/// The triple term `t` with `object` in its object's place.
fn triple_with(t: &ox::Triple, object: Term) -> Term {
    Term::triple(Term::from_oxrdf(&t.subject.clone().into()), Term::iri(t.predicate.as_str()), object)
}

/// Writes `elements` in N-Triples-array syntax, a nested handle as `nested` spells it.
fn spell_elements(elements: &[Option<ox::Term>], out: &mut String, nested: &dyn Fn(&ox::Term) -> Option<String>) {
    out.push('(');
    for (i, e) in elements.iter().enumerate() {
        if i > 0 {
            out.push(' ');
        }
        match e {
            None => out.push_str("undef"),
            Some(t) => match nested(t) {
                Some(s) => out.push_str(&s),
                None => out.push_str(&t.to_string()),
            },
        }
    }
    out.push(')');
}

/// `term` in N-Triples-array syntax: blank node labels as they are, so that
/// a node inside a sequence is the one outside it.
pub(super) fn spell(term: &Term, out: &mut String) {
    use std::fmt::Write as _;
    match term {
        Term::Iri(i) => {
            out.push('<');
            let _ = crate::term::write_iri(out, i);
            out.push('>');
        }
        Term::Blank(label) => {
            out.push_str("_:");
            out.push_str(label);
        }
        Term::Literal(l) => {
            let _ = crate::term::write_quoted(out, l.lexical());
            match l.language() {
                Some(lang) => {
                    let _ = write!(out, "@{lang}");
                    if let Some(d) = l.direction() {
                        let _ = write!(out, "--{}", d.as_str());
                    }
                }
                None if l.datatype() != crate::term::XSD_STRING => {
                    out.push_str("^^<");
                    let _ = crate::term::write_iri(out, l.datatype());
                    out.push('>');
                }
                None => {}
            }
        }
        Term::Triple(t) => {
            out.push_str("<<( ");
            spell(&t.subject, out);
            out.push(' ');
            spell(&t.predicate, out);
            out.push(' ');
            spell(&t.object, out);
            out.push_str(" )>>");
        }
        Term::Sequence(elements) => {
            out.push('(');
            for (i, e) in elements.iter().enumerate() {
                if i > 0 {
                    out.push(' ');
                }
                match e {
                    Some(t) => spell(t, out),
                    None => out.push_str("undef"),
                }
            }
            out.push(')');
        }
    }
}

/// The literal a sequence is written as in results.
fn spelled_literal(term: &Term) -> ox::Term {
    let mut s = String::new();
    spell(term, &mut s);
    ox::Literal::new_typed_literal(s, ox::NamedNode::new_unchecked(SEQUENCE)).into()
}

/// `term` as results have it: a sequence, or one a triple term holds, spelled out.
pub(super) fn spelled(term: &Term) -> Result<ox::Term> {
    Ok(match term {
        Term::Sequence(_) => spelled_literal(term),
        Term::Triple(t) if holds_sequence(&t.object) => {
            // With an IRI in its object's place first, which a sequence cannot be in.
            let ends = Term::triple(t.subject.clone(), t.predicate.clone(), t.predicate.clone());
            let ox::Term::Triple(mut triple) = ends.to_oxrdf_with(Mode::AsJena)? else { unreachable!("a triple term") };
            triple.object = spelled(&t.object)?;
            triple.into()
        }
        _ => term.to_oxrdf_with(Mode::AsJena)?,
    })
}

/// Whether `term` is a sequence, or a triple term whose object is one, however deep.
fn holds_sequence(term: &Term) -> bool {
    match term {
        Term::Sequence(_) => true,
        Term::Triple(t) => holds_sequence(&t.object),
        _ => false,
    }
}

/// Whether `value`, an expression's, is a sequence's handle, or a triple term with one in it.
pub(super) fn has_handle(value: &ox::Term) -> bool {
    match value {
        ox::Term::Triple(t) => has_handle(&t.object),
        value => handle_of(value).is_some(),
    }
}

/// The term `term` stands for in query results: a sequence's spelling read
/// back, in a triple term too.
pub(crate) fn term_of(term: &ox::Term) -> Term {
    match term {
        ox::Term::Triple(t) => triple_with(t, term_of(&t.object)),
        _ => sequence_of(term).unwrap_or_else(|| Term::from_oxrdf(term)),
    }
}

/// The sequence `term` stands for in query results: a literal of the datatype
/// [`SEQUENCE`], read back from its spelling. `None` for every other term; a
/// triple term's object may be one.
pub fn sequence_of(term: &ox::Term) -> Option<Term> {
    match term {
        ox::Term::Literal(l) if l.datatype().as_str() == SEQUENCE => parse_spelling(l.value()),
        _ => None,
    }
}

/// A term in N-Triples-array syntax, read by the N-Triples parser.
fn parse_spelling(text: &str) -> Option<Term> {
    let line = format!("<urn:x-beakgraph:s> <urn:x-beakgraph:p> {text} .");
    crate::rdf::ntriples::parse_line(&line, true).ok().flatten().map(|st| st.object)
}

// ---------------------------------------------------------------------------
// The functions

fn integer(term: &ox::Term) -> Option<i64> {
    match ExpressionTerm::from(term.clone()) {
        ExpressionTerm::IntegerLiteral(i) => Some(i64::from(i)),
        ExpressionTerm::DecimalLiteral(d) => {
            let s = d.to_string();
            if s.contains('.') { None } else { s.parse().ok() }
        }
        ExpressionTerm::DoubleLiteral(d) => {
            let v = f64::from(d);
            (v.fract() == 0.0).then_some(v as i64)
        }
        ExpressionTerm::FloatLiteral(f) => {
            let v = f32::from(f);
            (v.fract() == 0.0).then_some(v as i64)
        }
        _ => None,
    }
}

fn boolean(b: bool) -> ox::Term {
    ox::Literal::from(b).into()
}

/// SPARQL's `=` of two terms neither of which is a sequence: `None` for an error.
fn leaf_equal(a: &ox::Term, b: &ox::Term) -> Option<bool> {
    if a == b {
        return Some(true);
    }
    let (ea, eb) = (ExpressionTerm::from(a.clone()), ExpressionTerm::from(b.clone()));
    use ExpressionTerm as E;
    let decimal = |e: &E| match e {
        E::IntegerLiteral(i) => Some(i.to_string()),
        E::DecimalLiteral(d) => Some(d.to_string()),
        _ => None,
    };
    let double = |e: &E| match e {
        E::IntegerLiteral(i) => i.to_string().parse::<f64>().ok(),
        E::DecimalLiteral(d) => d.to_string().parse::<f64>().ok(),
        E::FloatLiteral(f) => Some(f64::from(f32::from(*f))),
        E::DoubleLiteral(d) => Some(f64::from(*d)),
        _ => None,
    };
    if let (Some(x), Some(y)) = (decimal(&ea), decimal(&eb)) {
        return Some(normal_decimal(&x) == normal_decimal(&y));
    }
    if let (Some(x), Some(y)) = (double(&ea), double(&eb)) {
        return Some(x == y);
    }
    match (&ea, &eb) {
        (E::OtherTypedLiteral { .. }, E::OtherTypedLiteral { .. }) => None,
        (E::OtherTypedLiteral { .. }, _) | (_, E::OtherTypedLiteral { .. }) if is_literal(a) && is_literal(b) => None,
        _ => Some(ea == eb),
    }
}

fn is_literal(t: &ox::Term) -> bool {
    matches!(t, ox::Term::Literal(_))
}

/// A decimal's text without a sign of zero or trailing zeros, to compare values.
fn normal_decimal(s: &str) -> String {
    let (negative, digits) = match s.strip_prefix('-') {
        Some(d) => (true, d),
        None => (false, s.strip_prefix('+').unwrap_or(s)),
    };
    let (whole, fraction) = digits.split_once('.').unwrap_or((digits, ""));
    let (whole, fraction) = (whole.trim_start_matches('0'), fraction.trim_end_matches('0'));
    let zero = whole.is_empty() && fraction.is_empty();
    format!("{}{whole}.{fraction}", if negative && !zero { "-" } else { "" })
}

/// `=` of two values, a sequence equal to another when their elements are,
/// pairwise, a slot only to a slot (rdf-undef §3); `None` for an error. Within
/// a triple term a sequence is equal to the same term only, as Jena has it.
fn equal(values: &Values, a: &ox::Term, b: &ox::Term) -> Option<bool> {
    if let (ox::Term::Triple(x), ox::Term::Triple(y)) = (a, b) {
        let sequence = handle_of(&x.object).is_some() || handle_of(&y.object).is_some();
        return if x.subject != y.subject || x.predicate != y.predicate {
            Some(false)
        } else if sequence {
            Some(same(values, &x.object, &y.object))
        } else {
            equal(values, &x.object, &y.object)
        };
    }
    match (values.get(a), values.get(b)) {
        (Some(x), Some(y)) => {
            if x.len() != y.len() {
                return Some(false);
            }
            let mut error = false;
            for (p, q) in x.iter().zip(y.iter()) {
                match (p, q) {
                    (None, None) => {}
                    (Some(p), Some(q)) => match equal(values, p, q) {
                        Some(true) => {}
                        Some(false) => return Some(false),
                        None => error = true,
                    },
                    _ => return Some(false),
                }
            }
            if error { None } else { Some(true) }
        }
        (Some(_), None) | (None, Some(_)) => Some(false),
        (None, None) => leaf_equal(a, b),
    }
}

/// `sameTerm` of two values: a sequence the same term as another when its
/// elements are, pairwise.
fn same(values: &Values, a: &ox::Term, b: &ox::Term) -> bool {
    if let (ox::Term::Triple(x), ox::Term::Triple(y)) = (a, b) {
        return x.subject == y.subject && x.predicate == y.predicate && same(values, &x.object, &y.object);
    }
    match (values.get(a), values.get(b)) {
        (Some(x), Some(y)) => {
            x.len() == y.len()
                && x.iter().zip(y.iter()).all(|(p, q)| match (p, q) {
                    (None, None) => true,
                    (Some(p), Some(q)) => same(values, p, q),
                    _ => false,
                })
        }
        (None, None) => a == b,
        _ => false,
    }
}

/// `evaluator` with the sequence functions, over `shared`.
pub(super) fn with_functions(evaluator: QueryEvaluator, shared: &Shared, kept: &super::stored::Kept) -> QueryEvaluator {
    let function = |name: &str| ox::NamedNode::new_unchecked(name);
    let s = Arc::clone(shared);
    let (keeper, kept) = (kept.clone(), kept.clone());
    let evaluator = evaluator.with_custom_function(function(MAKE), move |args| {
        // A variable's term comes kept (stored::KEEP), as it is stored.
        let elements = args.iter().map(|a| (!matches!(a, ox::Term::NamedNode(n) if n.as_str() == UNDEF)).then(|| kept.given(a))).collect();
        Some(s.lock().ok()?.make(elements))
    });
    let s = Arc::clone(shared);
    let evaluator = evaluator.with_custom_function(function(LEN), move |args| {
        let [seq] = args else { return None };
        Some(ox::Literal::from(s.lock().ok()?.get(seq)?.len() as i64).into())
    });
    let s = Arc::clone(shared);
    let evaluator = evaluator.with_custom_function(function(IS), move |args| {
        let [x] = args else { return None };
        Some(boolean(s.lock().ok()?.get(x).is_some()))
    });
    let s = Arc::clone(shared);
    let evaluator = evaluator.with_custom_function(function(AT), move |args| {
        // With a place to keep it in, the element as it is (see `stored`).
        let (seq, i, place) = match args {
            [seq, i] => (seq, i, None),
            [seq, i, place] => (seq, i, Some(place)),
            _ => return None,
        };
        let elements = s.lock().ok()?.get(seq)?;
        let i = integer(i)?;
        let element = elements.get(usize::try_from(i.checked_sub(1)?).ok()?)?.clone()?;
        match place {
            Some(place) => keeper.put(place, element),
            None => Some(element),
        }
    });
    let s = Arc::clone(shared);
    let evaluator = evaluator.with_custom_function(function(SLICE), move |args| {
        let [seq, from, to] = args else { return None };
        let mut values = s.lock().ok()?;
        let elements = values.get(seq)?;
        let open = |t: &ox::Term| matches!(t, ox::Term::NamedNode(n) if n.as_str() == OPEN);
        let len = elements.len() as i64;
        let first = if open(from) { 1 } else { integer(from)?.max(1) };
        let last = if open(to) { len } else { integer(to)?.min(len) };
        let part = if first > last { Vec::new() } else { elements[(first - 1) as usize..last as usize].to_vec() };
        Some(values.make(part))
    });
    let s = Arc::clone(shared);
    let evaluator = evaluator.with_custom_function(function(IN), move |args| {
        let [x, seq] = args else { return None };
        let values = s.lock().ok()?;
        let elements = values.get(seq)?;
        let mut error = false;
        // A slot is no member (rdf-undef §3: IN skips it).
        for e in elements.iter().flatten() {
            match equal(&values, x, e) {
                Some(true) => return Some(boolean(true)),
                Some(false) => {}
                None => error = true,
            }
        }
        if error { None } else { Some(boolean(false)) }
    });
    let evaluator = evaluator.with_custom_function(function(EITHER), |args| {
        let [a, b] = args else { return None };
        Some(boolean(has_handle(a) || has_handle(b)))
    });
    let s = Arc::clone(shared);
    let evaluator = evaluator.with_custom_function(function(EQ), move |args| {
        let [a, b] = args else { return None };
        let values = s.lock().ok()?;
        Some(boolean(equal(&values, a, b)?))
    });
    let s = Arc::clone(shared);
    let evaluator = evaluator.with_custom_function(function(SAME), move |args| {
        let [a, b] = args else { return None };
        let values = s.lock().ok()?;
        Some(boolean(same(&values, a, b)))
    });
    let evaluator = evaluator.with_custom_function(function(LITERAL), |args| {
        let [x] = args else { return None };
        Some(boolean(is_literal(x) && handle_of(x).is_none()))
    });
    let evaluator = evaluator.with_custom_function(function(TERM), |args| {
        let [x] = args else { return None };
        handle_of(x).is_none().then(|| x.clone())
    });
    with_get(evaluator)
}

/// `evaluator` with [`GET`], which gives out the values of a tuple - a
/// sequence pattern's match, or a group's (see `group`) - one by one.
pub(super) fn with_get(evaluator: QueryEvaluator) -> QueryEvaluator {
    evaluator.with_custom_function(ox::NamedNode::new_unchecked(GET), move |args| {
        let [tuple, i] = args else { return None };
        let ox::Term::Literal(mask) = tuple else { return None };
        if mask.datatype().as_str() != TUPLE {
            return None;
        }
        let i = integer(i)?;
        let bound = mask.value().as_bytes().get(usize::try_from(i.checked_sub(1)?).ok()?)? == &b'1';
        bound.then(|| ox::NamedNode::new_unchecked(format!("{PART}{i}")).into())
    })
}

// ---------------------------------------------------------------------------
// Patterns and their matches

/// An element of a sequence pattern, as the translated query gives it.
#[derive(Clone, Debug)]
pub(super) enum Element {
    /// A term, which a stored element must be.
    Constant(ox::Term),
    /// A variable, by its place in the match.
    Variable(usize),
    /// `undef`: only an empty slot.
    Undef,
    /// `...`, or the named gap `...?v` by its variable's place.
    Gap(Option<usize>),
    /// A nested sequence pattern.
    Sequence(Vec<Element>),
    /// A triple-term pattern: subject, predicate, object.
    Triple(Box<[Element; 3]>),
}

/// A sequence pattern: its elements, and how many variables its matches bind.
#[derive(Clone, Debug)]
pub(super) struct Pattern {
    pub(super) elements: Vec<Element>,
    pub(super) variables: usize,
}

/// A pattern compiled against a store: its constants as nodes.
#[derive(Debug)]
pub(super) enum Step {
    Constant(Node),
    Variable(usize),
    Undef,
    Gap(Option<usize>),
    Sequence(Compiled),
    Triple(Box<[Step; 3]>),
}

#[derive(Debug)]
pub(super) struct Compiled {
    steps: Vec<Step>,
    /// The elements that are no gap at index `i` and after.
    fixed_from: Vec<usize>,
    /// The gaps at index `i` and after.
    gaps_from: Vec<usize>,
    variables: usize,
}

type Row = Vec<Option<Node>>;

impl Dataset<'_> {
    /// `pattern` with its constants looked up.
    pub(super) fn compile(&self, pattern: &Pattern) -> Result<Compiled> {
        self.compile_elements(&pattern.elements, pattern.variables)
    }

    fn compile_elements(&self, elements: &[Element], variables: usize) -> Result<Compiled> {
        let steps = elements.iter().map(|e| self.compile_step(e, variables)).collect::<Result<Vec<_>>>()?;
        let n = steps.len();
        let (mut fixed_from, mut gaps_from) = (vec![0; n + 1], vec![0; n + 1]);
        for i in (0..n).rev() {
            let gap = matches!(steps[i], Step::Gap(_));
            fixed_from[i] = fixed_from[i + 1] + usize::from(!gap);
            gaps_from[i] = gaps_from[i + 1] + usize::from(gap);
        }
        Ok(Compiled { steps, fixed_from, gaps_from, variables })
    }

    fn compile_step(&self, element: &Element, variables: usize) -> Result<Step> {
        Ok(match element {
            Element::Constant(term) => Step::Constant(self.internal(term.clone())?),
            Element::Variable(i) => Step::Variable(*i),
            Element::Undef => Step::Undef,
            Element::Gap(v) => Step::Gap(*v),
            Element::Sequence(inner) => Step::Sequence(self.compile_elements(inner, variables)?),
            Element::Triple(parts) => {
                let [s, p, o] = &**parts;
                Step::Triple(Box::new([
                    self.compile_step(s, variables)?,
                    self.compile_step(p, variables)?,
                    self.compile_step(o, variables)?,
                ]))
            }
        })
    }

    /// The node of a constant of a pattern or a query.
    pub(super) fn internal(&self, term: ox::Term) -> Result<Node> {
        match sequence_of(&term) {
            Some(seq) => self.sequence_node_of(&seq),
            None => node_of(self.bg, term),
        }
    }

    /// The node of a sequence term: its id when the store holds it.
    pub(super) fn sequence_node_of(&self, term: &Term) -> Result<Node> {
        if let Some(node) = stored(self.bg, term)? {
            return Ok(node);
        }
        let Term::Sequence(elements) = term else { return node_of(self.bg, term.to_oxrdf()?) };
        let nodes = elements
            .iter()
            .map(|e| match e {
                None => Ok(None),
                Some(t @ Term::Sequence(_)) => self.sequence_node_of(t).map(Some),
                Some(t) => super::node_of_term(self.bg, t).map(Some),
            })
            .collect::<Result<Vec<_>>>()?;
        Ok(Node::Seq(nodes.into()))
    }

    /// The elements of `node`, if it is a sequence: stored, by id, or not. A
    /// sequence held only in `/.BG/arrays` (format v8) has no element ids: its
    /// elements are read from its class, a leaf or an inner sequence its id
    /// when its class shares values with the dictionary and the dictionary
    /// holds it, else the term itself (SPEC §7.6e).
    pub(super) fn elements_of(&self, node: &Node) -> Result<Option<Row>> {
        Ok(match node {
            Node::Object(id) => {
                let d = self.bg.dictionary();
                if d.held_only_in_arrays(*id)? {
                    let Term::Sequence(elements) = d.term_raw(IdSpace::Object, *id)? else {
                        return Err(Error::format(format!("Corrupt store: held sequence {id} is not a sequence")));
                    };
                    let shared = d.held_shares_dictionary(*id)?;
                    return Ok(Some(elements.iter().map(|e| self.held_node(e.as_ref(), shared)).collect::<Result<_>>()?));
                }
                d.sequence_ids(*id)?.map(|ids| ids.into_iter().map(|e| (e != 0).then_some(Node::Object(e))).collect())
            }
            Node::Seq(elements) => Some(elements.to_vec()),
            _ => None,
        })
    }

    /// The node of `element`, a leaf or an inner sequence of a sequence held
    /// only in the arrays (`None` a slot): looked up only when its class
    /// `shared`s values with the dictionary, since otherwise no term with an
    /// id is equal to it.
    fn held_node(&self, element: Option<&Term>, shared: bool) -> Result<Option<Node>> {
        let Some(term) = element else { return Ok(None) };
        if shared && let Some(id) = self.bg.dictionary().locate(IdSpace::Object, term)? {
            return Ok(Some(Node::Object(id)));
        }
        Ok(Some(match term {
            Term::Sequence(inner) => {
                Node::Seq(inner.iter().map(|e| self.held_node(e.as_ref(), shared)).collect::<Result<Vec<_>>>()?.into())
            }
            leaf => Node::Other(Rc::new(spelled(leaf)?)),
        }))
    }

    /// `node` as the store would hold it, for a search by terms; `None` for a
    /// node no stored sequence can hold (an IRI held only as a predicate, a match).
    fn stored_form(&self, node: &Node) -> Result<Option<Term>> {
        Ok(match node {
            Node::Object(id) => Some(self.bg.dictionary().term_raw(IdSpace::Object, *id)?),
            Node::Other(term) => Some(term_of(term)),
            Node::Seq(elements) => {
                let mut terms = Vec::with_capacity(elements.len());
                for e in elements.iter() {
                    terms.push(match e {
                        None => None,
                        Some(n) => match self.stored_form(n)? {
                            Some(t) => Some(t),
                            None => return Ok(None),
                        },
                    });
                }
                Some(Term::Sequence(terms))
            }
            Node::Predicate(_) | Node::Tuple(_) => None,
        })
    }

    /// The node of a sequence of element nodes: the stored one when the store
    /// holds it, so that equal sequences are one node. In a store that holds
    /// sequences only in its arrays (format v8) it is found by terms.
    pub(super) fn seq_node(&self, elements: Row) -> Result<Node> {
        let d = self.bg.dictionary();
        if d.arrays_only() {
            let seq = Node::Seq(elements.into());
            if let Some(term) = self.stored_form(&seq)?
                && let Some(id) = d.locate(IdSpace::Object, &term)?
            {
                return Ok(Node::Object(id));
            }
            return Ok(seq);
        }
        let ids: Option<Vec<u64>> = elements
            .iter()
            .map(|e| match e {
                None => Some(0),
                Some(Node::Object(id)) => Some(*id),
                Some(_) => None,
            })
            .collect();
        if let Some(ids) = ids
            && let Some(id) = self.bg.dictionary().locate_sequence_ids(&ids)?
        {
            return Ok(Node::Object(id));
        }
        Ok(Node::Seq(elements.into()))
    }

    /// The matches of `pattern` against the sequence `node`: a row each.
    pub(super) fn matches(&self, pattern: &Compiled, node: &Node) -> Result<Vec<Row>> {
        let Some(elements) = self.elements_of(node)? else { return Ok(Vec::new()) };
        let mut rows = Vec::new();
        self.match_elements(pattern, &elements, vec![None; pattern.variables], &mut rows)?;
        Ok(rows)
    }

    fn match_elements(&self, pattern: &Compiled, elements: &[Option<Node>], row: Row, out: &mut Vec<Row>) -> Result<()> {
        let n = elements.len();
        if if pattern.gaps_from[0] == 0 { n != pattern.steps.len() } else { n < pattern.fixed_from[0] } {
            return Ok(());
        }
        self.solve(pattern, 0, elements, 0, row, out)
    }

    /// Matches steps `i`.. against elements `pos`.., binding into `row`.
    fn solve(
        &self,
        pattern: &Compiled,
        mut i: usize,
        elements: &[Option<Node>],
        mut pos: usize,
        mut row: Row,
        out: &mut Vec<Row>,
    ) -> Result<()> {
        let end = elements.len();
        while i < pattern.steps.len() {
            let left = end - pos;
            if left < pattern.fixed_from[i] {
                return Ok(());
            }
            match &pattern.steps[i] {
                Step::Gap(v) => {
                    let longest = left - pattern.fixed_from[i + 1];
                    if pattern.gaps_from[i + 1] == 0 {
                        // The last gap: its run is what the elements after it leave.
                        if !self.bind_run(&mut row, *v, &elements[pos..pos + longest])? {
                            return Ok(());
                        }
                        pos += longest;
                        i += 1;
                        continue;
                    }
                    for run in 0..=longest {
                        super::limits::step();
                        let mut placed = row.clone();
                        if self.bind_run(&mut placed, *v, &elements[pos..pos + run])? {
                            self.solve(pattern, i + 1, elements, pos + run, placed, out)?;
                        }
                    }
                    return Ok(());
                }
                step => {
                    super::limits::step();
                    let mut matched = Vec::new();
                    self.match_one(step, &elements[pos], row, &mut matched)?;
                    match matched.len() {
                        0 => return Ok(()),
                        1 => row = matched.pop().expect("one match"),
                        _ => {
                            for r in matched {
                                self.solve(pattern, i + 1, elements, pos + 1, r, out)?;
                            }
                            return Ok(());
                        }
                    }
                }
            }
            pos += 1;
            i += 1;
        }
        if pos == end {
            out.push(row);
        }
        Ok(())
    }

    /// The rows `step` gives over one element, from `row`.
    fn match_one(&self, step: &Step, element: &Option<Node>, mut row: Row, out: &mut Vec<Row>) -> Result<()> {
        match step {
            Step::Constant(c) => {
                if element.as_ref() == Some(c) {
                    out.push(row);
                }
            }
            Step::Undef => {
                if element.is_none() {
                    out.push(row);
                }
            }
            Step::Variable(v) => {
                // At a slot the variable stays as it is: unbound, or bound and compatible.
                if element.as_ref().is_none_or(|e| bind(&mut row, *v, e)) {
                    out.push(row);
                }
            }
            Step::Sequence(inner) => {
                if let Some(e) = element
                    && let Some(elements) = self.elements_of(e)?
                {
                    self.match_elements(inner, &elements, row, out)?;
                }
            }
            Step::Triple(parts) => {
                let Some(Node::Object(id)) = element else { return Ok(()) };
                let Some([s, p, o]) = self.bg.dictionary().triple_term_ids(*id)? else { return Ok(()) };
                let [ps, pp, po] = &**parts;
                let mut rows = Vec::new();
                self.match_one(ps, &Some(Node::Object(s)), row, &mut rows)?;
                let predicate = Some(self.predicate_node(p)?);
                for r in std::mem::take(&mut rows) {
                    self.match_one(pp, &predicate, r, &mut rows)?;
                }
                for r in rows {
                    self.match_one(po, &Some(Node::Object(o)), r, out)?;
                }
            }
            Step::Gap(_) => unreachable!("a gap is matched by `solve`"),
        }
        Ok(())
    }

    /// Binds the named gap `v` to the run `elements`, as a sequence: the
    /// stored one when the store holds it. The anonymous gap binds nothing.
    fn bind_run(&self, row: &mut Row, v: Option<usize>, elements: &[Option<Node>]) -> Result<bool> {
        let Some(v) = v else { return Ok(true) };
        let node = self.seq_node(elements.to_vec())?;
        Ok(bind(row, v, &node))
    }

    /// The sequences that can match `pattern` when nothing names one: those
    /// with its leading constants, narrowed by the element index to those
    /// holding a constant or `undef` after them when the store has the index.
    /// In a store that holds sequences only in its arrays (format v8) the
    /// prefix is found by terms, a constant the dictionary lacks may still be a
    /// leaf of a held sequence, and the held sequences, which the index has no
    /// entries for, are candidates whatever it names (SPEC §7.6e).
    pub(super) fn candidates(&self, pattern: &Compiled) -> Result<Vec<u64>> {
        let d = self.bg.dictionary();
        let held_only = d.arrays_only();
        let (range, prefix) = if held_only {
            let mut prefix = Vec::new();
            for step in &pattern.steps {
                match step {
                    Step::Constant(node) => match self.stored_form(node)? {
                        Some(term) => prefix.push(Some(term)),
                        None => return Ok(Vec::new()),
                    },
                    Step::Undef => prefix.push(None),
                    _ => break,
                }
            }
            (d.sequences_with_prefix_terms(&prefix)?, prefix.len())
        } else {
            let mut prefix = Vec::new();
            for step in &pattern.steps {
                match step {
                    Step::Constant(Node::Object(id)) => prefix.push(*id),
                    Step::Constant(_) => return Ok(Vec::new()),
                    Step::Undef => prefix.push(0),
                    _ => break,
                }
            }
            (d.sequences_with_prefix(&prefix)?, prefix.len())
        };
        let first = d.first_sequence_id();
        let mut best: Option<Vec<u64>> = None;
        if d.has_sequence_index() {
            for step in &pattern.steps[prefix..] {
                let holding = match step {
                    Step::Constant(Node::Object(id)) => d.sequences_holding_raw(*id).unwrap_or_default(),
                    // A term the dictionary lacks: only a held sequence can hold it.
                    Step::Constant(_) if held_only => Vec::new(),
                    Step::Constant(_) => return Ok(Vec::new()),
                    Step::Undef => d.sequences_holding_raw(0).unwrap_or_default(),
                    _ => continue,
                };
                if best.as_ref().is_none_or(|b| holding.len() < b.len()) {
                    best = Some(holding);
                }
            }
        }
        let Some(ordinals) = best else { return Ok(range.collect()) };
        let mut ids: Vec<u64> = ordinals.into_iter().map(|k| first + k).filter(|id| range.contains(id)).collect();
        if held_only {
            let held = d.held_sequences()?;
            let (from, to) = (held.partition_point(|&id| id < range.start), held.partition_point(|&id| id < range.end));
            if from < to {
                ids.extend_from_slice(&held[from..to]);
                ids.sort_unstable();
            }
        }
        Ok(ids)
    }

    /// The node of index `i`, an `xsd:integer`, as the store holds it if it does.
    pub(super) fn index_node(&self, i: usize) -> Result<Node> {
        if let Some(node) = self.state.index_nodes.borrow().get(&i) {
            return Ok(node.clone());
        }
        let node = node_of(self.bg, ox::Literal::from(i as i64).into())?;
        self.state.index_nodes.borrow_mut().insert(i, node.clone());
        Ok(node)
    }

    /// The handle of the sequence `node`, its elements recorded for the functions.
    pub(super) fn handle(&self, shared: &Shared, node: &Node) -> Result<ox::Term> {
        let handle = match node {
            Node::Object(id) => stored_handle(*id),
            _ => String::new(),
        };
        if !handle.is_empty() && shared.lock().map_err(poisoned)?.has(&handle) {
            return Ok(handle_literal(handle));
        }
        let elements = self.elements_of(node)?.ok_or_else(|| Error::Query("a sequence was expected".into()))?;
        let mut terms = Vec::with_capacity(elements.len());
        for e in &elements {
            terms.push(match e {
                None => None,
                Some(n) if self.elements_of(n)?.is_some() => Some(self.handle(shared, n)?),
                Some(n) => Some(self.ox_term(n)?),
            });
        }
        let mut values = shared.lock().map_err(poisoned)?;
        // A sequence in a triple term as its handle.
        let terms = terms.into_iter().map(|t| t.map(|t| values.value(t))).collect();
        Ok(if handle.is_empty() { values.make(terms) } else { values.put(handle, terms) })
    }

    /// The node of a term an expression has ([`Values::value`]): a sequence's
    /// handle, a triple term with one in it, or any other.
    pub(super) fn value_node(&self, value: ox::Term) -> Result<Node> {
        match &self.state.seq {
            Some(shared) if handle_of(&value).is_some() => self.handle_node(shared, &value),
            Some(shared) if has_handle(&value) => {
                let term = shared.lock().map_err(poisoned)?.term(&value);
                super::node_of_term(self.bg, &term)
            }
            _ => self.internal(value),
        }
    }

    /// `term`, as a node has it, as an expression has it ([`Values::value`]).
    pub(super) fn value_of(&self, term: ox::Term) -> Result<ox::Term> {
        Ok(match (&self.state.seq, term) {
            (Some(shared), term @ ox::Term::Triple(_)) => shared.lock().map_err(poisoned)?.value(term),
            (_, term) => term,
        })
    }

    /// The node of a handle a function gave.
    pub(super) fn handle_node(&self, shared: &Shared, term: &ox::Term) -> Result<Node> {
        let elements = shared.lock().map_err(poisoned)?.get(term).ok_or_else(|| Error::Query("an unknown sequence".into()))?;
        let mut nodes = Vec::with_capacity(elements.len());
        for e in elements.iter() {
            nodes.push(match e {
                None => None,
                Some(t) => Some(self.value_node(t.clone())?),
            });
        }
        self.seq_node(nodes)
    }

    /// The literal a match is given to an expression as: a `1` for each value
    /// bound, a `0` for each not.
    pub(super) fn tuple_literal(&self, values: &Rc<[Option<Node>]>) -> ox::Term {
        let mask: String = values.iter().map(|v| if v.is_some() { '1' } else { '0' }).collect();
        *self.state.tuple.borrow_mut() = Some(Rc::clone(values));
        ox::Literal::new_typed_literal(mask, ox::NamedNode::new_unchecked(TUPLE)).into()
    }

    /// Value `i` of the match last given to an expression, for the IRI [`GET`] gave.
    pub(super) fn part(&self, iri: &str) -> Option<Result<Node>> {
        let i: usize = iri.strip_prefix(PART)?.parse().ok()?;
        let tuple = self.state.tuple.borrow();
        Some(
            tuple
                .as_ref()
                .and_then(|t| t.get(i.checked_sub(1)?).cloned().flatten())
                .ok_or_else(|| Error::Query(format!("match value {i} is not bound"))),
        )
    }

    /// The sequence term of `node`, as it goes out.
    pub(super) fn sequence_term(&self, node: &Node) -> Result<Option<Term>> {
        Ok(match node {
            Node::Object(id) if self.bg.dictionary().is_sequence(*id) => Some(self.term(crate::dict::IdSpace::Object, *id)?),
            Node::Seq(elements) => {
                let mut terms = Vec::with_capacity(elements.len());
                for e in elements.iter() {
                    terms.push(match e {
                        None => None,
                        Some(n) => Some(match self.sequence_term(n)? {
                            Some(t) => t,
                            None => term_of(&self.ox_term(n)?),
                        }),
                    });
                }
                Some(Term::Sequence(terms))
            }
            _ => None,
        })
    }
}

/// Binds place `v` of `row` to `node`: true if it was unbound, or bound to it.
fn bind(row: &mut Row, v: usize, node: &Node) -> bool {
    match &row[v] {
        None => {
            row[v] = Some(node.clone());
            true
        }
        Some(bound) => bound == node,
    }
}

fn poisoned<T>(_: T) -> Error {
    Error::Query("the sequence values of a query were poisoned".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn numbers_compare_by_value() {
        let int = |v: i64| ox::Term::from(ox::Literal::from(v));
        let dec = |v: &str| ox::Term::from(ox::Literal::new_typed_literal(v, ox::vocab::xsd::DECIMAL));
        assert_eq!(leaf_equal(&int(2), &dec("2.0")), Some(true));
        assert_eq!(leaf_equal(&int(2), &dec("2.5")), Some(false));
        assert_eq!(leaf_equal(&int(1), &ox::Literal::new_simple_literal("1").into()), Some(false));
        assert_eq!(normal_decimal("-0.00"), ".");
        assert_eq!(normal_decimal("+010.50"), "10.5");
    }

    #[test]
    fn a_spelling_reads_back() {
        let seq = Term::Sequence(vec![
            Some(Term::iri("http://e/a")),
            None,
            Some(Term::Sequence(vec![])),
            Some(Term::Literal(crate::term::Literal::typed("1", "http://www.w3.org/2001/XMLSchema#integer"))),
            Some(Term::blank("b0")),
        ]);
        let mut s = String::new();
        spell(&seq, &mut s);
        assert_eq!(s, r#"(<http://e/a> undef () "1"^^<http://www.w3.org/2001/XMLSchema#integer> _:b0)"#);
        assert_eq!(sequence_of(&spelled_literal(&seq)), Some(seq));
    }
}
