//! The patterns of `REGEX` and `REPLACE`.
//!
//! SPARQL has them from XPath, the reference reads them as Java does
//! (`java.util.regex`), and the engine here is Rust's `regex`, which takes no
//! longer than a text is long whatever the pattern, and so knows no
//! look-around and no back-reference. Each pattern is read here first and made
//! one for that engine:
//!
//! - **What XPath says is kept**, where Java says otherwise: `\w` and `\d` are
//!   Unicode's word characters and digits, `é` and `٣` among them, and `$` is
//!   the end of the text only, not the place before a last line feed.
//! - **`\s`** is the white space of ASCII, and **`.`** no line feed and no
//!   carriage return: so XPath 3.1 has them (a vertical tab and a form feed
//!   apart), and Java.
//! - **What Java alone has is Java's**: `\Q...\E`, `\h`, `\v`, `\R`, `\Z`,
//!   `\e`, `\cX`, `\0n`, `\p{Punct}` and its kin, a `\<` that is a `<`.
//!
//! A pattern with a look-ahead or a look-behind, a back-reference, an atomic
//! group or a possessive quantifier is for `fancy-regex`, which goes back and
//! tries again, as Java does. Such a pattern can take as good as for ever on a
//! short text. After [`TRIES`] the query ends with an error that says so, and
//! with one where a pattern Java reads is too much for the engine: a row left
//! out would be an answer that is wrong without a word.

use std::collections::HashMap;
use std::ops::Range;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use super::limits;
use crate::Error;

/// What `spareval` lets a compiled pattern take, and what one does here.
const SIZE: usize = 1_000_000;

/// How often `fancy-regex` may go back in one search: a second or two of it.
const TRIES: usize = 20_000_000;

/// A search that takes longer looks at the query's switch itself.
const LONG: Duration = Duration::from_millis(1);

/// Classes in one another, as `regex` has them.
const DEEPEST: usize = 250;

/// The compiled patterns a query keeps.
const KEPT: usize = 64;

/// The white space of ASCII, for a class.
const SPACE: &str = r"\t\n\x0B\x0C\r\x20";
/// Java's `\h` and `\v`, for a class.
const HORIZONTAL: &str = r"\x20\t\xA0\x{1680}\x{180E}\x{2000}-\x{200A}\x{202F}\x{205F}\x{3000}";
const VERTICAL: &str = r"\n\x0B\x0C\r\x{85}\x{2028}\x{2029}";

/// A pattern compiled.
pub(super) enum Pattern {
    Plain(regex::Regex),
    Fancy(fancy_regex::Regex),
}

/// Where the groups of a match are, the match itself the first.
pub(super) enum Groups {
    Plain(regex::CaptureLocations),
    Fancy(Vec<Option<Range<usize>>>),
}

impl Groups {
    /// Where group `n` is, if it is part of the match.
    pub(super) fn get(&self, n: usize) -> Option<Range<usize>> {
        match self {
            Groups::Plain(found) => found.get(n).map(|(start, end)| start..end),
            Groups::Fancy(found) => found.get(n).cloned().flatten(),
        }
    }
}

impl Pattern {
    /// `pattern` with `flags`; `None` where it is none, or a flag is not `i`,
    /// `m`, `s`, `x` or `q`. One the engine cannot take, though it is a
    /// pattern, ends the query.
    pub(super) fn new(pattern: &str, flags: &str) -> Option<Pattern> {
        match Pattern::compiled(pattern, flags) {
            Ok(compiled) => compiled,
            Err(why) => {
                crate::remote::stop(Error::Query(format!("a pattern of REGEX or REPLACE is not supported: {why}")));
                None
            }
        }
    }

    /// `pattern` with `flags`: `Ok(None)` where it is none, `Err`, which says why, where the engine cannot take it.
    fn compiled(pattern: &str, flags: &str) -> Result<Option<Pattern>, String> {
        let Some((pattern, flags)) = read(pattern, flags) else { return Ok(None) };
        if pattern.fancy {
            let mut builder = fancy_regex::RegexBuilder::new(&pattern.text);
            builder.case_insensitive(flags.contains('i')).multi_line(flags.contains('m')).dot_matches_new_line(flags.contains('s'));
            builder.delegate_size_limit(SIZE).max_prog_size(SIZE).backtrack_limit(TRIES);
            return match builder.build() {
                Ok(r) => Ok(Some(Pattern::Fancy(r))),
                Err(e) => {
                    use fancy_regex::{Error as Refusal, ParseError};
                    if let Refusal::CompileError(_)
                    | Refusal::ParseError(_, ParseError::TargetNotRepeatable | ParseError::RecursionExceeded) = e
                    {
                        return Err(e.to_string());
                    }
                    Ok(None)
                }
            };
        }
        match plain(&pattern.text, &flags) {
            Ok(r) => Ok(Some(Pattern::Plain(r))),
            Err(e @ regex::Error::CompiledTooBig(_)) => Err(e.to_string()),
            Err(_) => Ok(None),
        }
    }

    /// How many groups the pattern has, itself the first.
    pub(super) fn len(&self) -> usize {
        match self {
            Pattern::Plain(r) => r.captures_len(),
            Pattern::Fancy(r) => r.captures_len(),
        }
    }

    /// Room for the groups of a match.
    pub(super) fn groups(&self) -> Groups {
        match self {
            Pattern::Plain(r) => Groups::Plain(r.capture_locations()),
            Pattern::Fancy(_) => Groups::Fancy(Vec::new()),
        }
    }

    pub(super) fn matches(&self, text: &str) -> bool {
        match self {
            Pattern::Plain(r) => r.is_match(text),
            Pattern::Fancy(r) => tried(|| r.is_match(text)),
        }
    }

    /// The first match from `from` on; its groups in `groups`, if they are wanted.
    pub(super) fn find(&self, text: &str, from: usize, groups: Option<&mut Groups>) -> Option<Range<usize>> {
        match (self, groups) {
            (Pattern::Plain(r), Some(Groups::Plain(groups))) => r.captures_read_at(groups, text, from).map(|m| m.range()),
            (Pattern::Plain(r), _) => r.find_at(text, from).map(|m| m.range()),
            (Pattern::Fancy(r), Some(Groups::Fancy(groups))) => {
                let found = tried(|| r.captures_from_pos(text, from))?;
                groups.clear();
                groups.extend((0..found.len()).map(|n| found.get(n).map(|m| m.range())));
                found.get(0).map(|m| m.range())
            }
            (Pattern::Fancy(r), _) => tried(|| r.find_from_pos(text, from)).map(|m| m.range()),
        }
    }
}

/// What a `search` of `fancy-regex` gives. One that went back too often, or keeps
/// too many places to go back to, ends the query; and after a long one the
/// query's switch is looked at, which the search does not do.
fn tried<T: Default>(search: impl FnOnce() -> fancy_regex::Result<T>) -> T {
    let start = Instant::now();
    let found = search();
    if start.elapsed() > LONG {
        limits::now();
    }
    found.unwrap_or_else(|e| {
        crate::remote::stop(Error::Query(format!("a pattern of REGEX or REPLACE is too much for a text: {e}")));
        T::default()
    })
}

fn plain(pattern: &str, flags: &str) -> std::result::Result<regex::Regex, regex::Error> {
    let mut builder = regex::RegexBuilder::new(pattern);
    builder.size_limit(SIZE);
    builder.case_insensitive(flags.contains('i')).multi_line(flags.contains('m')).dot_matches_new_line(flags.contains('s'));
    builder.build()
}

/// `pattern` and `flags` as `spareval` is to have them, whose own engine is
/// `regex` too; `None` where that is not for this pattern, or it is none.
pub(super) fn native(pattern: &str, flags: &str) -> Option<(String, String)> {
    let (pattern, flags) = read(pattern, flags)?;
    (!pattern.fancy && plain(&pattern.text, &flags).is_ok()).then_some((pattern.text, flags))
}

/// An error if `pattern`, written in the query, is no pattern, or `flags` are none.
pub(super) fn check(pattern: &str, flags: &str) -> crate::Result<()> {
    if let Some(flag) = flags.chars().find(|f| !is_flag(*f)) {
        return Err(Error::Query(format!("{flag:?} is no flag of REGEX and REPLACE, which has i, m, s, x and q")));
    }
    match Pattern::compiled(pattern, flags) {
        Ok(None) => {
            let shown: String = pattern.chars().take(100).collect();
            Err(Error::Query(format!("a pattern of REGEX or REPLACE is no regular expression: {shown:?}")))
        }
        // What the engine cannot take is told where it is evaluated.
        _ => Ok(()),
    }
}

/// The patterns a query has compiled, by their flags and text.
#[derive(Clone, Default)]
pub(super) struct Patterns(Arc<Mutex<HashMap<String, Compiled>>>);

/// The patterns under some flags, `None` for one that is none.
type Compiled = HashMap<String, Option<Arc<Pattern>>>;

impl Patterns {
    pub(super) fn get(&self, pattern: &str, flags: &str) -> Option<Arc<Pattern>> {
        let mut kept = self.0.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(compiled) = kept.get(flags).and_then(|of| of.get(pattern)) {
            return compiled.clone();
        }
        if kept.values().map(HashMap::len).sum::<usize>() >= KEPT {
            kept.clear();
        }
        let compiled = Pattern::new(pattern, flags).map(Arc::new);
        kept.entry(flags.to_owned()).or_default().insert(pattern.to_owned(), compiled.clone());
        compiled
    }
}

/// A pattern made one for `regex`, or for `fancy-regex`, which reads those as well.
struct Made {
    text: String,
    fancy: bool,
}

fn is_flag(f: char) -> bool {
    matches!(f, 'i' | 'm' | 's' | 'x' | 'q')
}

/// `pattern` made one for the engines here, and those of `flags` it still needs.
fn read(pattern: &str, flags: &str) -> Option<(Made, String)> {
    if !flags.chars().all(is_flag) {
        return None;
    }
    let has = |f: char| flags.contains(f);
    let mut reader = Reader {
        chars: if has('q') { pattern.chars().map(|c| (c, true)).collect() } else { unquoted(pattern) },
        at: 0,
        flags: Flags { dotall: has('s'), comments: has('x'), ..Flags::default() },
        groups: Vec::new(),
        begun: 0,
        named: 0,
        classes: 0,
        out: String::with_capacity(pattern.len() + 16),
        fancy: false,
        plain: false,
    };
    while let Some((c, quoted)) = reader.next() {
        reader.element(c, quoted)?;
    }
    // Something `regex` reads and Java does not, beside what `regex` does not read.
    if reader.fancy && reader.plain {
        return None;
    }
    // A back-reference to a group there is not matches nothing. It has one digit.
    for number in reader.begun + 1..=reader.named {
        reader.out = reader.out.replace(&format!("(?:\\{number})"), "(?!)");
    }
    let flags = ['i', 'm', 's'].into_iter().filter(|f| has(*f)).collect();
    Some((Made { text: reader.out, fancy: reader.fancy }, flags))
}

/// The characters of `pattern`, with those between `\Q` and `\E` marked as
/// standing for themselves: Java takes these out before it reads a pattern,
/// wherever in it they are.
fn unquoted(pattern: &str) -> Vec<(char, bool)> {
    let mut chars = Vec::with_capacity(pattern.len());
    let mut rest = pattern;
    while let Some(at) = rest.find('\\') {
        chars.extend(rest[..at].chars().map(|c| (c, false)));
        rest = &rest[at..];
        if let Some(quoted) = rest.strip_prefix("\\Q") {
            let (quoted, after) = quoted.split_once("\\E").unwrap_or((quoted, ""));
            chars.extend(quoted.chars().map(|c| (c, true)));
            rest = after;
        } else {
            // The backslash and what it escapes, which may be a backslash.
            let end = rest.chars().take(2).map(char::len_utf8).sum();
            chars.extend(rest[..end].chars().map(|c| (c, false)));
            rest = &rest[end..];
        }
    }
    chars.extend(rest.chars().map(|c| (c, false)));
    chars
}

/// The flags a part of a pattern is under that its text is made by.
#[derive(Clone, Copy, Default)]
struct Flags {
    /// `s`: `.` is any character.
    dotall: bool,
    /// `x`: white space is left out, and what follows a `#` on its line.
    comments: bool,
    /// Java's `d`: a line feed alone ends a line.
    unix: bool,
    /// Java's `U`: `\s` is Unicode's white space.
    unicode: bool,
}

struct Reader {
    chars: Vec<(char, bool)>,
    at: usize,
    flags: Flags,
    /// The flags to go back to at the end of each group begun.
    groups: Vec<Flags>,
    /// The groups begun that a back-reference may name by number.
    begun: usize,
    /// The last group one names.
    named: usize,
    /// The classes it is in.
    classes: usize,
    out: String,
    /// Whether it is for `fancy-regex`.
    fancy: bool,
    /// Whether something in it is `regex`'s own.
    plain: bool,
}

impl Reader {
    /// The next character that is not left out, and whether it was quoted.
    fn next(&mut self) -> Option<(char, bool)> {
        self.skip();
        let next = self.chars.get(self.at).copied();
        self.at += usize::from(next.is_some());
        next
    }

    /// Goes past what the flag `x` leaves out.
    fn skip(&mut self) {
        while self.flags.comments {
            match self.chars.get(self.at) {
                Some((c, false)) if space(*c) => self.at += 1,
                Some(('#', false)) => {
                    while self.chars.get(self.at).is_some_and(|(c, _)| !matches!(c, '\n' | '\r')) {
                        self.at += 1;
                    }
                }
                _ => break,
            }
        }
    }

    /// Whether the characters from here on are these, none of them quoted.
    fn ahead(&self, s: &str) -> bool {
        let mut chars = self.chars[self.at..].iter();
        s.chars().all(|c| chars.next() == Some(&(c, false)))
    }

    /// Takes them, if they are.
    fn take(&mut self, s: &str) -> bool {
        let ahead = self.ahead(s);
        self.at += if ahead { s.chars().count() } else { 0 };
        ahead
    }

    /// What is before `end`, which is taken too.
    fn until(&mut self, end: char) -> Option<String> {
        let len = self.chars[self.at..].iter().position(|c| *c == (end, false))?;
        let text = self.chars[self.at..self.at + len].iter().map(|(c, _)| c).collect();
        self.at += len + 1;
        Some(text)
    }

    /// Up to `most` digits in `radix`, as the number they are.
    fn digits(&mut self, radix: u32, most: usize) -> Option<u32> {
        let digits = self.chars[self.at..].iter().take(most).map_while(|(c, _)| c.to_digit(radix));
        let (n, number) = digits.fold((0, 0), |(n, number), d| (n + 1, number * radix + d));
        self.at += n;
        (n > 0).then_some(number)
    }

    /// `c` standing for itself.
    fn literal(&mut self, c: char) {
        if c.is_ascii_alphanumeric() || !c.is_ascii() && !c.is_whitespace() {
            self.out.push(c);
        } else {
            self.out.push_str(&format!("\\x{{{:X}}}", c as u32));
        }
    }

    /// Something of a pattern outside a class, begun by `c`.
    fn element(&mut self, c: char, quoted: bool) -> Option<()> {
        match c {
            _ if quoted => self.literal(c),
            '\\' => self.escape()?,
            '[' => self.class()?,
            '(' => self.group()?,
            ')' => {
                if let Some(before) = self.groups.pop() {
                    self.flags = before;
                }
                self.out.push(c);
            }
            '.' if self.flags.dotall => self.out.push(c),
            '.' => self.out.push_str(if self.flags.unix { r"[^\n]" } else { r"[^\n\r]" }),
            '*' | '+' | '?' => self.quantifier(c)?,
            '{' => {
                self.out.push(c);
                let len = self.chars[self.at..].iter().take_while(|(c, _)| c.is_ascii_digit() || *c == ',').count();
                let bounds = &self.chars[self.at..self.at + len];
                if self.chars.get(self.at + len) == Some(&('}', false)) && bounds.first().is_some_and(|(c, _)| *c != ',') {
                    self.out.extend(bounds.iter().map(|(c, _)| c));
                    self.at += len + 1;
                    self.quantifier('}')?;
                }
            }
            c => self.out.push(c),
        }
        Some(())
    }

    /// The end of a quantifier, `c`: a `?` after it makes it reluctant, a `+`
    /// possessive. There is nothing for one more to repeat, which `regex` takes.
    fn quantifier(&mut self, c: char) -> Option<()> {
        self.out.push(c);
        self.skip();
        if self.take("?") {
            self.out.push('?');
        } else if self.take("+") {
            self.out.push('+');
            self.fancy = true;
        }
        self.skip();
        (!["*", "+", "?"].iter().any(|q| self.ahead(q))).then_some(())
    }

    /// The beginning of a group, or flags for the rest of one, past its `(`.
    fn group(&mut self) -> Option<()> {
        let before = self.flags;
        if !self.take("?") {
            self.groups.push(before);
            self.begun += 1;
            self.out.push('(');
            return Some(());
        }
        for begun in ["=", "!", "<=", "<!", ">"] {
            if self.take(begun) {
                self.fancy = true;
                self.groups.push(before);
                self.out.push_str("(?");
                self.out.push_str(begun);
                return Some(());
            }
        }
        if self.ahead("<") || self.ahead("P") {
            // A named group; `(?P<name>...)` is `regex`'s alone.
            self.plain |= self.ahead("P");
            self.groups.push(before);
            self.begun += 1;
            self.out.push_str("(?");
            return Some(());
        }
        let mut on = true;
        let mut kept = String::new();
        loop {
            let c = self.chars.get(self.at)?.0;
            self.at += 1;
            match c {
                '-' if on => {
                    on = false;
                    kept.push('-');
                }
                'x' => self.flags.comments = on,
                'd' => self.flags.unix = on,
                'U' => self.flags.unicode = on,
                // Java's Unicode case, which is the only one here.
                'u' => {}
                's' => {
                    self.flags.dotall = on;
                    kept.push(c);
                }
                'i' | 'm' => kept.push(c),
                ':' | ')' => {
                    let kept = kept.strip_suffix('-').unwrap_or(&kept);
                    if c == ':' {
                        self.groups.push(before);
                    }
                    if c == ':' || !kept.is_empty() {
                        self.out.push_str(&format!("(?{kept}{c}"));
                    }
                    return Some(());
                }
                _ => return None,
            }
        }
    }

    /// An escape outside a class, past its backslash.
    fn escape(&mut self) -> Option<()> {
        let (c, quoted) = *self.chars.get(self.at)?;
        if !quoted {
            match c {
                '1'..='9' => return self.reference(),
                'k' => {
                    self.at += 1;
                    let name = self.take("<").then(|| self.until('>')).flatten()?;
                    self.fancy = true;
                    self.out.push_str(&format!("(?:\\k<{name}>)"));
                    return Some(());
                }
                'R' => {
                    self.at += 1;
                    self.out.push_str(&format!("(?:\\r\\n|[{VERTICAL}])"));
                    return Some(());
                }
                'Z' => {
                    self.at += 1;
                    self.fancy = true;
                    // The end of the last line; not between a carriage return and its line feed.
                    let end = if self.flags.unix { r"\n" } else { r"\r\n|(?<!\r)\n|[\r\x{85}\x{2028}\x{2029}]" };
                    self.out.push_str(&format!("(?=(?:{end})?\\z)"));
                    return Some(());
                }
                'G' => {
                    self.at += 1;
                    self.fancy = true;
                    self.out.push_str("\\G");
                    return Some(());
                }
                'A' | 'z' | 'b' | 'B' => {
                    self.at += 1;
                    // `\b{start}` and its like are `regex`'s alone.
                    self.plain |= self.ahead("{");
                    self.out.push('\\');
                    self.out.push(c);
                    return Some(());
                }
                _ => {}
            }
        }
        match self.set()? {
            Set::One(c) => self.literal(c),
            Set::Of(set) => self.out.push_str(&format!("[{set}]")),
            Set::Not(set) => self.out.push_str(&format!("[^{set}]")),
            Set::Engine(text) => self.out.push_str(&text),
        }
        Some(())
    }

    /// A back-reference by number: a digit more is the number's as long as
    /// there is such a group so far.
    fn reference(&mut self) -> Option<()> {
        let mut number = self.digits(10, 1)? as usize;
        while let Some((c, false)) = self.chars.get(self.at)
            && let Some(digit) = c.to_digit(10)
            && number * 10 + (digit as usize) <= self.begun
        {
            number = number * 10 + digit as usize;
            self.at += 1;
        }
        self.fancy = true;
        self.named = self.named.max(number);
        self.out.push_str(&format!("(?:\\{number})"));
        Some(())
    }

    /// An escape that stands for a character or for one of several, past its
    /// backslash, in a class or not.
    fn set(&mut self) -> Option<Set> {
        let (c, quoted) = *self.chars.get(self.at)?;
        self.at += 1;
        if quoted || !c.is_ascii_alphanumeric() {
            return Some(Set::One(c));
        }
        let one = |code: u32| char::from_u32(code).map(Set::One);
        match c {
            't' => one(9),
            'n' => one(10),
            'r' => one(13),
            'f' => one(12),
            'a' => one(7),
            'e' => one(27),
            's' | 'S' if self.flags.unicode => Some(Set::Engine(format!("\\{c}"))),
            's' => Some(Set::Of(SPACE.into())),
            'S' => Some(Set::Not(SPACE.into())),
            'h' => Some(Set::Of(HORIZONTAL.into())),
            'H' => Some(Set::Not(HORIZONTAL.into())),
            'v' => Some(Set::Of(VERTICAL.into())),
            'V' => Some(Set::Not(VERTICAL.into())),
            'w' | 'W' | 'd' | 'D' => Some(Set::Engine(format!("\\{c}"))),
            'c' => {
                let (c, _) = *self.chars.get(self.at)?;
                self.at += 1;
                one(c as u32 ^ 64)
            }
            // Octal: up to three digits, the first of three no more than 3.
            '0' => {
                let most = if self.chars.get(self.at).is_some_and(|(c, _)| ('0'..='3').contains(c)) { 3 } else { 2 };
                one(self.digits(8, most)?)
            }
            'x' if self.take("{") => one(u32::from_str_radix(&self.until('}')?, 16).ok()?),
            'x' => {
                let from = self.at;
                let code = self.digits(16, 2)?;
                (self.at == from + 2).then(|| one(code)).flatten()
            }
            'u' if self.ahead("{") => {
                self.plain = true;
                self.at += 1;
                Some(Set::Engine(format!("\\u{{{}}}", self.until('}')?)))
            }
            'u' => {
                let mut unit = || {
                    let from = self.at;
                    self.digits(16, 4).filter(|_| self.at == from + 4)
                };
                let high = unit()?;
                if !(0xD800..0xDC00).contains(&high) {
                    return one(high);
                }
                let low = if self.take("\\u") { self.digits(16, 4)? } else { return None };
                char::decode_utf16([high as u16, low as u16]).next()?.ok().map(Set::One)
            }
            'p' | 'P' => self.property(c == 'P'),
            // An error to Java, and to `fancy-regex` something of its own; `regex` may know it.
            _ => {
                self.plain = true;
                Some(Set::Engine(format!("\\{c}")))
            }
        }
    }

    /// `\p{...}` or `\pL`, past its `p`; `\P...` if `not`.
    fn property(&mut self, not: bool) -> Option<Set> {
        let letter = if not { 'P' } else { 'p' };
        if !self.take("{") {
            let (name, _) = *self.chars.get(self.at)?;
            self.at += 1;
            return Some(Set::Engine(format!("\\{letter}{name}")));
        }
        let name = self.until('}')?;
        let set = match name.as_str() {
            "Lower" => "a-z",
            "Upper" => "A-Z",
            "ASCII" => r"\x00-\x7F",
            "Alpha" => "a-zA-Z",
            "Digit" => "0-9",
            "Alnum" => "0-9a-zA-Z",
            "Punct" => r"!-/:-@\x5B-`\x7B-\x7E",
            "Graph" => r"!-\x7E",
            "Print" => r"\x20-\x7E",
            "Blank" => r"\x20\t",
            "Cntrl" => r"\x00-\x1F\x7F",
            "XDigit" => "0-9a-fA-F",
            "Space" => SPACE,
            _ => return Some(Set::Engine(format!("\\{letter}{{{name}}}"))),
        };
        Some(if not { Set::Not(set.into()) } else { Set::Of(set.into()) })
    }

    /// A class, past its `[`, and those within it.
    fn class(&mut self) -> Option<()> {
        self.classes += 1;
        if self.classes > DEEPEST {
            return None;
        }
        self.out.push('[');
        if self.take("^") {
            self.out.push('^');
        }
        let begun = self.out.len();
        // Whether the last character put out is a `-` that may be a range's.
        let mut dash = false;
        loop {
            let (c, quoted) = self.next()?;
            let after = std::mem::take(&mut dash);
            match c {
                _ if quoted => self.literal(c),
                // The first of a class stands for itself.
                ']' if self.out.len() == begun => self.literal(c),
                ']' => {
                    self.classes -= 1;
                    self.out.push(c);
                    return Some(());
                }
                '[' if self.ahead(":") => {
                    // `[:alpha:]` is `regex`'s, and what is meant by it.
                    let name = self.until(']')?;
                    self.out.push_str(&format!("[{name}]"));
                    self.plain = true;
                }
                '[' => self.class()?,
                '\\' => match self.set()? {
                    Set::One(c) => self.literal(c),
                    Set::Of(set) => self.out.push_str(&set),
                    Set::Not(set) => self.out.push_str(&format!("[^{set}]")),
                    Set::Engine(text) => self.out.push_str(&text),
                },
                // `--` and `~~` are operators to `regex`, and two characters to Java.
                '-' if !after => {
                    dash = true;
                    self.out.push(c);
                }
                '-' | '~' => self.literal(c),
                // Java's `&&` with nothing before it is not there.
                '&' if self.out.len() == begun && self.take("&") => {}
                c => self.out.push(c),
            }
        }
    }
}

/// What an escape stands for.
enum Set {
    One(char),
    /// One of these, or none of them: what is between the brackets of a class.
    Of(String),
    Not(String),
    /// What it is to the engine.
    Engine(String),
}

/// The white space the flag `x` leaves out.
fn space(c: char) -> bool {
    matches!(c, '\t'..='\r' | ' ')
}

#[cfg(test)]
mod tests {
    use super::*;

    fn found(pattern: &str, flags: &str, text: &str) -> Vec<String> {
        let pattern = Pattern::new(pattern, flags).expect(pattern);
        let (mut out, mut from) = (Vec::new(), 0);
        while let Some(m) = pattern.find(text, from, None).filter(|m| !m.is_empty()) {
            out.push(text[m.clone()].to_owned());
            from = m.end;
        }
        out
    }

    /// Where XPath speaks it is kept, and Java's rule is not: what
    /// `testdata/java/regex.txt` leaves out.
    #[test]
    fn what_the_standard_says_is_kept() {
        assert_eq!(found(r"\w+", "", "\u{e9}t\u{e9} \u{416}1"), ["\u{e9}t\u{e9}", "\u{416}1"]);
        assert_eq!(found(r"\d+", "", "1\u{663}2"), ["1\u{663}2"]);
        assert_eq!(found(r"\bt", "", "\u{e9}t t"), ["t"]);
        assert_eq!(found("(?i)\u{e9}", "", "\u{c9}"), ["\u{c9}"]);
        // The end is the end, not the place before a last line feed; a line's is a line feed.
        assert!(found("a$", "", "a\n").is_empty());
        assert_eq!(found("a$", "m", "a\na\r\na"), ["a", "a"]);
        assert_eq!(found(r"a(?=\Z)", "", "a\r\n"), ["a"]);
        // White space is ASCII's, and a line feed and a carriage return alone are no `.`.
        assert!(found(r"\s", "", "\u{a0}\u{2003}\u{85}").is_empty());
        assert_eq!(found(r"(?U)\s", "", "\u{a0}"), ["\u{a0}"]);
        assert_eq!(found(".+", "", "a\u{85}b\u{2028}c\rd\ne"), ["a\u{85}b\u{2028}c", "d", "e"]);
        assert_eq!(found("[[:alpha:]]+", "", "ab1"), ["ab"]);
    }

    /// What a pattern is for: `regex` wherever it can be.
    #[test]
    fn a_pattern_goes_back_only_where_it_must() {
        for plain in [r"(\w+)\s*$", r"\Qa.b\E", "a(b|c)*?", r"[\p{L}&&[^a]]\R", r"\bx\b", "(?i:a)b"] {
            assert!(matches!(Pattern::new(plain, ""), Some(Pattern::Plain(_))), "{plain}");
            assert!(native(plain, "").is_some(), "{plain}");
        }
        for fancy in ["a(?=b)", r"(a)\1", "a++", "(?>a)", r"a\Z"] {
            assert!(matches!(Pattern::new(fancy, ""), Some(Pattern::Fancy(_))), "{fancy}");
            assert!(native(fancy, "").is_none(), "{fancy}");
        }
        for none in ["(", "a**", r"\y(?=a)", "(?P<n>a)(?=b)", "[a"] {
            assert!(Pattern::new(none, "").is_none(), "{none}");
        }
        // One of ten classes in one another takes none of the stack that a thousand would.
        assert!(Pattern::new(&"[".repeat(100_000), "").is_none());
        assert!(Pattern::new(&"(".repeat(100_000), "").is_none());
    }
}
