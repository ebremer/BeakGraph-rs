//! The lexical forms of `cdt:List` and `cdt:Map` literals (SPARQL CDTs), as
//! far as a build needs them: whether one is well-formed, by the grammar of
//! Jena's parser for them (`CDTLiteralParser`), which the reference's
//! parsers apply to every such literal they read; and whether its value
//! holds a blank node or a relative IRI, which the reference does not store
//! (`CdtTerms.requireStorable`). The store keeps the lexical form verbatim
//! and orders by it; the value is not kept.

use crate::term::has_scheme;

/// What a well-formed composite holds that a store cannot keep faithfully.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Contents {
    /// A blank node, at any depth: its label would no longer name the graph's node.
    pub blank_node: bool,
    /// A relative IRI (or one under the sentinel base), at any depth: it is
    /// neither relativized nor resolved, so it would name another resource.
    pub relative_iri: bool,
}

#[derive(Clone, Debug, PartialEq)]
enum Token {
    LBracket,
    RBracket,
    LBrace,
    RBrace,
    Comma,
    Colon,
    Caret2,
    Iri(String),
    Blank,
    Str,
    LangTag,
    Number,
    True,
    False,
    Null,
}

struct Lexer<'a> {
    s: &'a [u8],
    at: usize,
}

impl Lexer<'_> {
    fn next(&mut self) -> Result<Option<Token>, String> {
        while self.at < self.s.len() && matches!(self.s[self.at], b' ' | b'\t' | b'\n' | b'\r' | 0x0c) {
            self.at += 1;
        }
        let Some(&c) = self.s.get(self.at) else { return Ok(None) };
        let rest = &self.s[self.at..];
        let single = |t: Token, me: &mut Self| {
            me.at += 1;
            Ok(Some(t))
        };
        match c {
            b'[' => single(Token::LBracket, self),
            b']' => single(Token::RBracket, self),
            b'{' => single(Token::LBrace, self),
            b'}' => single(Token::RBrace, self),
            b',' => single(Token::Comma, self),
            b':' => single(Token::Colon, self),
            b'^' if rest.starts_with(b"^^") => {
                self.at += 2;
                Ok(Some(Token::Caret2))
            }
            b'<' => {
                let mut i = 1;
                while let Some(&b) = rest.get(i) {
                    match b {
                        b'>' => {
                            let iri = String::from_utf8_lossy(&rest[1..i]).into_owned();
                            self.at += i + 1;
                            return Ok(Some(Token::Iri(iri)));
                        }
                        b'<' | b'"' | b'{' | b'}' | b'|' | b'^' | b'`' | b'\\' | 0..=0x20 => break,
                        _ => i += 1,
                    }
                }
                Err("an IRI that does not close".into())
            }
            b'_' if rest.starts_with(b"_:") => {
                let mut i = 2;
                let first = std::str::from_utf8(&rest[2..]).ok().and_then(|t| t.chars().next());
                match first {
                    Some(ch) if ch.is_alphanumeric() || ch == '_' => i += ch.len_utf8(),
                    _ => return Err("a blank node without a label".into()),
                }
                let text = std::str::from_utf8(&rest[i..]).unwrap_or("");
                let mut last_dot = false;
                for ch in text.chars() {
                    if ch.is_alphanumeric() || matches!(ch, '_' | '-' | '\u{B7}') {
                        i += ch.len_utf8();
                        last_dot = false;
                    } else if ch == '.' {
                        i += 1;
                        last_dot = true;
                    } else {
                        break;
                    }
                }
                if last_dot {
                    i -= 1;
                }
                self.at += i;
                Ok(Some(Token::Blank))
            }
            b'"' | b'\'' => {
                let long = rest.len() >= 3 && rest[1] == c && rest[2] == c;
                let mut i = if long { 3 } else { 1 };
                loop {
                    let Some(&b) = rest.get(i) else { return Err("a string that does not close".into()) };
                    if b == b'\\' {
                        match rest.get(i + 1) {
                            Some(b't' | b'b' | b'n' | b'r' | b'f' | b'\\' | b'"' | b'\'') => i += 2,
                            _ => return Err("an escape a string may not hold".into()),
                        }
                        continue;
                    }
                    if long {
                        if b == c && rest.get(i + 1) == Some(&c) && rest.get(i + 2) == Some(&c) {
                            self.at += i + 3;
                            return Ok(Some(Token::Str));
                        }
                    } else if b == c {
                        self.at += i + 1;
                        return Ok(Some(Token::Str));
                    } else if b == b'\n' || b == b'\r' {
                        return Err("a line end in a short string".into());
                    }
                    i += 1;
                }
            }
            b'@' => {
                let mut i = 1;
                while rest.get(i).is_some_and(u8::is_ascii_alphabetic) {
                    i += 1;
                }
                if i == 1 {
                    return Err("an @ without a language tag".into());
                }
                while rest.get(i) == Some(&b'-') && rest.get(i + 1).is_some_and(u8::is_ascii_alphanumeric) {
                    i += 1;
                    while rest.get(i).is_some_and(u8::is_ascii_alphanumeric) {
                        i += 1;
                    }
                }
                self.at += i;
                Ok(Some(Token::LangTag))
            }
            b'+' | b'-' | b'.' | b'0'..=b'9' => {
                let mut i = usize::from(matches!(c, b'+' | b'-'));
                let digits = |i: &mut usize| {
                    let start = *i;
                    while rest.get(*i).is_some_and(u8::is_ascii_digit) {
                        *i += 1;
                    }
                    *i - start
                };
                let whole = digits(&mut i);
                let mut fraction = 0;
                if rest.get(i) == Some(&b'.') && rest.get(i + 1).is_some_and(u8::is_ascii_digit) {
                    i += 1;
                    fraction = digits(&mut i);
                } else if rest.get(i) == Some(&b'.') && whole > 0 && matches!(rest.get(i + 1), Some(b'e' | b'E')) {
                    i += 1;
                }
                if whole == 0 && fraction == 0 {
                    return Err("a sign or point that is not a number".into());
                }
                if matches!(rest.get(i), Some(b'e' | b'E')) {
                    let mut j = i + 1;
                    if matches!(rest.get(j), Some(b'+' | b'-')) {
                        j += 1;
                    }
                    if rest.get(j).is_some_and(u8::is_ascii_digit) {
                        i = j;
                        digits(&mut i);
                    }
                }
                self.at += i;
                Ok(Some(Token::Number))
            }
            _ => {
                for (word, token) in [(&b"true"[..], Token::True), (b"false", Token::False), (b"null", Token::Null)] {
                    if rest.starts_with(word) {
                        self.at += word.len();
                        return Ok(Some(token));
                    }
                }
                Err(format!("'{}' where a term belongs", String::from_utf8_lossy(&rest[..rest.len().min(12)])))
            }
        }
    }
}

struct Parser<'a> {
    lexer: Lexer<'a>,
    peeked: Option<Option<Token>>,
    contents: Contents,
    depth: usize,
}

impl Parser<'_> {
    fn peek(&mut self) -> Result<Option<&Token>, String> {
        if self.peeked.is_none() {
            self.peeked = Some(self.lexer.next()?);
        }
        Ok(self.peeked.as_ref().expect("peeked").as_ref())
    }

    fn take(&mut self) -> Result<Option<Token>, String> {
        self.peek()?;
        Ok(self.peeked.take().expect("peeked"))
    }

    fn expect(&mut self, t: Token) -> Result<(), String> {
        match self.take()? {
            Some(got) if got == t => Ok(()),
            other => Err(format!("{t:?} expected, found {other:?}")),
        }
    }

    fn iri(&mut self, iri: &str) {
        if !has_scheme(iri) || iri.starts_with("http://beakgraph.invalid/") {
            self.contents.relative_iri = true;
        }
    }

    /// A string, with its language tag or datatype.
    fn literal_rest(&mut self) -> Result<(), String> {
        match self.peek()? {
            Some(Token::LangTag) => {
                self.take()?;
            }
            Some(Token::Caret2) => {
                self.take()?;
                match self.take()? {
                    // A datatype is not a value the store would misname.
                    Some(Token::Iri(_)) => {}
                    other => return Err(format!("a datatype IRI expected, found {other:?}")),
                }
            }
            _ => {}
        }
        Ok(())
    }

    fn element(&mut self, key: bool) -> Result<(), String> {
        match self.take()? {
            Some(Token::Iri(iri)) => self.iri(&iri),
            Some(Token::Str) => self.literal_rest()?,
            Some(Token::Number | Token::True | Token::False) => {}
            Some(Token::Blank) if !key => self.contents.blank_node = true,
            Some(Token::Null) if !key => {}
            Some(Token::LBracket) if !key => self.list_body()?,
            Some(Token::LBrace) if !key => self.map_body()?,
            other => return Err(format!("{other:?} where a {} belongs", if key { "map key" } else { "value" })),
        }
        Ok(())
    }

    fn nested(&mut self) -> Result<(), String> {
        self.depth += 1;
        if self.depth > 512 {
            return Err("nested too deep".into());
        }
        Ok(())
    }

    fn list_body(&mut self) -> Result<(), String> {
        self.nested()?;
        if self.peek()? == Some(&Token::RBracket) {
            self.take()?;
        } else {
            loop {
                self.element(false)?;
                match self.take()? {
                    Some(Token::Comma) => {}
                    Some(Token::RBracket) => break,
                    other => return Err(format!("',' or ']' expected, found {other:?}")),
                }
            }
        }
        self.depth -= 1;
        Ok(())
    }

    fn map_body(&mut self) -> Result<(), String> {
        self.nested()?;
        if self.peek()? == Some(&Token::RBrace) {
            self.take()?;
        } else {
            loop {
                self.element(true)?;
                self.expect(Token::Colon)?;
                self.element(false)?;
                match self.take()? {
                    Some(Token::Comma) => {}
                    Some(Token::RBrace) => break,
                    other => return Err(format!("',' or '}}' expected, found {other:?}")),
                }
            }
        }
        self.depth -= 1;
        Ok(())
    }
}

/// Reads the lexical form of a `cdt:Map` (when `map`) or `cdt:List`: what
/// its value holds, or why it is not one.
pub fn check(lexical: &str, map: bool) -> Result<Contents, String> {
    let mut p = Parser { lexer: Lexer { s: lexical.as_bytes(), at: 0 }, peeked: None, contents: Contents::default(), depth: 0 };
    if map {
        p.expect(Token::LBrace)?;
        p.map_body()?;
    } else {
        p.expect(Token::LBracket)?;
        p.list_body()?;
    }
    match p.take()? {
        None => Ok(p.contents),
        Some(t) => Err(format!("{t:?} after the end")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The reference's verdict on each (`java -jar BeakGraph-0.20.0.jar` over a Turtle document of the literal).
    #[test]
    fn as_the_reference_reads_them() {
        let ok = Contents::default();
        let blank = Contents { blank_node: true, relative_iri: false };
        let relative = Contents { blank_node: false, relative_iri: true };
        for (lexical, map, expected) in [
            ("[1, 2]", false, Some(ok)),
            ("[1, <rel>]", false, Some(relative)),
            ("[1, <http://ex/a>]", false, Some(ok)),
            ("[1, _:b]", false, Some(blank)),
            ("[1, 2", false, None),
            ("{<rel> : 1}", true, Some(relative)),
            ("{\"k\" : <rel>}", true, Some(relative)),
            ("[[<rel>]]", false, Some(relative)),
            ("[\"<rel>\"]", false, Some(ok)),
            ("[ex:a]", false, None),
            ("not a list", false, None),
            ("{}", true, Some(ok)),
            ("[]", false, Some(ok)),
            ("[1, \"_:b\"]", false, Some(ok)),
            ("[\"c\"^^<reldt>]", false, Some(ok)),
            ("[null, true, 1.5e3, \"a\"@en]", false, Some(ok)),
            ("[<#x>]", false, Some(relative)),
            ("{1 2}", true, None),
            ("[1]", true, None),
            ("  [ 1 ,2 ]  ", false, Some(ok)),
        ] {
            assert_eq!(check(lexical, map).ok(), expected, "{lexical}");
        }
    }
}
