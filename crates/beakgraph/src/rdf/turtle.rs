//! Turtle and TriG (RDF 1.2), as the reference reads them.
//!
//! The reference parses with Jena, and three things follow that no other
//! Turtle parser gives:
//!
//! * a collection, `( 1 2 3 )`, is a ladder of `rdf:first` / `rdf:rest`
//!   triples, stated as Jena states them, unless rdf-array is on: then it is
//!   ONE term, a sequence, and `undef` inside one is an empty slot;
//! * statements leave the parser in Jena's order, which decides the order
//!   blank nodes are first met in, and with it their ids in a store (SPEC §7.6);
//! * Jena's leniencies are the format's too: a directive without its full
//!   stop, a last statement without one, white space before `@en` and `^^`.
//!
//! So this follows Jena's `LangTurtleBase`, `LangTriG` and `TokenizerText`
//! function by function. Every IRI is resolved against the base as Jena
//! resolves it ([`crate::iri::resolve_lenient`]).

use std::borrow::Cow;
use std::collections::HashMap;
use std::io::Read;

use super::format_language_tag;
use super::ntriples::Statement;
use crate::iri::resolve_lenient;
use crate::term::{Direction, Literal, RDF, RDF_FIRST, RDF_NIL, RDF_REST, Term, XSD};
use crate::{Error, Result};

/// How deep collections, blank node property lists, triple terms and
/// annotations may nest: Jena's limit.
const RECURSION_LIMIT: usize = 500;

#[derive(Clone, Debug, PartialEq)]
pub(super) enum Tok {
    /// `<...>`, escapes resolved, not yet resolved against the base.
    Iri(String),
    /// `prefix:local`.
    Pname(String, String),
    /// A bare word: `a`, `true`, `PREFIX`, `GRAPH`, `undef`.
    Keyword(String),
    /// `_:label`.
    Bnode(String),
    /// A string; whether it was written with three quotes.
    Str(String, bool),
    /// A string and what follows its `@`: a language tag, with `--dir` or without.
    LitLang(String, String),
    /// A string and its datatype: an `Iri` or a `Pname`.
    LitDt(String, Box<Tok>),
    Integer(String),
    Decimal(String),
    Double(String),
    /// `@word`.
    Directive(String),
    Dot,
    Semicolon,
    Comma,
    LBracket,
    RBracket,
    LParen,
    RParen,
    LBrace,
    RBrace,
    /// `{|`
    LAnn,
    /// `|}`
    RAnn,
    /// `<<`
    Lt2,
    /// `>>`
    Gt2,
    /// `<<(`
    LTriple,
    /// `)>>`
    RTriple,
    Tilde,
    VBar,
    Equals,
    Eof,
}

impl Tok {
    /// Whether the token is an RDF term by itself (Jena's `Token.isNode`).
    fn is_node(&self) -> bool {
        matches!(
            self,
            Tok::Iri(_)
                | Tok::Pname(..)
                | Tok::Bnode(_)
                | Tok::Str(..)
                | Tok::LitLang(..)
                | Tok::LitDt(..)
                | Tok::Integer(_)
                | Tok::Decimal(_)
                | Tok::Double(_)
        )
    }

    pub(super) fn describe(&self) -> String {
        match self {
            Tok::Iri(i) => format!("<{i}>"),
            Tok::Pname(p, l) => format!("{p}:{l}"),
            Tok::Keyword(k) => k.clone(),
            Tok::Bnode(l) => format!("_:{l}"),
            Tok::Str(s, _) | Tok::LitLang(s, _) | Tok::LitDt(s, _) => format!("\"{s}\""),
            Tok::Integer(n) | Tok::Decimal(n) | Tok::Double(n) => n.clone(),
            Tok::Directive(d) => format!("@{d}"),
            Tok::Dot => ".".into(),
            Tok::Semicolon => ";".into(),
            Tok::Comma => ",".into(),
            Tok::LBracket => "[".into(),
            Tok::RBracket => "]".into(),
            Tok::LParen => "(".into(),
            Tok::RParen => ")".into(),
            Tok::LBrace => "{".into(),
            Tok::RBrace => "}".into(),
            Tok::LAnn => "{|".into(),
            Tok::RAnn => "|}".into(),
            Tok::Lt2 => "<<".into(),
            Tok::Gt2 => ">>".into(),
            Tok::LTriple => "<<(".into(),
            Tok::RTriple => ")>>".into(),
            Tok::Tilde => "~".into(),
            Tok::VBar => "|".into(),
            Tok::Equals => "=".into(),
            Tok::Eof => "the end of the document".into(),
        }
    }
}

fn is_pn_chars_base(c: char) -> bool {
    matches!(c,
        'a'..='z' | 'A'..='Z' | '\u{C0}'..='\u{D6}' | '\u{D8}'..='\u{F6}' | '\u{F8}'..='\u{2FF}' | '\u{370}'..='\u{37D}'
        | '\u{37F}'..='\u{1FFF}' | '\u{200C}'..='\u{200D}' | '\u{2070}'..='\u{218F}' | '\u{2C00}'..='\u{2FEF}'
        | '\u{3001}'..='\u{D7FF}' | '\u{F900}'..='\u{FDCF}' | '\u{FDF0}'..='\u{FFFD}' | '\u{10000}'..='\u{EFFFF}')
}

fn is_pn_chars_u(c: char) -> bool {
    is_pn_chars_base(c) || c == '_'
}

fn is_pn_chars(c: char) -> bool {
    is_pn_chars_u(c) || c == '-' || c.is_ascii_digit() || c == '\u{B7}' || matches!(c, '\u{300}'..='\u{36F}' | '\u{203F}'..='\u{2040}')
}

/// How much of a stream the lexer reads at a time.
const CHUNK: usize = 1 << 16;

/// How much read text the window keeps in front of the lexer before it drops it.
const KEEP: usize = 1 << 20;

/// A tokenizer over a text: all of it in memory (a line, a document), or a
/// window onto a stream, read as the tokens need it and dropped behind them.
pub(super) struct Lexer<'a> {
    s: Cow<'a, str>,
    pub(super) at: usize,
    stream: Option<Stream<'a>>,
    /// Line breaks in the text dropped from the window's front, and the
    /// characters after the last of them, for the line and column of an error.
    dropped_lines: usize,
    dropped_column: usize,
    /// How much read text the window keeps before it drops it ([`KEEP`]).
    keep: usize,
}

/// The reader behind a window, and the bytes of a character read in part.
struct Stream<'a> {
    reader: Box<dyn Read + 'a>,
    pending: Vec<u8>,
    done: bool,
    /// Why the stream ended early: it could not be read, or was not UTF-8.
    error: Option<String>,
}

impl<'a> Lexer<'a> {
    /// A lexer over `s`.
    pub(super) fn of_str(s: &'a str) -> Lexer<'a> {
        Lexer { s: Cow::Borrowed(s), at: 0, stream: None, dropped_lines: 0, dropped_column: 0, keep: KEEP }
    }

    /// A lexer over the UTF-8 text `reader` gives, a byte order mark at its start skipped.
    pub(super) fn of_reader(reader: impl Read + 'a) -> Lexer<'a> {
        let stream = Stream { reader: Box::new(reader), pending: Vec::new(), done: false, error: None };
        let mut lexer =
            Lexer { s: Cow::Owned(String::new()), at: 0, stream: Some(stream), dropped_lines: 0, dropped_column: 0, keep: KEEP };
        lexer.more(3);
        if lexer.s.starts_with('\u{feff}') {
            lexer.at = 3;
        }
        lexer
    }

    /// Reads on until the window holds `n` bytes, or the stream ends.
    #[inline]
    fn more(&mut self, n: usize) {
        if self.s.len() >= n {
            return;
        }
        let Some(stream) = self.stream.as_mut() else { return };
        let mut chunk = vec![0u8; CHUNK];
        while self.s.len() < n && !stream.done {
            let read = match stream.reader.read(&mut chunk) {
                Ok(0) => {
                    stream.done = true;
                    if !stream.pending.is_empty() {
                        stream.error = Some("not UTF-8 text: the text ends inside a character".into());
                    }
                    break;
                }
                Ok(k) => k,
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(e) => {
                    stream.done = true;
                    stream.error = Some(e.to_string());
                    break;
                }
            };
            stream.pending.extend_from_slice(&chunk[..read]);
            let valid = match std::str::from_utf8(&stream.pending) {
                Ok(text) => text.len(),
                Err(e) if e.error_len().is_none() => e.valid_up_to(),
                Err(e) => {
                    stream.done = true;
                    stream.error = Some(format!("not UTF-8 text: invalid UTF-8 sequence of {} bytes", e.error_len().unwrap_or(1)));
                    e.valid_up_to()
                }
            };
            let text = std::str::from_utf8(&stream.pending[..valid]).expect("checked");
            self.s.to_mut().push_str(text);
            stream.pending.drain(..valid);
        }
    }

    /// Drops what the window holds before the lexer, when it holds much:
    /// called between tokens.
    pub(super) fn compact(&mut self) {
        if self.stream.is_none() || self.at < self.keep {
            return;
        }
        let dropped = &self.s[..self.at];
        let breaks = dropped.bytes().filter(|&b| b == b'\n').count();
        match dropped.rfind('\n') {
            Some(nl) => self.dropped_column = dropped[nl + 1..].chars().count(),
            None => self.dropped_column += dropped.chars().count(),
        }
        self.dropped_lines += breaks;
        let at = self.at;
        self.s.to_mut().drain(..at);
        self.at = 0;
    }

    /// The error that ended the stream early, if one did.
    pub(super) fn stream_error(&mut self) -> Option<String> {
        self.stream.as_mut()?.error.take()
    }

    #[inline]
    fn peek(&mut self) -> Option<char> {
        self.more(self.at + 4);
        self.s[self.at..].chars().next()
    }

    #[inline]
    fn peek_byte(&mut self, ahead: usize) -> Option<u8> {
        self.more(self.at + ahead + 1);
        self.s.as_bytes().get(self.at + ahead).copied()
    }

    fn bump(&mut self) -> Option<char> {
        let c = self.peek()?;
        self.at += c.len_utf8();
        Some(c)
    }

    pub(super) fn error(&self, at: usize, what: impl std::fmt::Display) -> Error {
        let before = &self.s[..at.min(self.s.len())];
        let line = self.dropped_lines + before.bytes().filter(|&b| b == b'\n').count() + 1;
        let column = before.rfind('\n').map_or(self.dropped_column + before.chars().count(), |nl| before[nl + 1..].chars().count()) + 1;
        Error::invalid(format!("line {line}, column {column}: {what}"))
    }

    /// White space and comments.
    fn skip(&mut self) {
        loop {
            match self.peek_byte(0) {
                Some(b' ' | b'\t' | b'\n' | b'\r' | 0x0C) => self.at += 1,
                Some(b'#') => {
                    while !matches!(self.peek_byte(0), None | Some(b'\n' | b'\r')) {
                        self.at += 1;
                    }
                }
                _ => return,
            }
        }
    }

    fn hex(&mut self, digits: usize) -> Result<char> {
        let start = self.at;
        self.more(start + digits);
        let text = self.s.get(start..start + digits).filter(|h| h.bytes().all(|b| b.is_ascii_hexdigit()));
        let Some(text) = text else {
            return Err(self.error(start, "a \\u escape needs hexadecimal digits"));
        };
        self.at += digits;
        let code = u32::from_str_radix(text, 16).expect("hexadecimal digits");
        char::from_u32(code).ok_or_else(|| self.error(start, format!("\\u{text} is not a character")))
    }

    /// What follows a backslash in a string.
    fn literal_escape(&mut self) -> Result<char> {
        let at = self.at;
        Ok(match self.bump() {
            Some('t') => '\t',
            Some('b') => '\u{8}',
            Some('n') => '\n',
            Some('r') => '\r',
            Some('f') => '\u{c}',
            Some('"') => '"',
            Some('\'') => '\'',
            Some('\\') => '\\',
            Some('u') => self.hex(4)?,
            Some('U') => self.hex(8)?,
            other => return Err(self.error(at, format!("illegal escape in a string: \\{}", other.map(String::from).unwrap_or_default()))),
        })
    }

    fn iri(&mut self) -> Result<String> {
        let start = self.at;
        let mut iri = String::new();
        loop {
            let at = self.at;
            match self.bump() {
                None => return Err(self.error(start, "an IRI that is not closed with '>'")),
                Some('>') => return Ok(iri),
                Some('\n' | '\r') => return Err(self.error(at, "a line break in an IRI")),
                Some('<') => return Err(self.error(at, "'<' in an IRI")),
                Some('\t') => return Err(self.error(at, "a tab in an IRI")),
                Some(' ') => return Err(self.error(at, "a space in an IRI")),
                Some('\\') => match self.bump() {
                    Some('u') => iri.push(self.hex(4)?),
                    Some('U') => iri.push(self.hex(8)?),
                    _ => return Err(self.error(at, "only \\u and \\U escapes are legal in an IRI")),
                },
                Some(c) => iri.push(c),
            }
        }
    }

    /// A string whose opening quote, `quote`, is read.
    fn string(&mut self, quote: char) -> Result<(String, bool)> {
        let start = self.at;
        let q = quote as u8;
        let mut value = String::new();
        if self.peek_byte(0) == Some(q) {
            self.at += 1;
            if self.peek_byte(0) != Some(q) {
                return Ok((value, false)); // the empty string
            }
            self.at += 1;
            // A long string: to the first three quotes in a row.
            loop {
                match self.bump() {
                    None => return Err(self.error(start, "a long string that is not closed")),
                    Some(c) if c == quote => {
                        if self.peek_byte(0) != Some(q) {
                            value.push(c);
                        } else if self.peek_byte(1) != Some(q) {
                            self.at += 1;
                            value.push(c);
                            value.push(c);
                        } else {
                            self.at += 2;
                            return Ok((value, true));
                        }
                    }
                    Some('\\') => value.push(self.literal_escape()?),
                    Some(c) => value.push(c),
                }
            }
        }
        loop {
            let at = self.at;
            match self.bump() {
                None => return Err(self.error(start, "a string that is not closed")),
                Some(c) if c == quote => return Ok((value, false)),
                Some('\n' | '\r') => return Err(self.error(at, "a line break in a string")),
                Some('\\') => value.push(self.literal_escape()?),
                Some(c) => value.push(c),
            }
        }
    }

    /// What follows the `@` of a literal: letters, then `-` and letters or
    /// digits any number of times, the last of them after `--` a base direction.
    fn language_tag(&mut self) -> Result<String> {
        let start = self.at;
        while self.peek_byte(0).is_some_and(|b| b.is_ascii_alphabetic()) {
            self.at += 1;
        }
        if self.at == start {
            return Err(self.error(start, "a language tag starts with a letter"));
        }
        let mut direction = false;
        while self.peek_byte(0) == Some(b'-') {
            if direction {
                return Err(self.error(self.at, "a language tag goes on after its base direction"));
            }
            self.at += 1;
            if self.peek_byte(0) == Some(b'-') {
                self.at += 1;
                direction = true;
            }
            let part = self.at;
            while self.peek_byte(0).is_some_and(|b| b.is_ascii_alphanumeric()) {
                self.at += 1;
            }
            if self.at == part {
                return Err(self.error(part, "a language tag ends in '-'"));
            }
        }
        Ok(self.s[start..self.at].to_owned())
    }

    /// Name characters and dots; a dot at the very end is not part of the name.
    fn name_tail(&mut self, out: &mut String, local: bool) -> Result<()> {
        let mut dot = false;
        loop {
            let at = self.at;
            match self.peek() {
                Some(c @ ('%' | '\\')) if local => {
                    self.at += 1;
                    if std::mem::take(&mut dot) {
                        out.push('.');
                    }
                    self.plx(c, at, out)?;
                }
                Some(c) if c == '.' || is_pn_chars(c) || (local && c == ':') => {
                    self.at += c.len_utf8();
                    if std::mem::take(&mut dot) {
                        out.push('.');
                    }
                    if c == '.' {
                        dot = true;
                    } else {
                        out.push(c);
                    }
                }
                _ => break,
            }
        }
        if dot {
            self.at -= 1; // the dot ends the statement, not the name
        }
        Ok(())
    }

    /// A percent-encoded byte or an escaped character of a local name, its first character read.
    fn plx(&mut self, first: char, at: usize, out: &mut String) -> Result<()> {
        if first == '%' {
            self.more(self.at + 2);
            let hex = self.s.get(self.at..self.at + 2).filter(|h| h.bytes().all(|b| b.is_ascii_hexdigit()));
            let Some(hex) = hex else {
                return Err(self.error(at, "'%' in a name must be followed by two hexadecimal digits"));
            };
            out.push('%');
            out.push_str(hex);
            self.at += 2;
        } else {
            match self.bump() {
                Some(c) if "_~.-!$&'()*+,;=/?#@%".contains(c) => out.push(c),
                _ => return Err(self.error(at, "an escape a name cannot hold")),
            }
        }
        Ok(())
    }

    /// A number whose sign, if it has one, is read: `start` is where the token began.
    /// `None` when what follows is no number after all (a lone dot).
    fn number(&mut self, start: usize) -> Result<Option<Tok>> {
        let digits = |lx: &mut Self| {
            let from = lx.at;
            while lx.peek_byte(0).is_some_and(|b| b.is_ascii_digit()) {
                lx.at += 1;
            }
            lx.at - from
        };
        let before = digits(self);
        let mut point = false;
        let mut after = 0;
        if self.peek_byte(0) == Some(b'.') {
            self.at += 1;
            point = true;
            after = digits(self);
        }
        if before == 0 && !point {
            return Err(self.error(start, "not a number"));
        }
        if before == 0 && after == 0 {
            self.at -= 1; // the dot
            return Ok(None);
        }
        if matches!(self.peek_byte(0), Some(b'e' | b'E')) {
            self.at += 1;
            if matches!(self.peek_byte(0), Some(b'+' | b'-')) {
                self.at += 1;
            }
            if digits(self) == 0 {
                return Err(self.error(start, "a number's exponent has no digits"));
            }
            return Ok(Some(Tok::Double(self.s[start..self.at].to_owned())));
        }
        if point && after == 0 {
            self.at -= 1; // "1." is the integer 1 and a full stop
            return Ok(Some(Tok::Integer(self.s[start..self.at].to_owned())));
        }
        let text = self.s[start..self.at].to_owned();
        Ok(Some(if point { Tok::Decimal(text) } else { Tok::Integer(text) }))
    }

    /// The next token and where it starts.
    pub(super) fn token(&mut self) -> Result<(Tok, usize)> {
        self.skip();
        let start = self.at;
        let Some(c) = self.peek() else {
            return Ok((Tok::Eof, start));
        };
        let simple = |lx: &mut Self, t: Tok, len: usize| {
            lx.at += len;
            Ok((t, start))
        };
        match c {
            '<' => {
                if self.peek_byte(1) != Some(b'<') {
                    self.at += 1;
                    return Ok((Tok::Iri(self.iri()?), start));
                }
                if self.peek_byte(2) == Some(b'(') { simple(self, Tok::LTriple, 3) } else { simple(self, Tok::Lt2, 2) }
            }
            '"' | '\'' => {
                self.at += 1;
                let (value, long) = self.string(c)?;
                // Jena lets white space stand between a string and its @ or ^^.
                self.skip();
                if self.peek_byte(0) == Some(b'@') {
                    self.at += 1;
                    return Ok((Tok::LitLang(value, self.language_tag()?), start));
                }
                if self.peek_byte(0) == Some(b'^') {
                    if self.peek_byte(1) != Some(b'^') {
                        return Err(self.error(self.at, "expected '^^'"));
                    }
                    self.at += 2;
                    let (datatype, at) = self.token()?;
                    if !matches!(datatype, Tok::Iri(_) | Tok::Pname(..)) {
                        return Err(self.error(at, "a datatype must be an IRI or a prefixed name"));
                    }
                    return Ok((Tok::LitDt(value, Box::new(datatype)), start));
                }
                Ok((Tok::Str(value, long), start))
            }
            '_' => {
                if self.peek_byte(1) != Some(b':') {
                    return Err(self.error(start, "'_' out of place"));
                }
                self.at += 2;
                let mut label = String::new();
                match self.peek() {
                    Some(c) if is_pn_chars_u(c) || c.is_ascii_digit() => {
                        self.at += c.len_utf8();
                        label.push(c);
                    }
                    _ => return Err(self.error(self.at, "a blank node label starts with a letter, a digit or '_'")),
                }
                self.name_tail(&mut label, false)?;
                Ok((Tok::Bnode(label), start))
            }
            '@' => {
                self.at += 1;
                let from = self.at;
                while self.peek_byte(0).is_some_and(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-') {
                    self.at += 1;
                }
                Ok((Tok::Directive(self.s[from..self.at].to_owned()), start))
            }
            '.' => {
                if self.peek_byte(1).is_some_and(|b| b.is_ascii_digit()) {
                    if let Some(number) = self.number(start)? {
                        return Ok((number, start));
                    }
                }
                simple(self, Tok::Dot, 1)
            }
            '>' if self.peek_byte(1) == Some(b'>') => simple(self, Tok::Gt2, 2),
            ';' => simple(self, Tok::Semicolon, 1),
            ',' => simple(self, Tok::Comma, 1),
            '[' => simple(self, Tok::LBracket, 1),
            ']' => simple(self, Tok::RBracket, 1),
            '(' => simple(self, Tok::LParen, 1),
            ')' => {
                if self.peek_byte(1) == Some(b'>') && self.peek_byte(2) == Some(b'>') {
                    simple(self, Tok::RTriple, 3)
                } else {
                    simple(self, Tok::RParen, 1)
                }
            }
            '{' => {
                if self.peek_byte(1) == Some(b'|') {
                    simple(self, Tok::LAnn, 2)
                } else {
                    simple(self, Tok::LBrace, 1)
                }
            }
            '}' => simple(self, Tok::RBrace, 1),
            '|' => {
                if self.peek_byte(1) == Some(b'}') {
                    simple(self, Tok::RAnn, 2)
                } else {
                    simple(self, Tok::VBar, 1)
                }
            }
            '~' => simple(self, Tok::Tilde, 1),
            '=' => simple(self, Tok::Equals, 1),
            '+' | '-' => {
                if !self.peek_byte(1).is_some_and(|b| b.is_ascii_digit() || b == b'.') {
                    return Err(self.error(start, format!("'{c}' out of place")));
                }
                self.at += 1;
                match self.number(start)? {
                    Some(number) => Ok((number, start)),
                    None => Err(self.error(start, format!("'{c}' out of place"))),
                }
            }
            '0'..='9' => Ok((self.number(start)?.expect("a digit starts a number"), start)),
            _ => {
                // A prefixed name or a keyword.
                let mut prefix = String::new();
                if is_pn_chars_base(c) {
                    self.at += c.len_utf8();
                    prefix.push(c);
                    self.name_tail(&mut prefix, false)?;
                }
                if self.peek_byte(0) != Some(b':') {
                    if prefix.is_empty() {
                        return Err(self.error(start, format!("unexpected character '{c}'")));
                    }
                    return Ok((Tok::Keyword(prefix), start));
                }
                self.at += 1;
                let mut local = String::new();
                let at = self.at;
                match self.peek() {
                    Some(':') => {
                        self.at += 1;
                        local.push(':');
                        self.name_tail(&mut local, true)?;
                    }
                    Some(c @ ('%' | '\\')) => {
                        self.at += 1;
                        self.plx(c, at, &mut local)?;
                        self.name_tail(&mut local, true)?;
                    }
                    Some(c) if is_pn_chars_u(c) || c.is_ascii_digit() => {
                        self.at += c.len_utf8();
                        local.push(c);
                        self.name_tail(&mut local, true)?;
                    }
                    _ => {}
                }
                Ok((Tok::Pname(prefix, local), start))
            }
        }
    }
}

/// A literal from its lexical form and what followed its `@`: a language
/// tag, and after `--` a base direction. The error is the message.
pub(super) fn language_literal(value: String, tag: &str) -> std::result::Result<Term, String> {
    let (language, direction) = match tag.split_once("--") {
        None => (tag, None),
        Some((language, "ltr")) => (language, Some(Direction::Ltr)),
        Some((language, "rtl")) => (language, Some(Direction::Rtl)),
        Some((_, other)) => return Err(format!("invalid base direction '{other}': it must be 'ltr' or 'rtl'")),
    };
    Ok(Term::Literal(Literal::lang(value, format_language_tag(language), direction)))
}

struct Parser<'a, F> {
    lexer: Lexer<'a>,
    /// The token the parser is looking at, and where it starts.
    tok: Tok,
    tok_at: usize,
    trig: bool,
    /// Whether a collection is a sequence term (rdf-array), not a list of triples.
    rdf_array: bool,
    base: String,
    prefixes: HashMap<String, String>,
    /// The graph statements go to: `None` is the default graph.
    graph: Option<Term>,
    anonymous: u64,
    depth: usize,
    sink: F,
}

impl<F: FnMut(Statement) -> Result<()>> Parser<'_, F> {
    fn advance(&mut self) -> Result<Tok> {
        self.lexer.compact();
        let (next, at) = self.lexer.token()?;
        self.tok_at = at;
        Ok(std::mem::replace(&mut self.tok, next))
    }

    fn error(&self, what: impl std::fmt::Display) -> Error {
        self.lexer.error(self.tok_at, what)
    }

    fn expect(&mut self, tok: Tok, what: &str) -> Result<()> {
        if self.tok != tok {
            return Err(self.error(format!("{what}: found {}", self.tok.describe())));
        }
        self.advance().map(|_| ())
    }

    fn nested<T>(&mut self, what: &str, inner: impl FnOnce(&mut Self) -> Result<T>) -> Result<T> {
        if self.depth >= RECURSION_LIMIT {
            return Err(self.error(format!("{what} nested deeper than {RECURSION_LIMIT} levels")));
        }
        self.depth += 1;
        let result = inner(self);
        self.depth -= 1;
        result
    }

    fn emit(&mut self, subject: &Term, predicate: &Term, object: Term) -> Result<()> {
        (self.sink)(Statement { subject: subject.clone(), predicate: predicate.clone(), object, graph: self.graph.clone() })
    }

    /// A blank node the document does not name: `[]`, a reifier left out.
    fn fresh(&mut self) -> Term {
        self.anonymous += 1;
        // '[' cannot be in a label a document writes.
        Term::Blank(format!("[]{}", self.anonymous).into())
    }

    /// An IRI against the base - or as it is written, when Jena does not
    /// take it for an IRI: it warns, and hands it on unresolved.
    fn resolve(&self, iri: &str) -> String {
        resolve_lenient(&self.base, iri)
    }

    /// An IRI as a term. `<_:label>` is Jena's spelling of a blank node.
    fn iri_term(&self, iri: &str) -> Term {
        match iri.strip_prefix("_:") {
            Some(label) => Term::Blank(label.into()),
            None => Term::Iri(self.resolve(iri).into()),
        }
    }

    fn expand(&self, prefix: &str, local: &str) -> Result<String> {
        match self.prefixes.get(prefix) {
            Some(namespace) => Ok(format!("{namespace}{local}")),
            None => Err(self.error(format!("undefined prefix: {prefix}:"))),
        }
    }

    /// The term a node token is.
    fn term_of(&self, tok: Tok) -> Result<Term> {
        let typed = |lexical: String, datatype: &str| Term::Literal(Literal::typed(lexical, format!("{XSD}{datatype}")));
        Ok(match tok {
            Tok::Iri(iri) => self.iri_term(&iri),
            Tok::Pname(prefix, local) => self.iri_term(&self.expand(&prefix, &local)?),
            Tok::Bnode(label) => Term::Blank(label.into()),
            Tok::Str(value, _) => Term::Literal(Literal::simple(value)),
            Tok::LitLang(value, tag) => language_literal(value, &tag).map_err(|what| self.error(what))?,
            Tok::LitDt(value, datatype) => {
                let iri = match *datatype {
                    Tok::Iri(iri) => iri,
                    Tok::Pname(prefix, local) => self.expand(&prefix, &local)?,
                    _ => unreachable!("the lexer takes only an IRI or a prefixed name as a datatype"),
                };
                Term::Literal(Literal::typed(value, self.resolve(&iri)))
            }
            Tok::Integer(n) => typed(n, "integer"),
            Tok::Decimal(n) => typed(n, "decimal"),
            Tok::Double(n) => typed(n, "double"),
            other => return Err(self.error(format!("expected an RDF term: found {}", other.describe()))),
        })
    }

    /// Reads the node token the parser is looking at.
    fn node(&mut self) -> Result<Term> {
        if !self.tok.is_node() {
            return Err(self.error(format!("expected an RDF term: found {}", self.tok.describe())));
        }
        let tok = self.advance()?;
        // The token's own position is gone; an error in it is reported where the parser now stands.
        self.term_of(tok)
    }

    // --- directives ---------------------------------------------------------

    fn at_directive(&mut self, name: &str) -> Result<()> {
        match name {
            "base" => self.base_directive()?,
            "prefix" => self.prefix_directive()?,
            "version" => self.version_directive()?,
            other => return Err(self.error(format!("unrecognized directive: @{other}"))),
        }
        // Not in strict mode: the full stop may be left out.
        if self.tok == Tok::Dot {
            self.advance()?;
        }
        Ok(())
    }

    fn prefix_directive(&mut self) -> Result<()> {
        let prefix = match &self.tok {
            Tok::Pname(prefix, local) if local.is_empty() => prefix.clone(),
            other => return Err(self.error(format!("PREFIX or @prefix requires a prefix: found {}", other.describe()))),
        };
        self.advance()?;
        let Tok::Iri(iri) = &self.tok else {
            return Err(self.error(format!("@prefix requires an IRI: found {}", self.tok.describe())));
        };
        let namespace = self.resolve(iri);
        self.prefixes.insert(prefix, namespace);
        self.advance().map(|_| ())
    }

    fn base_directive(&mut self) -> Result<()> {
        let Tok::Iri(iri) = &self.tok else {
            return Err(self.error(format!("BASE or @base requires an IRI: found {}", self.tok.describe())));
        };
        self.base = self.resolve(iri);
        self.advance().map(|_| ())
    }

    fn version_directive(&mut self) -> Result<()> {
        // The lexer takes an '@' after a string, white space between or not, for a
        // language tag: a directive on the next line shows up as one. Jena unpicks it.
        let glued = match &self.tok {
            Tok::Str(_, false) => None,
            Tok::LitLang(_, directive) => Some(directive.clone()),
            Tok::Str(_, true) => return Err(self.error("triple-quoted strings are not allowed for the version string")),
            other => return Err(self.error(format!("version must be a string: found {}", other.describe()))),
        };
        self.advance()?;
        match glued {
            Some(directive) => self.at_directive(&directive),
            None => Ok(()),
        }
    }

    // --- terms that are more than a token -------------------------------------

    /// `[]` where only an anonymous blank node may stand.
    fn possible_anon(&mut self) -> Result<Option<Term>> {
        if self.tok != Tok::LBracket {
            return Ok(None);
        }
        self.advance()?;
        self.expect(Tok::RBracket, "'[' here must be followed by ']'")?;
        Ok(Some(self.fresh()))
    }

    /// `true` and `false`; any other keyword is an error here.
    fn possible_boolean(&mut self) -> Result<Option<Term>> {
        let Tok::Keyword(word) = &self.tok else {
            return Ok(None);
        };
        let term = match word.as_str() {
            "true" | "false" => Term::Literal(Literal::typed(word.clone(), format!("{XSD}boolean"))),
            "a" => return Err(self.error("keyword 'a' is not legal at this point")),
            other => return Err(self.error(format!("unrecognized keyword: {other}"))),
        };
        self.advance()?;
        Ok(Some(term))
    }

    /// `~ id`, `~ []`, `~`, or nothing: the reifier of a triple.
    fn possible_reifier(&mut self) -> Result<Term> {
        if self.tok == Tok::VBar {
            return Err(self.error("bad syntax: reifiers are '~', not '|'"));
        }
        if self.tok != Tok::Tilde {
            return Ok(self.fresh());
        }
        self.advance()?;
        match &self.tok {
            Tok::LitDt(..) | Tok::LitLang(..) => Err(self.error("reifiers are IRIs or blank nodes")),
            Tok::Iri(_) | Tok::Pname(..) | Tok::Bnode(_) => self.node(),
            Tok::LBracket => {
                self.advance()?;
                self.expect(Tok::RBracket, "expected ] after [ in a reifier")?;
                Ok(self.fresh())
            }
            _ => Ok(self.fresh()),
        }
    }

    /// `<< s p o ~ r >>`: states that `r` reifies the triple, and is `r`.
    fn reified_triple(&mut self) -> Result<Term> {
        self.nested("triple terms", |p| {
            p.advance()?; // <<
            let subject = if p.tok == Tok::Lt2 {
                p.reified_triple()?
            } else if let Some(anon) = p.possible_anon()? {
                anon
            } else {
                let s = p.node()?;
                if !matches!(s, Term::Iri(_) | Term::Blank(_)) {
                    return Err(p.error(format!("the subject of a reified triple is not an IRI, a blank node or a reified triple: {s}")));
                }
                s
            };
            let predicate = p.predicate()?;
            let object = if p.tok == Tok::Lt2 {
                p.reified_triple()?
            } else if let Some(anon) = p.possible_anon()? {
                anon
            } else if let Some(boolean) = p.possible_boolean()? {
                boolean
            } else {
                let o = p.node_term()?;
                if matches!(o, Term::Sequence(_)) {
                    return Err(p.error(format!("illegal object in a reified triple: {o}")));
                }
                o
            };
            let reifier = p.possible_reifier()?;
            p.expect(Tok::Gt2, "expected >>")?;
            p.emit(&reifier, &Term::iri(format!("{RDF}reifies")), Term::triple(subject, predicate, object))?;
            Ok(reifier)
        })
    }

    /// `<<( s p o )>>`.
    fn triple_term(&mut self) -> Result<Term> {
        self.nested("triple terms", |p| {
            p.advance()?; // <<(
            let subject = p.triple_term_part(true)?;
            let predicate = p.predicate()?;
            let object = p.triple_term_part(false)?;
            p.expect(Tok::RTriple, "expected )>>")?;
            Ok(Term::triple(subject, predicate, object))
        })
    }

    fn triple_term_part(&mut self, subject: bool) -> Result<Term> {
        let position = if subject { "subject" } else { "object" };
        if self.tok == Tok::LTriple {
            if subject {
                return Err(self.error("the subject of a triple term is a triple term"));
            }
            return self.triple_term();
        }
        if self.tok == Tok::LBracket {
            self.advance()?;
            self.expect(Tok::RBracket, "expected ] after [ in a triple term")?;
            return Ok(self.fresh());
        }
        if let Some(boolean) = self.possible_boolean()? {
            if subject {
                return Err(self.error("literals are not legal in the subject position"));
            }
            return Ok(boolean);
        }
        if !self.tok.is_node() {
            return Err(self.error(format!("bad {position} in a triple term: {}", self.tok.describe())));
        }
        let node = self.node()?;
        if subject && matches!(node, Term::Literal(_)) {
            return Err(self.error("literals are not legal in the subject position"));
        }
        Ok(node)
    }

    /// A term that is one token, a reified triple or a triple term.
    fn node_term(&mut self) -> Result<Term> {
        match self.tok {
            Tok::Lt2 => self.reified_triple(),
            Tok::LTriple => self.triple_term(),
            _ => self.node(),
        }
    }

    fn predicate(&mut self) -> Result<Term> {
        if let Tok::Keyword(word) = &self.tok {
            if word == "a" {
                self.advance()?;
                return Ok(Term::iri(format!("{RDF}type")));
            }
            return Err(self.error(format!("unrecognized keyword: {word}")));
        }
        if !matches!(self.tok, Tok::Iri(_) | Tok::Pname(..)) {
            return Err(self.error(format!("expected an IRI for a predicate: found {}", self.tok.describe())));
        }
        let predicate = self.node()?;
        if !matches!(predicate, Term::Iri(_)) {
            return Err(self.error(format!("expected an IRI for a predicate: found {predicate}")));
        }
        Ok(predicate)
    }

    fn peek_predicate(&self) -> bool {
        match &self.tok {
            Tok::Keyword(word) => word == "a",
            Tok::Iri(_) | Tok::Pname(..) => true,
            _ => false,
        }
    }

    /// An object: a token, a reified triple, a triple term, a boolean, or
    /// what starts with `[` or `(`.
    fn triples_node(&mut self) -> Result<Term> {
        if self.tok.is_node() {
            return self.node();
        }
        match self.tok {
            Tok::Lt2 => return self.reified_triple(),
            Tok::LTriple => return self.triple_term(),
            _ => {}
        }
        if let Some(boolean) = self.possible_boolean()? {
            return Ok(boolean);
        }
        self.compound()
    }

    /// `[ ... ]`, a blank node and what is said of it, or `( ... )`, a list
    /// or, with rdf-array on, a sequence.
    fn compound(&mut self) -> Result<Term> {
        self.nested("structures", |p| match p.tok {
            Tok::LBracket => {
                p.advance()?;
                let subject = p.fresh();
                p.blank_node_body(&subject)?;
                Ok(subject)
            }
            Tok::LParen if p.rdf_array => p.sequence(),
            Tok::LParen => p.list(),
            Tok::LBrace => Err(p.error("formulae and graph literals are not RDF")),
            _ => Err(p.error(format!("expected an RDF term: found {}", p.tok.describe()))),
        })
    }

    /// The inside of `[ ... ]`, the bracket read, and its `]`.
    fn blank_node_body(&mut self, subject: &Term) -> Result<()> {
        if self.peek_predicate() {
            self.predicate_object_list(subject)?;
        }
        self.expect(Tok::RBracket, "triples not terminated properly in a []-list")
    }

    /// `( e1 e2 ... )` with rdf-array off: its first cell, the `rdf:first` /
    /// `rdf:rest` triples stated as Jena's `triplesList` states them - an
    /// element's own before its cell's, a cell linked from the one before it
    /// and then given its element. `()` is `rdf:nil`.
    fn list(&mut self) -> Result<Term> {
        let (first, rest, nil) = (Term::iri(RDF_FIRST), Term::iri(RDF_REST), Term::iri(RDF_NIL));
        self.advance()?; // (
        let mut head = None;
        let mut last: Option<Term> = None;
        loop {
            match &self.tok {
                Tok::Eof => return Err(self.error("unterminated list")),
                Tok::RParen => {
                    self.advance()?;
                    break;
                }
                Tok::Keyword(word) if word.eq_ignore_ascii_case("undef") => {
                    return Err(self.error(format!("'{word}' is an empty slot of an RDF-array sequence, and rdf-array is off")));
                }
                _ => {}
            }
            let element = self.triples_node()?;
            let cell = self.fresh();
            match &last {
                Some(last) => self.emit(last, &rest, cell.clone())?,
                None => head = Some(cell.clone()),
            }
            self.emit(&cell, &first, element)?;
            last = Some(cell);
        }
        if let Some(last) = &last {
            self.emit(last, &rest, nil.clone())?;
        }
        Ok(head.unwrap_or(nil))
    }

    /// `( e1 e2 ... )` with rdf-array on: one term, a sequence; `undef` is an empty slot.
    fn sequence(&mut self) -> Result<Term> {
        self.advance()?; // (
        let mut elements = Vec::new();
        loop {
            match &self.tok {
                Tok::Eof => return Err(self.error("unterminated list")),
                Tok::RParen => {
                    self.advance()?;
                    return Ok(Term::Sequence(elements));
                }
                Tok::Keyword(word) if word.eq_ignore_ascii_case("undef") => {
                    self.advance()?;
                    elements.push(None);
                }
                _ => elements.push(Some(self.triples_node()?)),
            }
        }
    }

    // --- statements -----------------------------------------------------------

    fn predicate_object_list(&mut self, subject: &Term) -> Result<()> {
        loop {
            let predicate = self.predicate()?;
            self.object_list(subject, &predicate)?;
            if self.tok != Tok::Semicolon {
                return Ok(());
            }
            while self.tok == Tok::Semicolon {
                self.advance()?;
            }
            if !self.peek_predicate() {
                return Ok(());
            }
        }
    }

    fn object_list(&mut self, subject: &Term, predicate: &Term) -> Result<()> {
        loop {
            let object = self.triples_node()?;
            self.emit(subject, predicate, object.clone())?;
            self.annotations(subject, predicate, &object)?;
            if self.tok != Tok::Comma {
                return Ok(());
            }
            self.advance()?;
        }
    }

    /// `~ r` and `{| ... |}` after an object: each names a reifier of the triple just stated.
    fn annotations(&mut self, subject: &Term, predicate: &Term, object: &Term) -> Result<()> {
        while matches!(self.tok, Tok::Tilde | Tok::LAnn | Tok::VBar) {
            let reifier = self.possible_reifier()?;
            let triple = Term::triple(subject.clone(), predicate.clone(), object.clone());
            self.emit(&reifier, &Term::iri(format!("{RDF}reifies")), triple)?;
            if self.tok == Tok::LAnn {
                self.advance()?;
                if self.tok == Tok::RAnn {
                    return Err(self.error("empty annotation"));
                }
                self.nested("annotations", |p| p.predicate_object_list(&reifier))?;
                self.expect(Tok::RAnn, "missing end of annotation")?;
            }
        }
        Ok(())
    }

    /// The end of a statement in Turtle: a full stop, or the end of the document.
    fn end_of_triples_turtle(&mut self) -> Result<()> {
        match self.tok {
            Tok::Dot => self.advance().map(|_| ()),
            Tok::Eof => Ok(()),
            _ => Err(self.error(format!("triples not terminated by a full stop: found {}", self.tok.describe()))),
        }
    }

    /// The end of a statement: in TriG a `}` ends one too.
    fn end_of_triples(&mut self) -> Result<()> {
        if !self.trig {
            return self.end_of_triples_turtle();
        }
        match self.tok {
            Tok::Dot => self.advance().map(|_| ()),
            Tok::RBrace => Ok(()),
            _ => Err(self.error(format!("triples not terminated properly: expected '.' or '}}', found {}", self.tok.describe()))),
        }
    }

    fn triples(&mut self) -> Result<()> {
        if self.tok.is_node() {
            let subject = self.node()?;
            self.predicate_object_list(&subject)?;
            return self.end_of_triples();
        }
        match self.tok {
            Tok::LBracket | Tok::LParen | Tok::LBrace => {
                let subject = self.compound()?;
                match self.tok {
                    Tok::Eof => return Ok(()),
                    Tok::Dot => return self.advance().map(|_| ()),
                    _ => {}
                }
                if self.peek_predicate() {
                    self.predicate_object_list(&subject)?;
                }
                self.end_of_triples()
            }
            Tok::Lt2 => {
                let subject = self.reified_triple()?;
                match self.tok {
                    Tok::Dot => return self.advance().map(|_| ()),
                    Tok::Eof | Tok::RBrace => return Ok(()),
                    _ => {}
                }
                self.predicate_object_list(&subject)?;
                self.end_of_triples()
            }
            Tok::LTriple => self.triple_term().map(|_| ()),
            _ => Err(self.error(format!("out of place: {}", self.tok.describe()))),
        }
    }

    /// One top-level element of a TriG document: a graph, or statements of the default graph.
    fn graph_block(&mut self) -> Result<()> {
        let mut must_be_graph = false;
        if let Tok::Keyword(word) = &self.tok {
            if !word.eq_ignore_ascii_case("GRAPH") {
                return Err(self.error(format!("keyword '{word}' not allowed here")));
            }
            self.advance()?;
            must_be_graph = true;
        }
        let no_graph = |p: &Self| p.error("keyword 'GRAPH' must start a named graph");
        let mut name = None;
        if self.tok == Tok::LBracket {
            self.advance()?;
            let blank = self.fresh();
            if self.tok == Tok::RBracket {
                self.advance()?;
                if self.tok == Tok::LBrace {
                    name = Some(blank);
                } else {
                    if must_be_graph {
                        return Err(no_graph(self));
                    }
                    self.predicate_object_list(&blank)?;
                    return self.end_of_triples_turtle();
                }
            } else {
                if must_be_graph {
                    return Err(no_graph(self));
                }
                self.blank_node_body(&blank)?;
                if self.peek_predicate() {
                    self.predicate_object_list(&blank)?;
                }
                return self.end_of_triples_turtle();
            }
        } else if self.tok.is_node() {
            let node = self.node()?;
            if self.tok == Tok::LBrace {
                name = Some(node);
            } else {
                if must_be_graph {
                    return Err(no_graph(self));
                }
                self.predicate_object_list(&node)?;
                return self.end_of_triples_turtle();
            }
        } else if matches!(self.tok, Tok::LParen | Tok::Lt2) {
            return self.triples();
        }
        if must_be_graph && name.is_none() {
            return Err(self.error("keyword 'GRAPH' must be followed by a graph name"));
        }
        if let Some(n) = &name {
            if !matches!(n, Term::Iri(_) | Term::Blank(_)) {
                return Err(self.error(format!("not a legal graph name: {n}")));
            }
        }
        self.graph = name;
        if self.tok == Tok::Equals {
            self.advance()?;
        }
        self.expect(Tok::LBrace, "expected the start of a graph")?;
        while self.tok != Tok::RBrace {
            self.triples()?;
        }
        self.advance()?;
        if self.tok == Tok::Dot {
            self.advance()?;
        }
        self.graph = None;
        Ok(())
    }

    fn run(&mut self) -> Result<()> {
        loop {
            match &self.tok {
                Tok::Eof => return Ok(()),
                Tok::Directive(name) => {
                    let name = name.clone();
                    self.advance()?;
                    self.at_directive(&name)?;
                }
                Tok::Keyword(word) if ["PREFIX", "BASE", "VERSION"].iter().any(|k| word.eq_ignore_ascii_case(k)) => {
                    let word = word.to_ascii_uppercase();
                    self.advance()?;
                    match word.as_str() {
                        "BASE" => self.base_directive()?,
                        "PREFIX" => self.prefix_directive()?,
                        _ => self.version_directive()?,
                    }
                }
                _ => {
                    if self.trig {
                        self.graph_block()?;
                    } else {
                        self.triples()?;
                    }
                }
            }
        }
    }
}

/// Parses a Turtle document - a TriG one when `trig` - whose IRIs are
/// resolved against `base`, and hands each statement to `sink` in the order
/// the reference's parser states them. With `rdf_array` a collection is one
/// sequence term, without it an `rdf:first` / `rdf:rest` list.
pub fn parse_str(text: &str, trig: bool, base: &str, rdf_array: bool, sink: impl FnMut(Statement) -> Result<()>) -> Result<()> {
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    parse_with(Lexer::of_str(text), trig, base, rdf_array, sink)
}

/// [`parse_str`] over the UTF-8 text `reader` gives, read as the parser goes:
/// the document is never held whole.
pub fn parse_reader(reader: impl Read, trig: bool, base: &str, rdf_array: bool, sink: impl FnMut(Statement) -> Result<()>) -> Result<()> {
    parse_with(Lexer::of_reader(reader), trig, base, rdf_array, sink)
}

fn parse_with(lexer: Lexer<'_>, trig: bool, base: &str, rdf_array: bool, sink: impl FnMut(Statement) -> Result<()>) -> Result<()> {
    let mut parser = Parser {
        lexer,
        tok: Tok::Eof,
        tok_at: 0,
        trig,
        rdf_array,
        base: base.to_owned(),
        prefixes: HashMap::new(),
        graph: None,
        anonymous: 0,
        depth: 0,
        sink,
    };
    let result = parser.advance().and_then(|_| parser.run());
    // A stream that could not be read to its end is that error, whatever the parser made of it.
    match parser.lexer.stream_error() {
        Some(e) => Err(Error::invalid(e)),
        None => result,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A reader that gives `step` bytes at a time.
    struct Trickle<'a>(&'a [u8], usize);

    impl Read for Trickle<'_> {
        fn read(&mut self, out: &mut [u8]) -> std::io::Result<usize> {
            let n = self.1.min(self.0.len()).min(out.len());
            out[..n].copy_from_slice(&self.0[..n]);
            self.0 = &self.0[n..];
            Ok(n)
        }
    }

    /// Statements, or the error, of `text` read as a stream given `step` bytes
    /// at a time, the window dropped behind every token.
    fn streamed(text: &str, trig: bool, step: usize) -> std::result::Result<Vec<String>, String> {
        let mut lexer = Lexer::of_reader(Trickle(text.as_bytes(), step));
        lexer.keep = 1;
        let mut out = Vec::new();
        parse_with(lexer, trig, BASE, true, |st| {
            let graph = st.graph.map(|g| format!(" {g}")).unwrap_or_default();
            out.push(format!("{} {} {}{graph} .", st.subject, st.predicate, st.object));
            Ok(())
        })
        .map_err(|e| e.to_string())?;
        Ok(out)
    }

    #[test]
    fn a_stream_read_in_pieces_is_the_document() {
        let documents = [
            "\u{feff}@prefix ex: <http://ex/> . ex:s ex:p \"caf\u{e9} \u{1F600}\"@en-us , 'x'^^ex:t ; ex:q ( 1 2.5 -3e4 ) .",
            "PREFIX : <http://ex/>\n:a :b \"\"\"long\n\"\"string\"\"\"\" , \"\\u00e9\\U0001F600\" .\n# a comment\n[ :p :o ] :q _:b1 .\n",
            "@prefix ex: <http://ex/> .\nex:s ex:p << ex:a ex:b ex:c >> {| ex:r ex:t |} .\nex:s ex:p <<( ex:a ex:b ex:c )>> .",
            "@prefix e\u{e9}: <http://ex/\u{e9}/> . e\u{e9}:x%41 e\u{e9}:y\\- e\u{e9}:z.w .",
        ];
        for text in documents {
            let whole = lines(text, false).map_err(|e| e.to_string());
            for step in [1, 2, 3, 7, 64] {
                assert_eq!(streamed(text, false, step), whole, "{text:?} by {step}");
            }
        }
        let trig = "PREFIX : <http://ex/> GRAPH :g { :s :p :o } :h { :s :p \"\u{e9}\" }";
        assert_eq!(streamed(trig, true, 1), lines(trig, true).map_err(|e| e.to_string()));
        // An error's line and column, though what was before it was dropped.
        let bad = "@prefix ex: <http://ex/> .\nex:s ex:p ex:o .\nex:s ex:p \u{e9}\u{e9} .";
        assert_eq!(streamed(bad, false, 1), lines(bad, false).map_err(|e| e.to_string()));
        assert!(streamed(bad, false, 1).unwrap_err().contains("line 3, column 11"));
        // Bytes that are not UTF-8, and a character cut off at the end.
        let mut lexer = Lexer::of_reader(Trickle(b"<http://ex/s> <http://ex/p> \"\xff\" .", 1));
        assert!(lexer.token().is_ok());
        let not_utf8 = parse_with(Lexer::of_reader(Trickle(b"<http://ex/s> <http://ex/p> \"\xff\" .", 1)), false, BASE, true, |_| Ok(()));
        assert!(not_utf8.unwrap_err().to_string().contains("not UTF-8"));
        let cut = parse_with(Lexer::of_reader(Trickle(b"<http://ex/s> <http://ex/p> \"\xc3", 1)), false, BASE, true, |_| Ok(()));
        assert!(cut.unwrap_err().to_string().contains("not UTF-8"));
    }

    const BASE: &str = "http://example.org/base/doc.ttl";

    /// The statements of a document, rdf-array on, each as an N-Quads line.
    fn lines(text: &str, trig: bool) -> Result<Vec<String>> {
        lines_with(text, trig, true)
    }

    fn lines_with(text: &str, trig: bool, rdf_array: bool) -> Result<Vec<String>> {
        let mut out = Vec::new();
        parse_str(text, trig, BASE, rdf_array, |st| {
            let graph = st.graph.map(|g| format!(" {g}")).unwrap_or_default();
            out.push(format!("{} {} {}{graph} .", st.subject, st.predicate, st.object));
            Ok(())
        })?;
        Ok(out)
    }

    fn turtle(text: &str) -> Vec<String> {
        lines(text, false).unwrap_or_else(|e| panic!("{text}\n{e}"))
    }

    fn trig(text: &str) -> Vec<String> {
        lines(text, true).unwrap_or_else(|e| panic!("{text}\n{e}"))
    }

    const X: &str = "http://www.w3.org/2001/XMLSchema#";

    #[test]
    fn statements_prefixes_and_literals() {
        let got = turtle(
            r#"@prefix ex: <http://ex/> . PREFIX : <#>
               @base <http://other/dir/> .
               ex:s ex:p ex:o , <rel> ; a :T ; ex:n 1 , -2.50 , 3e0 , true , "x" , 'y'@EN-us , "z"@en--rtl , "5"^^ex:dt , """l"o
ng""" .
               <s> ex:p "a\tbé" ."#,
        );
        assert_eq!(
            got,
            [
                "<http://ex/s> <http://ex/p> <http://ex/o> .".to_owned(),
                "<http://ex/s> <http://ex/p> <http://other/dir/rel> .".to_owned(),
                "<http://ex/s> <http://www.w3.org/1999/02/22-rdf-syntax-ns#type> <http://example.org/base/doc.ttl#T> .".to_owned(),
                format!("<http://ex/s> <http://ex/n> \"1\"^^<{X}integer> ."),
                format!("<http://ex/s> <http://ex/n> \"-2.50\"^^<{X}decimal> ."),
                format!("<http://ex/s> <http://ex/n> \"3e0\"^^<{X}double> ."),
                format!("<http://ex/s> <http://ex/n> \"true\"^^<{X}boolean> ."),
                "<http://ex/s> <http://ex/n> \"x\" .".to_owned(),
                "<http://ex/s> <http://ex/n> \"y\"@en-US .".to_owned(),
                "<http://ex/s> <http://ex/n> \"z\"@en--rtl .".to_owned(),
                "<http://ex/s> <http://ex/n> \"5\"^^<http://ex/dt> .".to_owned(),
                "<http://ex/s> <http://ex/n> \"l\\\"o\\nng\" .".to_owned(),
                "<http://other/dir/s> <http://ex/p> \"a\\tbé\" .".to_owned(),
            ]
        );
    }

    #[test]
    fn a_collection_is_one_sequence_term() {
        let got = turtle("PREFIX ex: <http://ex/>\nex:s ex:p ( 1 ( ex:a undef ) \"x\" ) , () .");
        assert_eq!(
            got,
            [
                format!("<http://ex/s> <http://ex/p> ( \"1\"^^<{X}integer> ( <http://ex/a> undef ) \"x\" ) ."),
                "<http://ex/s> <http://ex/p> () .".to_owned(),
            ]
        );
    }

    #[test]
    fn a_collection_is_a_list_with_rdf_array_off() {
        // The triples and their order are Jena's: an element's own first, then the link
        // to its cell, then the cell's element; the list before the triple that holds it.
        let list = |text: &str| -> Vec<String> {
            let rdf = |local: &str| format!("<{RDF}{local}>");
            let read = lines_with(text, true, false).unwrap_or_else(|e| panic!("{text}\n{e}"));
            read.iter().map(|l| l.replace(&rdf("first"), "first").replace(&rdf("rest"), "rest").replace(&rdf("nil"), "nil")).collect()
        };
        let b = |n: u32| format!("_:BX5BX5D{n}");
        assert_eq!(
            list("PREFIX : <http://ex/>\n:s :p ( :a ( :b ) [ :q :c ] ) , () ."),
            [
                format!("{} first <http://ex/a> .", b(1)),
                format!("{} first <http://ex/b> .", b(2)),
                format!("{} rest nil .", b(2)),
                format!("{} rest {} .", b(1), b(3)),
                format!("{} first {} .", b(3), b(2)),
                format!("{} <http://ex/q> <http://ex/c> .", b(4)),
                format!("{} rest {} .", b(3), b(5)),
                format!("{} first {} .", b(5), b(4)),
                format!("{} rest nil .", b(5)),
                format!("<http://ex/s> <http://ex/p> {} .", b(1)),
                "<http://ex/s> <http://ex/p> nil .".to_owned(),
            ]
        );
        // A subject, which a sequence may not be, in the graph it is written in.
        assert_eq!(
            list("PREFIX : <http://ex/>\n:g { ( :a ) :p :o . } () :p :o ."),
            [
                format!("{} first <http://ex/a> <http://ex/g> .", b(1)),
                format!("{} rest nil <http://ex/g> .", b(1)),
                format!("{} <http://ex/p> <http://ex/o> <http://ex/g> .", b(1)),
                "nil <http://ex/p> <http://ex/o> .".to_owned(),
            ]
        );
        // An empty slot is rdf-array's alone.
        let error = lines_with("<s> <p> ( 1 undef ) .", false, false).unwrap_err().to_string();
        assert!(error.contains("rdf-array is off"), "{error}");
        assert!(lines_with("<s> <p> ( 1 2", false, false).unwrap_err().to_string().contains("unterminated list"));
    }

    #[test]
    fn what_is_inside_is_stated_before_what_holds_it() {
        // The order decides which blank node a store meets first (SPEC §7.6).
        let got = turtle("PREFIX ex: <http://ex/>\nex:s ex:p [ ex:q [ ex:r ex:o ] ; ex:t ( [ ex:u 1 ] ) ] .");
        assert_eq!(
            got,
            [
                "_:B[]2 <http://ex/r> <http://ex/o> .".replace("[]", "X5BX5D"),
                "_:B[]1 <http://ex/q> _:B[]2 .".replace("[]", "X5BX5D"),
                format!("_:B[]3 <http://ex/u> \"1\"^^<{X}integer> .").replace("[]", "X5BX5D"),
                "_:B[]1 <http://ex/t> ( _:B[]3 ) .".replace("[]", "X5BX5D"),
                "<http://ex/s> <http://ex/p> _:B[]1 .".replace("[]", "X5BX5D"),
            ]
        );
    }

    #[test]
    fn triple_terms_reified_triples_and_annotations() {
        let reifies = "<http://www.w3.org/1999/02/22-rdf-syntax-ns#reifies>";
        let got = turtle(
            "PREFIX : <http://ex/>\n:s :p <<( :a :b <<( :x :y 42 )>> )>> .\n<< :a :b :c ~ :r >> :q :z .\n:s :p :o ~ :r2 {| :src :w |} {| :n 1 |} .",
        );
        let anon = |n: u32| format!("_:BX5BX5D{n}");
        assert_eq!(
            got,
            [
                format!(
                    "<http://ex/s> <http://ex/p> <<( <http://ex/a> <http://ex/b> <<( <http://ex/x> <http://ex/y> \"42\"^^<{X}integer> )>> )>> ."
                ),
                format!("<http://ex/r> {reifies} <<( <http://ex/a> <http://ex/b> <http://ex/c> )>> ."),
                "<http://ex/r> <http://ex/q> <http://ex/z> .".to_owned(),
                "<http://ex/s> <http://ex/p> <http://ex/o> .".to_owned(),
                format!("<http://ex/r2> {reifies} <<( <http://ex/s> <http://ex/p> <http://ex/o> )>> ."),
                "<http://ex/r2> <http://ex/src> <http://ex/w> .".to_owned(),
                format!("{} {reifies} <<( <http://ex/s> <http://ex/p> <http://ex/o> )>> .", anon(1)),
                format!("{} <http://ex/n> \"1\"^^<{X}integer> .", anon(1)),
            ]
        );
    }

    #[test]
    fn trig_graphs() {
        let got = trig(
            "PREFIX : <http://ex/>\n:s :p :o .\n:g { :s :p 1 . :s :q 2 }\nGRAPH _:b { :s :p 3 }\n{ :d :p 4 . }\n[] { :s :p 5 }\n[ :p 6 ] .\n:g2 { }",
        );
        assert_eq!(
            got,
            [
                "<http://ex/s> <http://ex/p> <http://ex/o> .".to_owned(),
                format!("<http://ex/s> <http://ex/p> \"1\"^^<{X}integer> <http://ex/g> ."),
                format!("<http://ex/s> <http://ex/q> \"2\"^^<{X}integer> <http://ex/g> ."),
                format!("<http://ex/s> <http://ex/p> \"3\"^^<{X}integer> _:Bb ."),
                format!("<http://ex/d> <http://ex/p> \"4\"^^<{X}integer> ."),
                format!("<http://ex/s> <http://ex/p> \"5\"^^<{X}integer> _:BX5BX5D1 ."),
                format!("_:BX5BX5D2 <http://ex/p> \"6\"^^<{X}integer> ."),
            ]
        );
    }

    #[test]
    fn names_and_numbers_at_a_full_stop() {
        let got = turtle(
            "PREFIX ex: <http://ex/>\nex:s ex:p ex:o.\nex:a.b ex:p 1.\nex:s ex:p 1.5.\nex:s ex:p ex:%41\\~x, ex:1a:b, .5, +1, 1.e2 .\n_:b.c ex:p _:d.",
        );
        assert_eq!(
            got,
            [
                "<http://ex/s> <http://ex/p> <http://ex/o> .".to_owned(),
                format!("<http://ex/a.b> <http://ex/p> \"1\"^^<{X}integer> ."),
                format!("<http://ex/s> <http://ex/p> \"1.5\"^^<{X}decimal> ."),
                "<http://ex/s> <http://ex/p> <http://ex/%41~x> .".to_owned(),
                "<http://ex/s> <http://ex/p> <http://ex/1a:b> .".to_owned(),
                format!("<http://ex/s> <http://ex/p> \".5\"^^<{X}decimal> ."),
                format!("<http://ex/s> <http://ex/p> \"+1\"^^<{X}integer> ."),
                format!("<http://ex/s> <http://ex/p> \"1.e2\"^^<{X}double> ."),
                "_:Bb.c <http://ex/p> _:Bd .".replace("b.c", "bX2Ec"),
            ]
        );
    }

    #[test]
    fn what_jena_lets_pass() {
        // A directive without its full stop, a last statement without one, white space
        // before @ and ^^, a version directive glued to the directive after it.
        let got = turtle(
            "@prefix ex: <http://ex/>\nVERSION \"1.2\"\n@prefix e2: <http://e2/> .\nex:s ex:p \"a\" @en , \"5\" ^^ ex:dt\n; e2:q <_:named>",
        );
        assert_eq!(
            got,
            [
                "<http://ex/s> <http://ex/p> \"a\"@en .",
                "<http://ex/s> <http://ex/p> \"5\"^^<http://ex/dt> .",
                "<http://ex/s> <http://e2/q> _:Bnamed ."
            ]
        );
    }

    #[test]
    fn errors_say_where() {
        for (text, what) in [
            ("<http://ex/s> <http://ex/p> .", "line 1"),
            ("ex:s ex:p ex:o .", "undefined prefix"),
            ("<s> <p> \"x\"@en--up .", "base direction"),
            ("<s> <p> <o> ;; <p2> <o2> .\n<s> <p>", "line 2"),
            ("<s> <p> ( 1 2", "unterminated"),
            ("<s> <p> TRUE .", "unrecognized keyword"),
            ("<s> <p> undef .", "unrecognized keyword"),
            ("<s> <p o> <o> .", "space in an IRI"),
            ("<s> <p> \"a\nb\" .", "line break in a string"),
            ("@forall <x> .", "unrecognized directive"),
            ("<s> <p> <<( <a> <b> )>> .", "triple term"),
            ("<s> <p> <o> {| |} .", "empty annotation"),
        ] {
            let e = lines(text, false).unwrap_err().to_string();
            assert!(e.contains(what), "{text:?}: {e}");
        }
        assert!(lines(":g { <s> <p> <o> ", true).is_err());
        assert!(lines("GRAPH { <s> <p> <o> }", true).is_err());
    }
}
