//! SPARQL-array's syntax, made into SPARQL that `spargebra` reads, for a
//! store with rdf-array on ([`crate::BeakGraph::set_rdf_array`]).
//!
//! [`translate`] reads a query with the grammar SPARQL-array adds (the
//! reference's `RDFARRY.md` §1 item 7, rdf-undef §3) and writes it in SPARQL
//! 1.2 with the extension `LATERAL`, every construct of its own made into
//! something `spargebra` parses and [`finish`] then completes on the algebra:
//!
//! - a sequence pattern, `?s :p ( 1 ?x ... ( ?y ) )` - a collection anywhere a
//!   term may stand in a pattern, since a collection is a sequence in
//!   rdf-array - becomes a fresh variable in its place and marker triples
//!   that spell its elements, so that `spargebra` resolves their terms and
//!   sees their variables in scope; [`finish`] takes the markers out and joins
//!   the pattern's matches in, a reserved predicate the dataset answers;
//! - `UNNEST(e AS ?x AT ?i)` becomes `BIND(e AS ?u)` and a `LATERAL` group
//!   whose one triple, on a reserved predicate, gives the members, and whose
//!   marker triples name what they are bound to, which may have a value
//!   already: the members are then joined with it;
//! - `SEQ(...)`, `SEQLEN`, `isSEQ`, `s[i]`, `s[m...n]` and `x IN s` become calls
//!   of the functions of [`super::seq`];
//! - a sequence in a `CONSTRUCT` template becomes a variable the `WHERE`
//!   clause binds with `SEQ(...)`, an unbound variable in it a slot.
//!
//! A query without any of that is left as it is written: [`translate`] gives
//! `None`, and so it does for what it does not understand, which `spargebra`
//! then refuses or reads on its own.

use std::collections::{BTreeMap, HashMap};

use oxrdf as ox;
use spargebra::Query;
use spargebra::algebra::{AggregateExpression, Expression, Function, GraphPattern, OrderExpression};
use spargebra::term::{NamedNodePattern, TermPattern, TriplePattern, Variable};

use super::seq::{self, Element, Pattern};
use super::walk;
use crate::{Error, Result};

/// The prefix of the variables a translation adds; no result shows them.
pub(super) const INTERNAL: &str = "__bg_";
/// The markers of what an `UNNEST` binds, in [`seq::NS`].
const MEMBER: &str = "member";
const POSITION: &str = "position";

// ---------------------------------------------------------------------------
// Tokens

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Kind {
    Iri,
    PName,
    Var,
    Str,
    Num,
    Lang,
    BNode,
    Word,
    Punct,
    Gap,
    NamedGap,
}

#[derive(Clone, Debug)]
pub(super) struct Tok {
    pub(super) kind: Kind,
    pub(super) text: String,
    /// Where it is in the query, in characters: `from..to`.
    pub(super) from: usize,
    pub(super) to: usize,
}

/// The grammar's `PN_CHARS_BASE` past ASCII, which holds more than letters.
fn is_name_base(c: char) -> bool {
    matches!(c, '\u{c0}'..='\u{d6}' | '\u{d8}'..='\u{f6}' | '\u{f8}'..='\u{2ff}' | '\u{370}'..='\u{37d}' | '\u{37f}'..='\u{1fff}'
        | '\u{200c}'..='\u{200d}' | '\u{2070}'..='\u{218f}' | '\u{2c00}'..='\u{2fef}' | '\u{3001}'..='\u{d7ff}'
        | '\u{f900}'..='\u{fdcf}' | '\u{fdf0}'..='\u{fffd}' | '\u{10000}'..='\u{effff}')
}

fn is_name_start(c: char) -> bool {
    c.is_ascii_alphabetic() || c == '_' || (!c.is_ascii() && c.is_alphanumeric()) || is_name_base(c)
}

fn is_name_char(c: char) -> bool {
    is_name_start(c) || c.is_ascii_digit() || matches!(c, '-' | '\u{b7}' | '\u{300}'..='\u{36f}' | '\u{203f}'..='\u{2040}')
}

/// The tokens of `text`; `Err` for what is not SPARQL's (an unclosed string, a
/// stray character).
pub(super) fn lex(text: &str) -> std::result::Result<Vec<Tok>, ()> {
    let chars: Vec<char> = text.chars().collect();
    let mut toks = Vec::new();
    let mut i = 0;
    let n = chars.len();
    let tok = |kind: Kind, from: usize, to: usize, chars: &[char]| Tok { kind, text: chars[from..to].iter().collect(), from, to };
    while i < n {
        let c = chars[i];
        if c.is_whitespace() {
            i += 1;
            continue;
        }
        if c == '#' {
            while i < n && chars[i] != '\n' && chars[i] != '\r' {
                i += 1;
            }
            continue;
        }
        let rest = |k: usize| chars.get(i + k).copied();
        match c {
            '<' => {
                // An IRI reference if it closes before anything it may not hold: a `\` but in `\u` and `\U`.
                let mut j = i + 1;
                while j < n && !matches!(chars[j], '<' | '>' | '"' | '{' | '}' | '|' | '^' | '`') && chars[j] > ' ' {
                    if chars[j] == '\\' && !matches!(chars.get(j + 1), Some('u' | 'U')) {
                        break;
                    }
                    j += 1;
                }
                if j < n && chars[j] == '>' {
                    toks.push(tok(Kind::Iri, i, j + 1, &chars));
                    i = j + 1;
                } else if rest(1) == Some('<') && rest(2) == Some('(') {
                    toks.push(tok(Kind::Punct, i, i + 3, &chars));
                    i += 3;
                } else if rest(1) == Some('<') || rest(1) == Some('=') {
                    toks.push(tok(Kind::Punct, i, i + 2, &chars));
                    i += 2;
                } else {
                    toks.push(tok(Kind::Punct, i, i + 1, &chars));
                    i += 1;
                }
            }
            '>' => {
                let len = if matches!(rest(1), Some('>' | '=')) { 2 } else { 1 };
                toks.push(tok(Kind::Punct, i, i + len, &chars));
                i += len;
            }
            ')' => {
                let len = if rest(1) == Some('>') && rest(2) == Some('>') { 3 } else { 1 };
                toks.push(tok(Kind::Punct, i, i + len, &chars));
                i += len;
            }
            '"' | '\'' => {
                let long = rest(1) == Some(c) && rest(2) == Some(c);
                let mut j = if long { i + 3 } else { i + 1 };
                loop {
                    if j >= n {
                        return Err(());
                    }
                    if chars[j] == '\\' {
                        j += 2;
                        continue;
                    }
                    if long {
                        if chars[j] == c && chars.get(j + 1) == Some(&c) && chars.get(j + 2) == Some(&c) {
                            // Quotes may run on: the last three close.
                            let mut k = j + 3;
                            while chars.get(k) == Some(&c) {
                                k += 1;
                            }
                            j = k;
                            break;
                        }
                    } else if chars[j] == c {
                        j += 1;
                        break;
                    } else if chars[j] == '\n' || chars[j] == '\r' {
                        return Err(());
                    }
                    j += 1;
                }
                toks.push(tok(Kind::Str, i, j, &chars));
                i = j;
            }
            '@' => {
                let mut j = i + 1;
                while j < n && (chars[j].is_ascii_alphanumeric() || chars[j] == '-') {
                    j += 1;
                }
                if j == i + 1 {
                    return Err(());
                }
                toks.push(tok(Kind::Lang, i, j, &chars));
                i = j;
            }
            '.' if rest(1) == Some('.') && rest(2) == Some('.') => {
                // A gap, named when a variable follows at once.
                if matches!(rest(3), Some('?' | '$')) && rest(4).is_some_and(|c| is_name_start(c) || c.is_ascii_digit()) {
                    let mut j = i + 4;
                    while j < n && (is_name_char(chars[j]) && chars[j] != '-') {
                        j += 1;
                    }
                    toks.push(tok(Kind::NamedGap, i, j, &chars));
                    i = j;
                } else {
                    toks.push(tok(Kind::Gap, i, i + 3, &chars));
                    i += 3;
                }
            }
            '0'..='9' | '.' if c != '.' || rest(1).is_some_and(|d| d.is_ascii_digit()) => {
                let mut j = i;
                while j < n && chars[j].is_ascii_digit() {
                    j += 1;
                }
                if j < n && chars[j] == '.' && chars.get(j + 1).is_some_and(char::is_ascii_digit) {
                    j += 1;
                    while j < n && chars[j].is_ascii_digit() {
                        j += 1;
                    }
                }
                if j < n && matches!(chars[j], 'e' | 'E') {
                    let mut k = j + 1;
                    if k < n && matches!(chars[k], '+' | '-') {
                        k += 1;
                    }
                    if k < n && chars[k].is_ascii_digit() {
                        while k < n && chars[k].is_ascii_digit() {
                            k += 1;
                        }
                        j = k;
                    }
                }
                toks.push(tok(Kind::Num, i, j, &chars));
                i = j;
            }
            '?' | '$' if rest(1).is_some_and(|c| is_name_start(c) || c.is_ascii_digit()) => {
                let mut j = i + 1;
                while j < n && is_name_char(chars[j]) && chars[j] != '-' {
                    j += 1;
                }
                toks.push(tok(Kind::Var, i, j, &chars));
                i = j;
            }
            '_' if rest(1) == Some(':') => {
                let mut j = i + 2;
                while j < n && (is_name_char(chars[j]) || chars[j] == '.') {
                    j += 1;
                }
                while chars[j - 1] == '.' {
                    j -= 1;
                }
                toks.push(tok(Kind::BNode, i, j, &chars));
                i = j;
            }
            c if is_name_start(c) || c == ':' => {
                let mut j = i;
                while j < n && (is_name_char(chars[j]) || chars[j] == '.') {
                    j += 1;
                }
                while j > i && chars[j - 1] == '.' {
                    j -= 1;
                }
                if j < n && chars[j] == ':' {
                    // A prefixed name: the local part may hold dots, colons, escapes.
                    j += 1;
                    loop {
                        if j < n && (is_name_char(chars[j]) || matches!(chars[j], '.' | ':')) {
                            j += 1;
                        } else if j + 2 < n && chars[j] == '%' {
                            j += 3;
                        } else if j + 1 < n && chars[j] == '\\' {
                            j += 2;
                        } else {
                            break;
                        }
                    }
                    while chars[j - 1] == '.' {
                        j -= 1;
                    }
                    toks.push(tok(Kind::PName, i, j, &chars));
                } else {
                    toks.push(tok(Kind::Word, i, j, &chars));
                }
                i = j;
            }
            _ => {
                let two: String = chars[i..(i + 2).min(n)].iter().collect();
                let len = if ["{|", "|}", "||", "&&", "!=", "^^"].contains(&two.as_str()) { 2 } else { 1 };
                if len == 1 && !"{}()[],;.|/^*+!=~-?".contains(c) {
                    return Err(());
                }
                toks.push(tok(Kind::Punct, i, i + len, &chars));
                i += len;
            }
        }
    }
    Ok(toks)
}

// ---------------------------------------------------------------------------
// The translation

/// Why a translation stopped: a SPARQL-array construct written wrong, which
/// is an error, or something else, which `spargebra` is left to read.
enum Stop {
    Array(String),
    Other,
}

type R<T> = std::result::Result<T, Stop>;

/// `query` in SPARQL `spargebra` reads, or `None` when it has nothing of
/// SPARQL-array's (or nothing the translation understands).
pub(super) fn translate(query: &str) -> Result<Option<String>> {
    let Ok(toks) = lex(query) else { return Ok(None) };
    let mut t = Translator { toks, pos: 0, changed: false, next: 0, markers: Vec::new(), binds: Vec::new() };
    match t.query() {
        Ok(text) if t.changed => Ok(Some(text)),
        Ok(_) => Ok(None),
        Err(Stop::Other) => Ok(None),
        Err(Stop::Array(why)) => Err(Error::Query(format!("SPARQL-array: {why}"))),
    }
}

struct Translator {
    toks: Vec<Tok>,
    pos: usize,
    changed: bool,
    next: usize,
    /// Marker triples of the statement being translated, written after it.
    markers: Vec<String>,
    /// `BIND`s of a template's sequences, for the `WHERE` clause.
    binds: Vec<String>,
}

fn ns(local: &str) -> String {
    format!("<{}{local}>", seq::NS)
}

fn call(function: &str, args: &[String]) -> String {
    format!("<{function}>({})", args.join(" , "))
}

impl Translator {
    fn peek(&self) -> Option<&Tok> {
        self.toks.get(self.pos)
    }

    fn peek_at(&self, k: usize) -> Option<&Tok> {
        self.toks.get(self.pos + k)
    }

    fn is_punct(&self, p: &str) -> bool {
        self.peek().is_some_and(|t| t.kind == Kind::Punct && t.text == p)
    }

    fn is_word(&self, w: &str) -> bool {
        self.peek().is_some_and(|t| t.kind == Kind::Word && t.text.eq_ignore_ascii_case(w))
    }

    fn bump(&mut self) -> R<Tok> {
        let t = self.toks.get(self.pos).cloned().ok_or(Stop::Other)?;
        self.pos += 1;
        Ok(t)
    }

    fn expect_punct(&mut self, p: &str) -> R<String> {
        if self.is_punct(p) { Ok(self.bump()?.text) } else { Err(Stop::Other) }
    }

    fn expect_word(&mut self, w: &str) -> R<String> {
        if self.is_word(w) { Ok(self.bump()?.text) } else { Err(Stop::Other) }
    }

    fn fresh(&mut self) -> usize {
        self.next += 1;
        self.next - 1
    }

    fn query(&mut self) -> R<String> {
        let mut out = Vec::new();
        loop {
            if self.is_word("BASE") || self.is_word("VERSION") {
                out.push(self.bump()?.text);
                out.push(self.bump()?.text);
            } else if self.is_word("PREFIX") {
                out.push(self.bump()?.text);
                out.push(self.bump()?.text);
                out.push(self.bump()?.text);
            } else {
                break;
            }
        }
        if self.is_word("SELECT") {
            out.push(self.select(true)?);
        } else if self.is_word("CONSTRUCT") {
            out.push(self.construct()?);
        } else if self.is_word("DESCRIBE") {
            out.push(self.bump()?.text);
            while !self.is_word("FROM") && !self.is_word("WHERE") && !self.is_punct("{") && self.peek().is_some() {
                out.push(self.bump()?.text);
            }
            out.push(self.dataset()?);
            if self.is_word("WHERE") || self.is_punct("{") {
                out.push(self.where_clause()?);
            }
            out.push(self.modifiers()?);
        } else if self.is_word("ASK") {
            out.push(self.bump()?.text);
            out.push(self.dataset()?);
            out.push(self.where_clause()?);
            out.push(self.modifiers()?);
        } else {
            return Err(Stop::Other);
        }
        if self.is_word("VALUES") {
            out.push(self.values()?);
        }
        if self.peek().is_some() {
            return Err(Stop::Other);
        }
        Ok(out.join(" "))
    }

    fn dataset(&mut self) -> R<String> {
        let mut out = Vec::new();
        while self.is_word("FROM") {
            out.push(self.bump()?.text);
            if self.is_word("NAMED") {
                out.push(self.bump()?.text);
            }
            out.push(self.bump()?.text);
        }
        Ok(out.join(" "))
    }

    fn select(&mut self, top: bool) -> R<String> {
        let mut out = vec![self.expect_word("SELECT")?];
        if self.is_word("DISTINCT") || self.is_word("REDUCED") {
            out.push(self.bump()?.text);
        }
        if self.is_punct("*") {
            out.push(self.bump()?.text);
        } else {
            loop {
                match self.peek() {
                    Some(t) if t.kind == Kind::Var => out.push(self.bump()?.text),
                    Some(t) if t.kind == Kind::Punct && t.text == "(" => {
                        self.bump()?;
                        let e = self.expression()?;
                        let r#as = self.expect_word("AS")?;
                        let v = self.var()?;
                        self.expect_punct(")")?;
                        out.push(format!("( {e} {as} {v} )"));
                    }
                    _ => break,
                }
            }
        }
        if top {
            out.push(self.dataset()?);
        }
        out.push(self.where_clause()?);
        out.push(self.modifiers()?);
        if !top && self.is_word("VALUES") {
            out.push(self.values()?);
        }
        Ok(out.join(" "))
    }

    fn var(&mut self) -> R<String> {
        match self.peek() {
            Some(t) if t.kind == Kind::Var => Ok(self.bump()?.text),
            _ => Err(Stop::Other),
        }
    }

    fn where_clause(&mut self) -> R<String> {
        let mut out = Vec::new();
        if self.is_word("WHERE") {
            out.push(self.bump()?.text);
        }
        out.push(self.group()?);
        Ok(out.join(" "))
    }

    fn construct(&mut self) -> R<String> {
        let mut out = vec![self.expect_word("CONSTRUCT")?];
        if self.is_punct("{") {
            self.bump()?;
            let template = self.template()?;
            out.push(format!("{{ {template} }}"));
            out.push(self.dataset()?);
            if self.is_word("WHERE") {
                out.push(self.bump()?.text);
            }
            let group = self.group()?;
            let binds = std::mem::take(&mut self.binds);
            if binds.is_empty() {
                out.push(group);
            } else {
                out.push(format!("{{ {group} {} }}", binds.join(" ")));
            }
        } else {
            // CONSTRUCT WHERE { triples }: the template is the pattern.
            out.push(self.dataset()?);
            out.push(self.expect_word("WHERE")?);
            out.push(self.group()?);
        }
        out.push(self.modifiers()?);
        Ok(out.join(" "))
    }

    fn modifiers(&mut self) -> R<String> {
        let mut out = Vec::new();
        if self.is_word("GROUP") {
            out.push(self.bump()?.text);
            out.push(self.expect_word("BY")?);
            loop {
                if self.is_punct("(") {
                    self.bump()?;
                    let e = self.expression()?;
                    if self.is_word("AS") {
                        let r#as = self.bump()?.text;
                        let v = self.var()?;
                        out.push(format!("( {e} {as} {v} )"));
                    } else {
                        out.push(format!("( {e} )"));
                    }
                    self.expect_punct(")")?;
                } else if self.peek().is_some_and(|t| t.kind == Kind::Var) {
                    out.push(self.bump()?.text);
                } else if self.starts_call() {
                    out.push(self.primary()?);
                } else {
                    break;
                }
            }
        }
        if self.is_word("HAVING") {
            out.push(self.bump()?.text);
            while self.is_punct("(") || self.starts_call() {
                out.push(self.constraint()?);
            }
        }
        if self.is_word("ORDER") {
            out.push(self.bump()?.text);
            out.push(self.expect_word("BY")?);
            loop {
                if self.is_word("ASC") || self.is_word("DESC") {
                    let w = self.bump()?.text;
                    self.expect_punct("(")?;
                    let e = self.expression()?;
                    self.expect_punct(")")?;
                    out.push(format!("{w} ( {e} )"));
                } else if self.peek().is_some_and(|t| t.kind == Kind::Var) {
                    out.push(self.bump()?.text);
                } else if self.is_punct("(") || self.starts_call() {
                    out.push(self.constraint()?);
                } else {
                    break;
                }
            }
        }
        while self.is_word("LIMIT") || self.is_word("OFFSET") {
            out.push(self.bump()?.text);
            out.push(self.bump()?.text);
        }
        Ok(out.join(" "))
    }

    /// Whether a built-in or function call starts here.
    fn starts_call(&self) -> bool {
        let next_paren = self.peek_at(1).is_some_and(|t| t.kind == Kind::Punct && t.text == "(");
        match self.peek() {
            Some(t) if t.kind == Kind::Word => {
                next_paren
                    || t.text.eq_ignore_ascii_case("EXISTS")
                    || (t.text.eq_ignore_ascii_case("NOT") && self.peek_at(1).is_some_and(|t| t.text.eq_ignore_ascii_case("EXISTS")))
            }
            Some(t) if matches!(t.kind, Kind::Iri | Kind::PName) => next_paren,
            _ => false,
        }
    }

    fn constraint(&mut self) -> R<String> {
        if self.is_punct("(") {
            self.bump()?;
            let e = self.expression()?;
            self.expect_punct(")")?;
            Ok(format!("( {e} )"))
        } else {
            self.primary()
        }
    }

    fn values(&mut self) -> R<String> {
        // Data rows, copied as they are: their parentheses are no sequences.
        let mut out = vec![self.expect_word("VALUES")?];
        while !self.is_punct("{") {
            out.push(self.bump()?.text);
        }
        let mut depth = 0;
        loop {
            let t = self.bump()?;
            if t.kind == Kind::Punct && t.text == "{" {
                depth += 1;
            } else if t.kind == Kind::Punct && t.text == "}" {
                depth -= 1;
            }
            out.push(t.text);
            if depth == 0 {
                break;
            }
        }
        Ok(out.join(" "))
    }

    fn group(&mut self) -> R<String> {
        self.expect_punct("{")?;
        if self.is_word("SELECT") {
            let s = self.select(false)?;
            self.expect_punct("}")?;
            return Ok(format!("{{ {s} }}"));
        }
        let mut out = vec!["{".to_owned()];
        loop {
            if self.is_punct("}") {
                self.bump()?;
                break;
            }
            if self.is_punct(".") {
                out.push(self.bump()?.text);
            } else if self.is_word("FILTER") {
                out.push(self.bump()?.text);
                out.push(self.constraint()?);
            } else if self.is_word("BIND") {
                out.push(self.bump()?.text);
                self.expect_punct("(")?;
                let e = self.expression()?;
                let r#as = self.expect_word("AS")?;
                let v = self.var()?;
                self.expect_punct(")")?;
                out.push(format!("( {e} {as} {v} )"));
            } else if self.is_word("OPTIONAL") || self.is_word("MINUS") || self.is_word("LATERAL") {
                out.push(self.bump()?.text);
                out.push(self.group()?);
            } else if self.is_word("GRAPH") {
                out.push(self.bump()?.text);
                out.push(self.bump()?.text);
                out.push(self.group()?);
            } else if self.is_word("SERVICE") {
                out.push(self.bump()?.text);
                if self.is_word("SILENT") {
                    out.push(self.bump()?.text);
                }
                out.push(self.bump()?.text);
                out.push(self.group()?);
            } else if self.is_word("VALUES") {
                out.push(self.values()?);
            } else if self.is_word("UNNEST") {
                out.push(self.unnest()?);
            } else if self.is_punct("{") {
                out.push(self.group()?);
                while self.is_word("UNION") {
                    out.push(self.bump()?.text);
                    out.push(self.group()?);
                }
            } else {
                let statement = self.statement()?;
                out.push(statement);
                let markers = std::mem::take(&mut self.markers);
                if !markers.is_empty() {
                    out.push(format!(". {}", markers.join(" . ")));
                }
            }
        }
        out.push("}".to_owned());
        Ok(out.join(" "))
    }

    fn unnest(&mut self) -> R<String> {
        self.expect_word("UNNEST")?;
        self.expect_punct("(")?;
        let e = self.expression()?;
        if !self.is_word("AS") {
            return Err(Stop::Array("UNNEST binds its member with AS".into()));
        }
        self.bump()?;
        let member = self.var()?;
        let at = if self.is_word("AT") {
            self.bump()?;
            Some(self.var()?)
        } else {
            None
        };
        self.expect_punct(")")?;
        self.changed = true;
        let n = self.fresh();
        let (u, m) = (format!("?{INTERNAL}u{n}"), format!("?{INTERNAL}m{n}"));
        let mut inner = format!("{u} <{}> {m} . {m} <{}{MEMBER}> {member}", seq::UNNEST, seq::NS);
        if let Some(at) = at {
            inner.push_str(&format!(" . {m} <{}{POSITION}> {at}", seq::NS));
        }
        Ok(format!("BIND ( {e} AS {u} ) LATERAL {{ {inner} }}"))
    }

    // -- triples ------------------------------------------------------------

    /// A term: a variable, an IRI, a literal, a blank node; `None` if none starts here.
    fn term(&mut self) -> R<Option<String>> {
        let Some(t) = self.peek().cloned() else { return Ok(None) };
        Ok(Some(match t.kind {
            Kind::Var | Kind::Iri | Kind::PName | Kind::Num | Kind::BNode => self.bump()?.text,
            Kind::Str => {
                let mut s = self.bump()?.text;
                if self.peek().is_some_and(|t| t.kind == Kind::Lang) {
                    s.push_str(&self.bump()?.text);
                } else if self.is_punct("^^") {
                    s.push_str(&self.bump()?.text);
                    s.push_str(&self.bump()?.text);
                }
                s
            }
            Kind::Word if ["true", "false", "a", "undef"].iter().any(|w| t.text.eq_ignore_ascii_case(w)) => self.bump()?.text,
            Kind::Punct if (t.text == "+" || t.text == "-") && self.peek_at(1).is_some_and(|n| n.kind == Kind::Num) => {
                let sign = self.bump()?.text;
                format!("{sign}{}", self.bump()?.text)
            }
            _ => return Ok(None),
        }))
    }

    /// `<<( s p o )>>` or `<< s p o ~ r >>`, copied with its parentheses balanced.
    fn quoted(&mut self) -> R<String> {
        let open = self.bump()?.text;
        let close = if open == "<<(" { ")>>" } else { ">>" };
        let mut out = vec![open];
        let mut depth = 1;
        while depth > 0 {
            let t = self.bump()?;
            if t.kind == Kind::Punct && (t.text == "<<(" || t.text == "<<") {
                depth += 1;
            } else if t.kind == Kind::Punct && (t.text == ")>>" || t.text == ">>") {
                depth -= 1;
            }
            let _ = close;
            out.push(t.text);
        }
        Ok(out.join(" "))
    }

    fn statement(&mut self) -> R<String> {
        let (subject, needs_properties) = if self.is_punct("(") {
            self.bump()?;
            (self.sequence(true)?, true)
        } else if self.is_punct("[") {
            (self.blank_node()?, false)
        } else if self.is_punct("<<(") || self.is_punct("<<") {
            (self.quoted()?, false)
        } else {
            (self.term()?.ok_or(Stop::Other)?, true)
        };
        let properties = self.properties()?;
        if needs_properties && properties.is_empty() {
            return Err(Stop::Other);
        }
        Ok(format!("{subject} {properties}"))
    }

    /// `[ ... ]` in a pattern.
    fn blank_node(&mut self) -> R<String> {
        self.expect_punct("[")?;
        let properties = self.properties()?;
        self.expect_punct("]")?;
        Ok(format!("[ {properties} ]"))
    }

    /// A property list: verbs and their objects; empty if none starts here.
    fn properties(&mut self) -> R<String> {
        let mut out = Vec::new();
        while let Some(verb) = self.verb()? {
            out.push(verb);
            out.push(self.object()?);
            while self.is_punct(",") {
                out.push(self.bump()?.text);
                out.push(self.object()?);
            }
            if !self.is_punct(";") {
                break;
            }
            while self.is_punct(";") {
                out.push(self.bump()?.text);
            }
        }
        Ok(out.join(" "))
    }

    fn verb(&mut self) -> R<Option<String>> {
        match self.peek() {
            Some(t) if t.kind == Kind::Var => Ok(Some(self.bump()?.text)),
            Some(t)
                if matches!(t.kind, Kind::Iri | Kind::PName)
                    || (t.kind == Kind::Word && t.text == "a")
                    || (t.kind == Kind::Punct && ["(", "^", "!"].contains(&t.text.as_str())) =>
            {
                self.path().map(Some)
            }
            _ => Ok(None),
        }
    }

    fn path(&mut self) -> R<String> {
        let mut out = vec![self.path_sequence()?];
        while self.is_punct("|") {
            out.push(self.bump()?.text);
            out.push(self.path_sequence()?);
        }
        Ok(out.join(" "))
    }

    fn path_sequence(&mut self) -> R<String> {
        let mut out = vec![self.path_element()?];
        while self.is_punct("/") {
            out.push(self.bump()?.text);
            out.push(self.path_element()?);
        }
        Ok(out.join(" "))
    }

    fn path_element(&mut self) -> R<String> {
        let mut out = Vec::new();
        if self.is_punct("^") {
            out.push(self.bump()?.text);
        }
        match self.peek() {
            Some(t) if matches!(t.kind, Kind::Iri | Kind::PName) || (t.kind == Kind::Word && t.text == "a") => out.push(self.bump()?.text),
            Some(t) if t.kind == Kind::Punct && t.text == "(" => {
                self.bump()?;
                let p = self.path()?;
                self.expect_punct(")")?;
                out.push(format!("( {p} )"));
            }
            Some(t) if t.kind == Kind::Punct && t.text == "!" => {
                out.push(self.bump()?.text);
                if self.is_punct("(") {
                    out.push(self.bump()?.text);
                    while !self.is_punct(")") {
                        out.push(self.bump()?.text);
                    }
                    out.push(self.bump()?.text);
                } else {
                    if self.is_punct("^") {
                        out.push(self.bump()?.text);
                    }
                    out.push(self.bump()?.text);
                }
            }
            _ => return Err(Stop::Other),
        }
        if self.is_punct("*") || self.is_punct("+") || self.is_punct("?") {
            out.push(self.bump()?.text);
        }
        Ok(out.join(""))
    }

    fn object(&mut self) -> R<String> {
        let mut out = vec![if self.is_punct("(") {
            self.bump()?;
            self.sequence(true)?
        } else if self.is_punct("[") {
            self.blank_node()?
        } else if self.is_punct("<<(") || self.is_punct("<<") {
            self.quoted()?
        } else {
            self.term()?.ok_or(Stop::Other)?
        }];
        // A reifier and an annotation.
        if self.is_punct("~") {
            out.push(self.bump()?.text);
            if let Some(t) = self.term()? {
                out.push(t);
            }
        }
        if self.is_punct("{|") {
            out.push(self.bump()?.text);
            out.push(self.properties()?);
            out.push(self.expect_punct("|}")?);
        }
        Ok(out.join(" "))
    }

    /// A sequence pattern, its `(` read: its markers, and what stands in its
    /// place - a variable for one standing in a triple (`top`), else the IRI
    /// that names its markers.
    fn sequence(&mut self, top: bool) -> R<String> {
        self.changed = true;
        let id = self.fresh();
        let name = ns(&format!("p{id}"));
        let mut i = 0;
        loop {
            let Some(t) = self.peek().cloned() else { return Err(Stop::Other) };
            let (kind, object) = match t.kind {
                Kind::Punct if t.text == ")" => {
                    self.bump()?;
                    break;
                }
                Kind::Gap => {
                    self.bump()?;
                    ("gap", ns("none"))
                }
                Kind::NamedGap => {
                    self.bump()?;
                    ("ngap", format!("?{}", &t.text[4..]))
                }
                Kind::Word if t.text.eq_ignore_ascii_case("undef") => {
                    self.bump()?;
                    ("undef", ns("none"))
                }
                Kind::Punct if t.text == "(" => {
                    self.bump()?;
                    ("nest", self.sequence(false)?)
                }
                Kind::Punct if t.text == "[" => {
                    self.bump()?;
                    let v = format!("?{INTERNAL}b{}", self.fresh());
                    let properties = self.properties()?;
                    self.expect_punct("]")?;
                    if !properties.is_empty() {
                        self.markers.push(format!("{v} {properties}"));
                    }
                    ("v", v)
                }
                Kind::Punct if t.text == "<<(" || t.text == "<<" => ("v", self.quoted()?),
                _ => ("v", self.term()?.ok_or(Stop::Other)?),
            };
            self.markers.push(format!("{name} {} {object}", ns(&format!("{kind}{i}"))));
            i += 1;
        }
        self.markers.push(format!("{name} {} {i}", ns("len")));
        if top {
            let v = format!("?{INTERNAL}q{id}");
            self.markers.push(format!("{v} {} {name}", ns("match")));
            Ok(v)
        } else {
            Ok(name)
        }
    }

    // -- templates ----------------------------------------------------------

    fn template(&mut self) -> R<String> {
        let mut out = Vec::new();
        loop {
            if self.is_punct("}") {
                self.bump()?;
                break;
            }
            if self.is_punct(".") {
                out.push(self.bump()?.text);
                continue;
            }
            let subject = if self.is_punct("[") {
                self.bump()?;
                let p = self.template_properties()?;
                self.expect_punct("]")?;
                format!("[ {p} ]")
            } else if self.is_punct("<<(") || self.is_punct("<<") {
                self.quoted()?
            } else if self.is_punct("(") {
                self.bump()?;
                self.template_sequence_var()?
            } else {
                self.term()?.ok_or(Stop::Other)?
            };
            out.push(format!("{subject} {}", self.template_properties()?));
        }
        Ok(out.join(" "))
    }

    fn template_properties(&mut self) -> R<String> {
        let mut out = Vec::new();
        while let Some(verb) = self.verb()? {
            out.push(verb);
            out.push(self.template_object()?);
            while self.is_punct(",") {
                out.push(self.bump()?.text);
                out.push(self.template_object()?);
            }
            if !self.is_punct(";") {
                break;
            }
            while self.is_punct(";") {
                out.push(self.bump()?.text);
            }
        }
        Ok(out.join(" "))
    }

    fn template_object(&mut self) -> R<String> {
        if self.is_punct("(") {
            self.bump()?;
            self.template_sequence_var()
        } else if self.is_punct("[") {
            self.bump()?;
            let p = self.template_properties()?;
            self.expect_punct("]")?;
            Ok(format!("[ {p} ]"))
        } else if self.is_punct("<<(") || self.is_punct("<<") {
            self.quoted()
        } else {
            self.term()?.ok_or(Stop::Other)
        }
    }

    /// A template's sequence, its `(` read: the variable a `BIND` of the
    /// `WHERE` clause gives it.
    fn template_sequence_var(&mut self) -> R<String> {
        let e = self.template_sequence()?;
        let v = format!("?{INTERNAL}t{}", self.fresh());
        self.binds.push(format!("BIND ( {e} AS {v} )"));
        Ok(v)
    }

    /// A template's sequence, its `(` read, as a `SEQ(...)` call: an unbound
    /// variable is a slot.
    fn template_sequence(&mut self) -> R<String> {
        self.changed = true;
        let mut args = Vec::new();
        loop {
            let Some(t) = self.peek().cloned() else { return Err(Stop::Other) };
            args.push(match t.kind {
                Kind::Punct if t.text == ")" => {
                    self.bump()?;
                    break;
                }
                Kind::Gap | Kind::NamedGap => {
                    return Err(Stop::Array("a gap is a pattern: a template builds a sequence and may not hold one".into()));
                }
                Kind::Word if t.text.eq_ignore_ascii_case("undef") => {
                    self.bump()?;
                    format!("<{}>", seq::UNDEF)
                }
                Kind::Punct if t.text == "(" => {
                    self.bump()?;
                    self.template_sequence()?
                }
                Kind::Punct if t.text == "[" => {
                    self.bump()?;
                    self.expect_punct("]")?;
                    "BNODE()".to_owned()
                }
                Kind::Var => {
                    let v = self.bump()?.text;
                    format!("COALESCE({v} , <{}>)", seq::UNDEF)
                }
                Kind::BNode => {
                    let label = self.bump()?.text;
                    format!("BNODE(\"{}\")", &label[2..])
                }
                Kind::Punct if t.text == "<<(" || t.text == "<<" => self.quoted()?,
                _ => self.term()?.ok_or(Stop::Other)?,
            });
        }
        Ok(call(seq::MAKE, &args))
    }

    // -- expressions ----------------------------------------------------------

    fn expression(&mut self) -> R<String> {
        let mut out = self.and()?;
        while self.is_punct("||") {
            self.bump()?;
            out = format!("{out} || {}", self.and()?);
        }
        Ok(out)
    }

    fn and(&mut self) -> R<String> {
        let mut out = self.relational()?;
        while self.is_punct("&&") {
            self.bump()?;
            out = format!("{out} && {}", self.relational()?);
        }
        Ok(out)
    }

    fn relational(&mut self) -> R<String> {
        let left = self.additive()?;
        if ["=", "!=", "<", ">", "<=", ">="].iter().any(|p| self.is_punct(p)) {
            let op = self.bump()?.text;
            return Ok(format!("{left} {op} {}", self.additive()?));
        }
        let negated = self.is_word("NOT") && self.peek_at(1).is_some_and(|t| t.kind == Kind::Word && t.text.eq_ignore_ascii_case("IN"));
        if negated || self.is_word("IN") {
            let mut words = vec![self.bump()?.text];
            if negated {
                words.push(self.bump()?.text);
            }
            if self.is_punct("(") {
                // A list: SPARQL's own IN.
                self.bump()?;
                let mut items = Vec::new();
                while !self.is_punct(")") {
                    items.push(self.expression()?);
                    if self.is_punct(",") {
                        self.bump()?;
                    }
                }
                self.bump()?;
                return Ok(format!("{left} {} ( {} )", words.join(" "), items.join(" , ")));
            }
            self.changed = true;
            let member = call(seq::IN, &[left, self.additive()?]);
            return Ok(if negated { format!("! {member}") } else { member });
        }
        Ok(left)
    }

    fn additive(&mut self) -> R<String> {
        let mut out = self.multiplicative()?;
        while self.is_punct("+") || self.is_punct("-") {
            let op = self.bump()?.text;
            out = format!("{out} {op} {}", self.multiplicative()?);
        }
        Ok(out)
    }

    fn multiplicative(&mut self) -> R<String> {
        let mut out = self.unary()?;
        while self.is_punct("*") || self.is_punct("/") {
            let op = self.bump()?.text;
            out = format!("{out} {op} {}", self.unary()?);
        }
        Ok(out)
    }

    fn unary(&mut self) -> R<String> {
        if self.is_punct("!") || self.is_punct("+") || self.is_punct("-") {
            let op = self.bump()?.text;
            return Ok(format!("{op} {}", self.unary()?));
        }
        let mut base = self.primary()?;
        // Indexes and slices: s[i], s[m...n], s[m...], s[...n].
        while self.is_punct("[") {
            self.bump()?;
            self.changed = true;
            let open = format!("<{}>", seq::OPEN);
            let first =
                if self.peek().is_some_and(|t| matches!(t.kind, Kind::Gap | Kind::NamedGap)) { None } else { Some(self.expression()?) };
            if let Some(t) = self.peek().cloned().filter(|t| matches!(t.kind, Kind::Gap | Kind::NamedGap)) {
                self.bump()?;
                let second = if t.kind == Kind::NamedGap {
                    let v = format!("?{}", &t.text[4..]);
                    Some(self.continue_expression(v)?)
                } else if self.is_punct("]") {
                    None
                } else {
                    Some(self.expression()?)
                };
                if first.is_none() && second.is_none() {
                    return Err(Stop::Array("a slice needs at least one end".into()));
                }
                self.expect_punct("]")?;
                base = call(seq::SLICE, &[base, first.unwrap_or_else(|| open.clone()), second.unwrap_or(open)]);
            } else {
                let index = first.ok_or(Stop::Other)?;
                self.expect_punct("]")?;
                base = call(seq::AT, &[base, index]);
            }
        }
        Ok(base)
    }

    /// The rest of an expression whose first operand, `first`, was read already.
    fn continue_expression(&mut self, first: String) -> R<String> {
        let mut out = first;
        while ["+", "-", "*", "/"].iter().any(|p| self.is_punct(p)) {
            let op = self.bump()?.text;
            out = format!("{out} {op} {}", self.multiplicative()?);
        }
        Ok(out)
    }

    fn arguments(&mut self) -> R<Vec<String>> {
        self.expect_punct("(")?;
        let mut args = Vec::new();
        while !self.is_punct(")") {
            args.push(self.expression()?);
            if self.is_punct(",") {
                self.bump()?;
            } else if !self.is_punct(")") {
                return Err(Stop::Other);
            }
        }
        self.bump()?;
        Ok(args)
    }

    fn primary(&mut self) -> R<String> {
        let Some(t) = self.peek().cloned() else { return Err(Stop::Other) };
        match t.kind {
            Kind::Punct if t.text == "(" => {
                self.bump()?;
                let e = self.expression()?;
                self.expect_punct(")")?;
                Ok(format!("( {e} )"))
            }
            Kind::Punct if t.text == "<<(" || t.text == "<<" => self.quoted(),
            Kind::Var | Kind::Num | Kind::Str => self.term()?.ok_or(Stop::Other),
            Kind::Iri | Kind::PName => {
                let name = self.bump()?.text;
                if !self.is_punct("(") {
                    return Ok(name);
                }
                // A function call; a custom aggregate may take DISTINCT.
                self.bump()?;
                let mut out = vec![name, "(".to_owned()];
                if self.is_word("DISTINCT") {
                    out.push(self.bump()?.text);
                }
                let mut args = Vec::new();
                while !self.is_punct(")") {
                    args.push(self.expression()?);
                    if self.is_punct(",") {
                        self.bump()?;
                    }
                }
                self.bump()?;
                out.push(args.join(" , "));
                out.push(")".to_owned());
                Ok(out.join(" "))
            }
            Kind::Word => self.builtin(&t.text),
            _ => Err(Stop::Other),
        }
    }

    fn builtin(&mut self, word: &str) -> R<String> {
        let upper = word.to_ascii_uppercase();
        match upper.as_str() {
            "TRUE" | "FALSE" => Ok(self.bump()?.text),
            "SEQ" => {
                self.bump()?;
                self.changed = true;
                self.expect_punct("(")?;
                let mut args = Vec::new();
                while !self.is_punct(")") {
                    if self.is_word("undef") {
                        self.bump()?;
                        args.push(format!("<{}>", seq::UNDEF));
                    } else {
                        let start = self.pos;
                        let e = self.expression()?;
                        // A variable alone: unbound, it is a slot.
                        let bare = self.pos == start + 1 && self.toks[start].kind == Kind::Var;
                        args.push(if bare { format!("COALESCE({e} , <{}>)", seq::UNDEF) } else { e });
                    }
                    if self.is_punct(",") {
                        self.bump()?;
                    } else if !self.is_punct(")") {
                        return Err(Stop::Other);
                    }
                }
                self.bump()?;
                Ok(call(seq::MAKE, &args))
            }
            "SEQLEN" | "ISSEQ" => {
                self.bump()?;
                self.changed = true;
                let args = self.arguments()?;
                Ok(call(if upper == "SEQLEN" { seq::LEN } else { seq::IS }, &args))
            }
            "EXISTS" => {
                let w = self.bump()?.text;
                Ok(format!("{w} {}", self.group()?))
            }
            "NOT" => {
                let not = self.bump()?.text;
                let exists = self.expect_word("EXISTS")?;
                Ok(format!("{not} {exists} {}", self.group()?))
            }
            "COUNT" | "SUM" | "MIN" | "MAX" | "AVG" | "SAMPLE" | "GROUP_CONCAT" => {
                let name = self.bump()?.text;
                self.expect_punct("(")?;
                let mut out = vec![format!("{name}(")];
                if self.is_word("DISTINCT") {
                    out.push(self.bump()?.text);
                }
                if self.is_punct("*") {
                    out.push(self.bump()?.text);
                } else {
                    out.push(self.expression()?);
                }
                if self.is_punct(";") {
                    out.push(self.bump()?.text);
                    out.push(self.expect_word("SEPARATOR")?);
                    out.push(self.expect_punct("=")?);
                    out.push(self.term()?.ok_or(Stop::Other)?);
                }
                out.push(self.expect_punct(")")?);
                Ok(out.join(" "))
            }
            _ if self.peek_at(1).is_some_and(|t| t.kind == Kind::Punct && t.text == "(") => {
                let name = self.bump()?.text;
                let args = self.arguments()?;
                Ok(format!("{name}({})", args.join(" , ")))
            }
            _ => Err(Stop::Other),
        }
    }
}

// ---------------------------------------------------------------------------
// The algebra

/// Completes a translated query: takes the markers of its sequence patterns
/// out and joins each pattern's matches in, hides the variables the
/// translation added, and makes `=`, `!=` and `sameTerm` compare sequences
/// when `sequences` (the store holds some, or the query makes them). Returns
/// the patterns, by the number their reserved predicate carries.
pub(super) fn finish(query: &mut Query, sequences: bool) -> Result<Vec<Pattern>> {
    let bound = walk::bindings(walk::pattern_of(query));
    let mut f = Finisher { patterns: Vec::new(), wrap: sequences, copies: walk::Copies::of_a_query(), bound };
    match query {
        Query::Select { pattern, .. } | Query::Ask { pattern, .. } | Query::Describe { pattern, .. } => f.pattern(pattern)?,
        Query::Construct { template, pattern, .. } => {
            template.retain(|t| !is_marker(t));
            // The template reads what the pattern binds, a template's sequence among it.
            match pattern {
                GraphPattern::Project { inner, .. } => f.pattern(inner.as_mut())?,
                other => f.pattern(other)?,
            }
        }
    }
    Ok(f.patterns)
}

/// A `CONSTRUCT`'s template without the markers of sequence patterns, and
/// its pattern without the projection around it, which would hide the
/// variables a template's sequences are bound to: what the template is
/// filled in from (see `BeakGraph::construct`).
pub(super) fn construct_parts(template: &mut Vec<TriplePattern>, pattern: GraphPattern) -> GraphPattern {
    template.retain(|t| !is_marker(t));
    match pattern {
        GraphPattern::Project { inner, .. } => *inner,
        other => other,
    }
}

fn custom(name: &str, args: Vec<Expression>) -> Expression {
    Expression::FunctionCall(Function::Custom(ox::NamedNode::new_unchecked(name)), args)
}

fn constant(e: &Expression) -> bool {
    matches!(e, Expression::Literal(_) | Expression::NamedNode(_))
}

/// Whether `spareval`'s `a = b` will do where values may be sequences: neither
/// is one; or one is an IRI, which it says no sequence is, or, where an error is
/// as good as false (`condition`), any constant.
fn settled(a: &Expression, b: &Expression, condition: bool) -> bool {
    let either = |f: &dyn Fn(&Expression) -> bool| f(a) || f(b);
    (never_sequence(a) && never_sequence(b)) || either(&|x| matches!(x, Expression::NamedNode(_))) || (condition && either(&constant))
}

/// Whether `e` is no sequence, whatever its variables are: a comparison, a
/// number computed, what a function of SPARQL's own gives.
fn never_sequence(e: &Expression) -> bool {
    match e {
        Expression::NamedNode(_)
        | Expression::Literal(_)
        | Expression::Or(..)
        | Expression::And(..)
        | Expression::Equal(..)
        | Expression::SameTerm(..)
        | Expression::Greater(..)
        | Expression::GreaterOrEqual(..)
        | Expression::Less(..)
        | Expression::LessOrEqual(..)
        | Expression::In(..)
        | Expression::Add(..)
        | Expression::Subtract(..)
        | Expression::Multiply(..)
        | Expression::Divide(..)
        | Expression::UnaryPlus(_)
        | Expression::UnaryMinus(_)
        | Expression::Not(_)
        | Expression::Exists(_)
        | Expression::Bound(_) => true,
        Expression::If(_, then, otherwise) => never_sequence(then) && never_sequence(otherwise),
        // A comparison rewritten, and what reads a term.
        Expression::Coalesce(list) => list.iter().all(never_sequence),
        Expression::FunctionCall(Function::Custom(f), _) => {
            let name = f.as_str();
            seq::gives_plain(name) || super::stored::gives_plain(name) || super::stored::gives_field(name) || super::stored::casts(name)
        }
        Expression::FunctionCall(f, _) => matches!(f, Function::StrDt | Function::Now) || walk::gives_plain(f),
        Expression::Variable(_) => false,
    }
}

/// Whether `query` makes or reads sequences: its functions, or a pattern.
pub(super) fn uses_sequences(query: &Query) -> bool {
    let text = format!("{query}");
    text.contains(seq::NS) || text.contains(seq::FUNCTIONS)
}

/// Whether `t` is a marker of a sequence pattern: not one of the reserved
/// predicates the dataset answers, which share the namespace.
pub(super) fn is_marker(t: &TriplePattern) -> bool {
    matches!(&t.predicate, NamedNodePattern::NamedNode(n)
        if n.as_str().starts_with(seq::NS) && n.as_str() != seq::UNNEST && !n.as_str().starts_with(seq::MATCH))
}

/// The triple that gives an `UNNEST`'s members.
fn is_unnest(t: &TriplePattern) -> bool {
    matches!(&t.predicate, NamedNodePattern::NamedNode(n) if n.as_str() == seq::UNNEST)
}

fn is_internal(v: &Variable) -> bool {
    v.as_str().starts_with(INTERNAL)
}

struct Finisher {
    patterns: Vec<Pattern>,
    wrap: bool,
    copies: walk::Copies,
    /// How many places in the query bind each variable.
    bound: HashMap<Variable, usize>,
}

/// A marker element, before it is resolved.
enum Raw {
    Value(TermPattern),
    Gap(Option<Variable>),
    Undef,
    Nested(String),
}

impl Finisher {
    fn pattern(&mut self, p: &mut GraphPattern) -> Result<()> {
        match p {
            GraphPattern::Bgp { patterns } => {
                if patterns.iter().any(is_unnest) {
                    *p = self.unnest(patterns)?;
                } else if patterns.iter().any(is_marker) {
                    *p = self.bgp(std::mem::take(patterns))?;
                }
            }
            GraphPattern::Path { .. } | GraphPattern::Values { .. } => {}
            GraphPattern::Join { left, right }
            | GraphPattern::Union { left, right }
            | GraphPattern::Minus { left, right }
            | GraphPattern::Lateral { left, right } => {
                self.pattern(left)?;
                self.pattern(right)?;
            }
            GraphPattern::LeftJoin { left, right, expression } => {
                self.pattern(left)?;
                self.pattern(right)?;
                if let Some(e) = expression {
                    self.expression(e, true)?;
                }
            }
            GraphPattern::Filter { expr, inner } => {
                self.expression(expr, true)?;
                self.pattern(inner)?;
            }
            GraphPattern::Graph { inner, .. }
            | GraphPattern::Distinct { inner }
            | GraphPattern::Reduced { inner }
            | GraphPattern::Slice { inner, .. }
            | GraphPattern::Service { inner, .. } => self.pattern(inner)?,
            GraphPattern::Extend { inner, expression, .. } => {
                self.pattern(inner)?;
                self.expression(expression, false)?;
            }
            GraphPattern::OrderBy { inner, expression } => {
                self.pattern(inner)?;
                for o in expression {
                    match o {
                        OrderExpression::Asc(e) | OrderExpression::Desc(e) => self.expression(e, false)?,
                    }
                }
            }
            GraphPattern::Project { inner, variables } => {
                variables.retain(|v| !is_internal(v));
                self.pattern(inner)?;
            }
            GraphPattern::Group { inner, variables, aggregates } => {
                variables.retain(|v| !is_internal(v));
                self.pattern(inner)?;
                for (_, a) in aggregates {
                    if let AggregateExpression::FunctionCall { expr, .. } = a {
                        self.expression(expr, false)?;
                    }
                }
            }
        }
        Ok(())
    }

    /// `e`, its comparisons made to compare sequences; `condition` where only its
    /// being true counts, a filter's or a part of its `&&` and `||`: an error
    /// there is as good as false.
    fn expression(&mut self, e: &mut Expression, condition: bool) -> Result<()> {
        match e {
            Expression::Exists(p) => self.pattern(p)?,
            Expression::Or(a, b) | Expression::And(a, b) => {
                self.expression(a, condition)?;
                self.expression(b, condition)?;
            }
            Expression::Greater(a, b)
            | Expression::GreaterOrEqual(a, b)
            | Expression::Less(a, b)
            | Expression::LessOrEqual(a, b)
            | Expression::Add(a, b)
            | Expression::Subtract(a, b)
            | Expression::Multiply(a, b)
            | Expression::Divide(a, b) => {
                self.expression(a, false)?;
                self.expression(b, false)?;
            }
            Expression::Equal(a, b) => {
                self.expression(a, false)?;
                self.expression(b, false)?;
                if self.wrap && !settled(a, b, condition) {
                    *e = self.equal(a, b)?;
                }
            }
            Expression::SameTerm(a, b) => {
                self.expression(a, false)?;
                self.expression(b, false)?;
                if self.wrap && !constant(a) && !constant(b) && !(never_sequence(a) && never_sequence(b)) {
                    if !self.copies.take(a) || !self.copies.take(b) {
                        return Err(walk::Copies::refused());
                    }
                    let args = vec![(**a).clone(), (**b).clone()];
                    // A sequence compared: by its elements; anything else as before.
                    *e =
                        Expression::If(Box::new(custom(seq::EITHER, args.clone())), Box::new(custom(seq::SAME, args)), Box::new(e.clone()));
                }
            }
            Expression::In(a, list) => {
                self.expression(a, false)?;
                for x in list.iter_mut() {
                    self.expression(x, false)?;
                }
                if self.wrap && !list.iter().all(|x| settled(a, x, condition)) {
                    *e = self.one_of(a, std::mem::take(list), condition)?;
                }
            }
            Expression::UnaryPlus(a) | Expression::UnaryMinus(a) | Expression::Not(a) => self.expression(a, false)?,
            Expression::If(a, b, c) => {
                self.expression(a, false)?;
                self.expression(b, false)?;
                self.expression(c, false)?;
            }
            Expression::Coalesce(list) => {
                for x in list {
                    self.expression(x, false)?;
                }
            }
            Expression::FunctionCall(f, list) => {
                for x in list.iter_mut() {
                    self.expression(x, false)?;
                }
                // A sequence is a literal to spareval.
                let own = match f {
                    Function::IsLiteral => seq::LITERAL,
                    Function::Lang => seq::TERM,
                    _ => return Ok(()),
                };
                if self.wrap && !list.iter().all(never_sequence) {
                    let args = std::mem::take(list);
                    let read = Expression::FunctionCall(Function::Custom(ox::NamedNode::new_unchecked(own)), args);
                    *e = if own == seq::TERM { Expression::FunctionCall(Function::Lang, vec![read]) } else { read };
                }
            }
            Expression::NamedNode(_) | Expression::Literal(_) | Expression::Variable(_) | Expression::Bound(_) => {}
        }
        Ok(())
    }

    /// `a = b`, either of which may be a sequence: `spareval`'s own, and where that
    /// is an error, as it is of a sequence and another literal, [`seq::EQ`].
    fn equal(&mut self, a: &mut Expression, b: &mut Expression) -> Result<Expression> {
        if !self.copies.take(a) || !self.copies.take(b) {
            return Err(walk::Copies::refused());
        }
        let own = Expression::Equal(Box::new(a.clone()), Box::new(b.clone()));
        Ok(Expression::Coalesce(vec![own, custom(seq::EQ, vec![a.clone(), b.clone()])]))
    }

    /// `a IN (list)`, some of it perhaps a sequence: `a = x || ...` of those, as
    /// SPARQL has it, and an `IN` of the others.
    fn one_of(&mut self, a: &mut Expression, list: Vec<Expression>, condition: bool) -> Result<Expression> {
        let (constants, others): (Vec<_>, Vec<_>) = list.into_iter().partition(|x| constant(x) || settled(a, x, condition));
        let mut any = Vec::new();
        if !constants.is_empty() {
            // A literal a sequence is compared with, all of them alike: none is one.
            let literal = constants.iter().find(|x| !settled(a, x, condition)).cloned();
            if !self.copies.take(a) {
                return Err(walk::Copies::refused());
            }
            let own = Expression::In(Box::new(a.clone()), constants);
            any.push(match literal {
                Some(l) => Expression::Coalesce(vec![own, custom(seq::EQ, vec![a.clone(), l])]),
                None => own,
            });
        }
        for mut x in others {
            any.push(self.equal(a, &mut x)?);
        }
        // Halved, not one within the other: a list may be as long as a query.
        while any.len() > 1 {
            let mut pairs = Vec::with_capacity(any.len().div_ceil(2));
            let mut rest = any.into_iter();
            while let Some(left) = rest.next() {
                pairs.push(match rest.next() {
                    Some(right) => Expression::Or(Box::new(left), Box::new(right)),
                    None => left,
                });
            }
            any = pairs;
        }
        Ok(any.pop().unwrap_or_else(|| Expression::Literal(ox::Literal::from(false))))
    }

    /// An `UNNEST`'s pattern: a row for each member, what its markers name bound to
    /// the member - an empty slot leaves it unbound - and to its position. A `BIND`
    /// sets its variable whatever it has, and the row the pattern is evaluated for,
    /// from either side of a join or from around an `EXISTS`, may have a value for
    /// one that is bound elsewhere too: a projection around it joins with that value,
    /// as every pattern does.
    fn unnest(&self, patterns: &[TriplePattern]) -> Result<GraphPattern> {
        let (mut members, mut named) = (None, [None, None]);
        for t in patterns {
            let (NamedNodePattern::NamedNode(p), TermPattern::Variable(v)) = (&t.predicate, &t.object) else { return Err(marker_error()) };
            match p.as_str().strip_prefix(seq::NS) {
                Some(MEMBER) => named[0] = Some(v.clone()),
                Some(POSITION) => named[1] = Some(v.clone()),
                _ => members = Some((t, v)),
            }
        }
        let Some((triple, row)) = members else { return Err(marker_error()) };
        let TermPattern::Variable(sequence) = &triple.subject else { return Err(marker_error()) };
        let bind = |inner: GraphPattern, place: usize, variable: &Variable| GraphPattern::Extend {
            inner: Box::new(inner),
            variable: variable.clone(),
            expression: Expression::FunctionCall(
                Function::Custom(ox::NamedNode::new_unchecked(seq::GET)),
                vec![Expression::Variable(row.clone()), Expression::Literal(ox::Literal::from(place as i64 + 1))],
            ),
        };
        let project = |inner: GraphPattern, variables: Vec<Variable>| GraphPattern::Project { inner: Box::new(inner), variables };
        let all = GraphPattern::Bgp { patterns: vec![triple.clone()] };
        let [Some(member), position] = named else { return Err(marker_error()) };
        // The member and the position under one name: the rows where they are the same.
        if position.as_ref() == Some(&member) {
            let members = project(bind(all, 0, &member), vec![sequence.clone(), row.clone(), member.clone()]);
            let positions = project(bind(GraphPattern::default(), 1, &member), vec![row.clone(), member]);
            return Ok(GraphPattern::Lateral { left: Box::new(members), right: Box::new(positions) });
        }
        let elsewhere = [Some(&member), position.as_ref()].into_iter().flatten().any(|v| self.bound.get(v).is_some_and(|n| *n > 1));
        let mut bound = bind(all, 0, &member);
        if let Some(position) = &position {
            bound = bind(bound, 1, position);
        }
        if !elsewhere {
            return Ok(bound);
        }
        Ok(project(bound, [Some(sequence.clone()), Some(member), position].into_iter().flatten().collect()))
    }

    /// A basic graph pattern with markers: its triples, joined with each of
    /// its sequence patterns' matches.
    fn bgp(&mut self, patterns: Vec<TriplePattern>) -> Result<GraphPattern> {
        // A blank node of the pattern is a variable, here as in spareval:
        // named so that its occurrences in and out of a sequence pattern meet.
        let patterns: Vec<TriplePattern> = patterns.into_iter().map(blank_nodes_to_variables).collect();
        let (markers, real): (Vec<_>, Vec<_>) = patterns.into_iter().partition(is_marker);
        let mut raws: HashMap<String, (usize, BTreeMap<usize, Raw>)> = HashMap::new();
        let mut links: Vec<(Variable, String)> = Vec::new();
        for m in markers {
            let NamedNodePattern::NamedNode(predicate) = &m.predicate else { unreachable!("a marker's predicate is an IRI") };
            let local = &predicate.as_str()[seq::NS.len()..];
            let subject = match &m.subject {
                TermPattern::NamedNode(n) => n.as_str().to_owned(),
                TermPattern::Variable(v) if local == "match" => {
                    let TermPattern::NamedNode(p) = &m.object else { return Err(marker_error()) };
                    links.push((v.clone(), p.as_str().to_owned()));
                    continue;
                }
                _ => return Err(marker_error()),
            };
            let entry = raws.entry(subject).or_insert_with(|| (0, BTreeMap::new()));
            if local == "len" {
                let TermPattern::Literal(l) = &m.object else { return Err(marker_error()) };
                entry.0 = l.value().parse().map_err(|_| marker_error())?;
                continue;
            }
            let split = local.find(|c: char| c.is_ascii_digit()).ok_or_else(marker_error)?;
            let (kind, index) = (&local[..split], local[split..].parse::<usize>().map_err(|_| marker_error())?);
            let raw = match (kind, &m.object) {
                ("v", object) => Raw::Value(object.clone()),
                ("gap", _) => Raw::Gap(None),
                ("ngap", TermPattern::Variable(v)) => Raw::Gap(Some(v.clone())),
                ("undef", _) => Raw::Undef,
                ("nest", TermPattern::NamedNode(n)) => Raw::Nested(n.as_str().to_owned()),
                _ => return Err(marker_error()),
            };
            entry.1.insert(index, raw);
        }
        // The variables of the pattern's own triples, which a match may share.
        let mut shared: Vec<Variable> = Vec::new();
        for t in &real {
            for term in [&t.subject, &t.object] {
                collect_variables(term, &mut shared);
            }
            if let NamedNodePattern::Variable(v) = &t.predicate {
                shared.push(v.clone());
            }
        }
        let some_triple = !real.is_empty();
        let mut result = GraphPattern::Bgp { patterns: real };
        for (q, name) in links {
            let mut variables = Vec::new();
            let elements = resolve(&raws, &name, &mut variables)?;
            let k = self.patterns.len();
            self.patterns.push(Pattern { elements, variables: variables.len() });
            let m = Variable::new_unchecked(format!("{INTERNAL}m{k}"));
            let mut inner = GraphPattern::Bgp {
                patterns: vec![TriplePattern {
                    subject: q.clone().into(),
                    predicate: ox::NamedNode::new_unchecked(format!("{}{k}", seq::MATCH)).into(),
                    object: m.clone().into(),
                }],
            };
            for (i, v) in variables.iter().enumerate() {
                inner = GraphPattern::Extend {
                    inner: Box::new(inner),
                    variable: v.clone(),
                    expression: Expression::FunctionCall(
                        Function::Custom(ox::NamedNode::new_unchecked(seq::GET)),
                        vec![Expression::Variable(m.clone()), Expression::Literal(ox::Literal::from(i as i64 + 1))],
                    ),
                };
            }
            // A match whose variables the triples do not bind can be taken laterally:
            // for each row, the one sequence it names. One that shares them is joined,
            // so that a value bound there meets a slot as a join meets it (rdf-undef §3).
            let lateral = some_triple && variables.iter().all(|v| !shared.contains(v));
            let mut keep = vec![q];
            keep.extend(variables);
            let right = Box::new(GraphPattern::Project { inner: Box::new(inner), variables: keep });
            result = if lateral {
                GraphPattern::Lateral { left: Box::new(result), right }
            } else {
                GraphPattern::Join { left: Box::new(result), right }
            };
        }
        Ok(result)
    }
}

fn collect_variables(term: &TermPattern, out: &mut Vec<Variable>) {
    match term {
        TermPattern::Variable(v) => out.push(v.clone()),
        TermPattern::Triple(t) => {
            collect_variables(&t.subject, out);
            if let NamedNodePattern::Variable(v) = &t.predicate {
                out.push(v.clone());
            }
            collect_variables(&t.object, out);
        }
        _ => {}
    }
}

fn marker_error() -> Error {
    Error::Query("a sequence pattern's translation is damaged".into())
}

/// The elements of the sequence pattern named `name`, each variable given a
/// place in its matches in the order it is met.
fn resolve(raws: &HashMap<String, (usize, BTreeMap<usize, Raw>)>, name: &str, variables: &mut Vec<Variable>) -> Result<Vec<Element>> {
    let (len, elements) = raws.get(name).ok_or_else(marker_error)?;
    if elements.len() != *len || elements.keys().enumerate().any(|(i, k)| i != *k) {
        return Err(marker_error());
    }
    let mut place = |v: &Variable, variables: &mut Vec<Variable>| match variables.iter().position(|w| w == v) {
        Some(i) => i,
        None => {
            variables.push(v.clone());
            variables.len() - 1
        }
    };
    let mut out = Vec::with_capacity(*len);
    for raw in elements.values() {
        out.push(match raw {
            Raw::Value(t) => value_element(t, variables, &mut place),
            Raw::Gap(v) => Element::Gap(v.as_ref().map(|v| place(v, variables))),
            Raw::Undef => Element::Undef,
            Raw::Nested(inner) => Element::Sequence(resolve(raws, inner, variables)?),
        });
    }
    Ok(out)
}

fn value_element(
    t: &TermPattern,
    variables: &mut Vec<Variable>,
    place: &mut impl FnMut(&Variable, &mut Vec<Variable>) -> usize,
) -> Element {
    match t {
        TermPattern::Variable(v) => Element::Variable(place(v, variables)),
        TermPattern::NamedNode(n) => Element::Constant(n.clone().into()),
        TermPattern::Literal(l) => Element::Constant(l.clone().into()),
        TermPattern::BlankNode(b) => Element::Variable(place(&Variable::new_unchecked(format!("{INTERNAL}bn{}", b.as_str())), variables)),
        TermPattern::Triple(tp) => {
            let predicate = match &tp.predicate {
                NamedNodePattern::NamedNode(n) => Element::Constant(n.clone().into()),
                NamedNodePattern::Variable(v) => Element::Variable(place(v, variables)),
            };
            Element::Triple(Box::new([
                value_element(&tp.subject, variables, place),
                predicate,
                value_element(&tp.object, variables, place),
            ]))
        }
    }
}

fn blank_nodes_to_variables(t: TriplePattern) -> TriplePattern {
    fn term(t: TermPattern) -> TermPattern {
        match t {
            TermPattern::BlankNode(b) => Variable::new_unchecked(format!("{INTERNAL}bn{}", b.as_str())).into(),
            TermPattern::Triple(tp) => TermPattern::Triple(Box::new(blank_nodes_to_variables(*tp))),
            other => other,
        }
    }
    TriplePattern { subject: term(t.subject), predicate: t.predicate, object: term(t.object) }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn kinds(text: &str) -> Vec<(Kind, String)> {
        lex(text).unwrap().into_iter().map(|t| (t.kind, t.text)).collect()
    }

    /// A name's combining characters, and the escapes of an IRI (both of them in the W3C's tests).
    #[test]
    fn what_the_grammar_allows_in_a_name_and_an_iri_lexes() {
        assert_eq!(
            kinds("HR:resume\u{301} ?x\u{203f}y <http://e/\\u0061\\U00000062> ?a<?b"),
            [
                (Kind::PName, "HR:resume\u{301}".to_owned()),
                (Kind::Var, "?x\u{203f}y".to_owned()),
                (Kind::Iri, "<http://e/\\u0061\\U00000062>".to_owned()),
                (Kind::Var, "?a".to_owned()),
                (Kind::Punct, "<".to_owned()),
                (Kind::Var, "?b".to_owned()),
            ]
        );
        assert!(lex("<http://e/\\x>").is_err());
    }

    #[test]
    fn gaps_and_names_lex_apart() {
        assert_eq!(
            kinds("( 1... :a... :a...b ...?x ... ?y )"),
            [
                (Kind::Punct, "(".into()),
                (Kind::Num, "1".into()),
                (Kind::Gap, "...".into()),
                (Kind::PName, ":a".into()),
                (Kind::Gap, "...".into()),
                (Kind::PName, ":a...b".into()),
                (Kind::NamedGap, "...?x".into()),
                (Kind::Gap, "...".into()),
                (Kind::Var, "?y".into()),
                (Kind::Punct, ")".into()),
            ]
        );
        assert_eq!(kinds("?x<?a&&?b>?y")[1], (Kind::Iri, "<?a&&?b>".into()));
        assert_eq!(kinds("undef:s")[0], (Kind::PName, "undef:s".into()));
    }

    #[test]
    fn a_query_without_sequences_is_left_alone() {
        assert_eq!(translate("SELECT * WHERE { ?s ?p ?o FILTER(?o IN (1, 2)) }").unwrap(), None);
        assert_eq!(translate("PREFIX : <http://e/> SELECT ?x { VALUES (?x ?y) { (1 2) (UNDEF 3) } }").unwrap(), None);
    }

    #[test]
    fn what_a_translation_refuses() {
        for bad in [
            "CONSTRUCT { ?s <http://e/p> ( ?a ... ) } WHERE { ?s <http://e/p> ?a }",
            "SELECT * { ?s <http://e/p> ?o BIND(?o[...] AS ?x) }",
            "SELECT * { ?s <http://e/p> ?seq UNNEST(?seq ?x) }",
        ] {
            assert!(translate(bad).is_err(), "{bad}");
        }
    }
}
