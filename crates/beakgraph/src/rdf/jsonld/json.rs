//! JSON as the reference's JSON-LD processor holds it.
//!
//! The processor (Titanium, on the Jakarta JSON parser "Parsson") works on
//! immutable JSON values whose numbers are decimals: `1`, `1.0` and `1e0` are
//! three numbers, equal in value and not as JSON values, and what RDF literal
//! a number becomes is decided on the decimal it was written as. So a number
//! here keeps its text. An object keeps the order its members were written
//! in; a member written twice has its last value, in its first place.

use std::cmp::Ordering;

use indexmap::IndexMap;
use num_bigint::BigInt;

use crate::{Error, Result};

/// A JSON object.
pub type Object = IndexMap<String, Json>;

/// A JSON value.
#[derive(Clone, Debug, PartialEq)]
pub enum Json {
    /// `null`
    Null,
    /// `true` or `false`
    Bool(bool),
    /// A number, as written.
    Number(Number),
    /// A string.
    String(String),
    /// An array.
    Array(Vec<Json>),
    /// An object. Two are equal when they have the same members, in any order.
    Object(Object),
}

impl Json {
    /// A hash that agrees with `==`: values equal as JSON-LD compares them hash
    /// alike - a number by its digits and scale, an object's members in any order.
    pub fn equality_hash(&self) -> u64 {
        use std::collections::hash_map::DefaultHasher;
        use std::hash::{Hash, Hasher};
        let mut h = DefaultHasher::new();
        match self {
            Json::Null => 0u8.hash(&mut h),
            Json::Bool(b) => (1u8, b).hash(&mut h),
            Json::Number(n) => (2u8, n.decimal()).hash(&mut h),
            Json::String(s) => (3u8, s).hash(&mut h),
            Json::Array(items) => {
                4u8.hash(&mut h);
                for item in items {
                    item.equality_hash().hash(&mut h);
                }
            }
            Json::Object(members) => {
                let mut sum = 0u64;
                for (key, value) in members {
                    let mut m = DefaultHasher::new();
                    (key, value.equality_hash()).hash(&mut m);
                    sum = sum.wrapping_add(m.finish());
                }
                (5u8, sum).hash(&mut h);
            }
        }
        h.finish()
    }

    /// A string value.
    pub fn string(s: impl Into<String>) -> Json {
        Json::String(s.into())
    }

    /// The string, if this is one.
    pub fn as_str(&self) -> Option<&str> {
        match self {
            Json::String(s) => Some(s),
            _ => None,
        }
    }

    /// The object, if this is one.
    pub fn as_object(&self) -> Option<&Object> {
        match self {
            Json::Object(o) => Some(o),
            _ => None,
        }
    }

    /// The array, if this is one.
    pub fn as_array(&self) -> Option<&[Json]> {
        match self {
            Json::Array(a) => Some(a),
            _ => None,
        }
    }

    /// Whether this is `null`.
    pub fn is_null(&self) -> bool {
        matches!(self, Json::Null)
    }

    /// Neither an array nor an object.
    pub fn is_scalar(&self) -> bool {
        !matches!(self, Json::Array(_) | Json::Object(_))
    }

    /// The member `key`, if this is an object that has it.
    pub fn get(&self, key: &str) -> Option<&Json> {
        self.as_object().and_then(|o| o.get(key))
    }

    /// Whether this is an object with a member `key`.
    pub fn has(&self, key: &str) -> bool {
        self.get(key).is_some()
    }

    /// The value as the items of an array: its own, or itself alone.
    pub fn items(&self) -> &[Json] {
        match self {
            Json::Array(a) => a,
            other => std::slice::from_ref(other),
        }
    }

    /// The value as an array: itself, or an array of it alone.
    pub fn into_array(self) -> Vec<Json> {
        match self {
            Json::Array(a) => a,
            other => vec![other],
        }
    }
}

/// A JSON number: the text it was written as.
#[derive(Clone, Debug)]
pub struct Number(Box<str>);

impl Number {
    /// The number as it was written.
    pub fn text(&self) -> &str {
        &self.0
    }

    /// The number as Java's `BigDecimal` holds it: an integer, and the power
    /// of ten it is divided by. `1.50` is 150 and 2; `1e3` is 1 and -3.
    fn decimal(&self) -> (BigInt, i64) {
        let (mantissa, exponent) = match self.0.find(['e', 'E']) {
            Some(e) => (&self.0[..e], self.0[e + 1..].parse::<i64>().unwrap_or(0)),
            None => (&*self.0, 0),
        };
        let (digits, fraction) = match mantissa.split_once('.') {
            Some((whole, fraction)) => (format!("{whole}{fraction}"), fraction.len() as i64),
            None => (mantissa.to_owned(), 0),
        };
        (digits.parse().unwrap_or_default(), fraction - exponent)
    }

    /// The number as the reference's JSON library prints it after reading it:
    /// an integer of up to nine digits (ten with its sign) as Java's `int`, of
    /// up to eighteen as a `long`, anything else as Java's `BigDecimal.toString`
    /// gives the decimal written - `1E+2` for `1e2`, `1E-7` for `0.0000001`.
    pub fn parsson_text(&self) -> String {
        let text = &*self.0;
        let fraction_or_exponent = text.contains(['.', 'e', 'E']);
        let negative = text.starts_with('-');
        let len = text.len();
        if !fraction_or_exponent && (len <= 9 || (negative && len <= 10) || len <= 18 || (negative && len <= 19)) {
            return text.parse::<i64>().map(|v| v.to_string()).unwrap_or_else(|_| text.to_owned());
        }
        let (unscaled, scale) = self.decimal();
        let sign = if unscaled.sign() == num_bigint::Sign::Minus { "-" } else { "" };
        let coefficient = unscaled.magnitude().to_string();
        let adjusted = -scale + (coefficient.len() as i64 - 1);
        if scale == 0 {
            return format!("{sign}{coefficient}");
        }
        if scale > 0 && adjusted >= -6 {
            let point = coefficient.len() as i64 - scale;
            return if point > 0 {
                format!("{sign}{}.{}", &coefficient[..point as usize], &coefficient[point as usize..])
            } else {
                format!("{sign}0.{}{coefficient}", "0".repeat((-point) as usize))
            };
        }
        let mut out = format!("{sign}{}", &coefficient[..1]);
        if coefficient.len() > 1 {
            out.push('.');
            out.push_str(&coefficient[1..]);
        }
        if adjusted != 0 {
            out.push('E');
            if adjusted > 0 {
                out.push('+');
            }
            out.push_str(&adjusted.to_string());
        }
        out
    }

    /// Whether the number was written without a scale: no fraction that an
    /// exponent does not take away, no exponent that a fraction does not.
    /// `1.0` and `1e2` are not integral; `1.0e1` is.
    pub fn is_integral(&self) -> bool {
        self.decimal().1 == 0
    }

    /// The nearest double.
    pub fn f64(&self) -> f64 {
        self.0.parse().unwrap_or(f64::NAN)
    }

    /// Whether the number, exactly, is 10^21 or more.
    pub fn at_least_1e21(&self) -> bool {
        let (unscaled, scale) = self.decimal();
        if unscaled.sign() != num_bigint::Sign::Plus {
            return false;
        }
        unscaled.to_string().len() as i64 - 1 - scale >= 21
    }

    /// The integer part, in digits: what Java's `BigDecimal.toBigInteger` gives.
    pub fn integer_text(&self) -> String {
        let (unscaled, scale) = self.decimal();
        let ten = BigInt::from(10);
        if scale <= 0 {
            (unscaled * ten.pow(scale.unsigned_abs() as u32)).to_string()
        } else if scale >= unscaled.magnitude().to_string().len() as i64 {
            "0".to_owned()
        } else {
            (unscaled / ten.pow(scale as u32)).to_string()
        }
    }

    /// The number as Java's `DecimalFormat("0.0##############E0")` writes the
    /// decimal: one digit, a point, one to fifteen more, the exponent; rounded
    /// half to even on the sixteenth digit. This is the lexical form the
    /// reference gives an `xsd:double` from JSON.
    pub fn xsd_double(&self) -> String {
        let (unscaled, _) = self.decimal();
        if unscaled.sign() == num_bigint::Sign::NoSign {
            return "0.0E0".into();
        }
        let (mut digits, exponent) = self.rounded(16);
        while digits.len() > 2 && digits.last() == Some(&b'0') {
            digits.pop();
        }
        if digits.len() == 1 {
            digits.push(b'0');
        }
        let digits = String::from_utf8(digits).expect("digits");
        let sign = if unscaled.sign() == num_bigint::Sign::Minus { "-" } else { "" };
        format!("{sign}{}.{}E{exponent}", &digits[..1], &digits[1..])
    }

    /// The digits of the number without its sign, rounded half to even to
    /// `keep` of them, and the power of ten of the first.
    fn rounded(&self, keep: usize) -> (Vec<u8>, i64) {
        let (unscaled, scale) = self.decimal();
        let mut digits: Vec<u8> = unscaled.magnitude().to_string().into_bytes();
        let mut exponent = digits.len() as i64 - 1 - scale;
        if digits.len() > keep {
            let rest = digits.split_off(keep);
            let up = match rest[0].cmp(&b'5') {
                Ordering::Greater => true,
                Ordering::Less => false,
                Ordering::Equal => rest[1..].iter().any(|&d| d != b'0') || (digits[keep - 1] - b'0') % 2 == 1,
            };
            if up {
                let mut i = digits.len();
                loop {
                    if i == 0 {
                        digits.insert(0, b'1');
                        digits.pop();
                        exponent += 1;
                        break;
                    }
                    i -= 1;
                    if digits[i] == b'9' {
                        digits[i] = b'0';
                    } else {
                        digits[i] += 1;
                        break;
                    }
                }
            }
        }
        (digits, exponent)
    }

    /// The number in an `rdf:JSON` literal, as Titanium's canonicalizer
    /// writes it - which is not as RFC 8785 has it. Zero is `0`. From 10^21
    /// on, and from 10^-21 down - which to it is every negative number too -
    /// it is Java's `DecimalFormat("0E00")` of the decimal: ONE digit and an
    /// exponent, `2e+308` for the largest double and `-2e00` for -1.5.
    /// Anything between is `DecimalFormat("0.#######")`: the integer part in
    /// full and up to seven digits of the fraction.
    pub fn titanium_canonical(&self) -> String {
        let (unscaled, scale) = self.decimal();
        let negative = unscaled.sign() == num_bigint::Sign::Minus;
        let length = unscaled.magnitude().to_string().len() as i64;
        if unscaled.sign() == num_bigint::Sign::NoSign {
            return "0".into();
        }
        let big = !negative && length - 1 - scale >= 21;
        // 10^-21 itself is a one and nothing but zeros.
        let small = negative
            || length - scale <= -21
            || (length - 1 - scale == -21 && unscaled.magnitude().to_string().trim_end_matches('0') == "1");
        if big || small {
            let (digits, exponent) = self.rounded(1);
            let sign = if negative { "-" } else { "" };
            return if big {
                format!("{sign}{}e+{exponent:02}", digits[0] as char)
            } else {
                format!("{sign}{}e{}{:02}", digits[0] as char, if exponent < 0 { "-" } else { "" }, exponent.abs())
            };
        }
        // Seven digits after the point, half to even; then without the zeros at the end.
        let ten = BigInt::from(10);
        let scaled = if scale <= 7 {
            unscaled * ten.pow((7 - scale) as u32)
        } else {
            let divisor = ten.pow((scale - 7) as u32);
            let (quotient, remainder) = (&unscaled / &divisor, &unscaled % &divisor);
            let twice: BigInt = remainder * 2;
            match twice.cmp(&divisor) {
                Ordering::Greater => quotient + 1,
                Ordering::Equal if &quotient % 2 == BigInt::from(1) => quotient + 1,
                _ => quotient,
            }
        };
        let text = format!("{:0>8}", scaled.to_string());
        let (whole, fraction) = text.split_at(text.len() - 7);
        let fraction = fraction.trim_end_matches('0');
        if fraction.is_empty() { whole.to_owned() } else { format!("{whole}.{fraction}") }
    }
}

impl Json {
    /// Appends a text of the value that is another's if the two are equal, and
    /// no other's: to find a value among many by.
    pub(crate) fn same(&self, out: &mut String) {
        let string = |s: &str, out: &mut String| {
            out.push_str(&s.len().to_string());
            out.push('"');
            out.push_str(s);
        };
        match self {
            Json::Null => out.push('n'),
            Json::Bool(b) => out.push(if *b { 't' } else { 'f' }),
            Json::Number(n) => {
                let (digits, scale) = n.decimal();
                out.push_str(&format!("({digits}/{scale})"));
            }
            Json::String(s) => string(s, out),
            Json::Array(items) => {
                out.push('[');
                items.iter().for_each(|i| i.same(out));
                out.push(']');
            }
            Json::Object(o) => {
                out.push('{');
                let mut members: Vec<(&String, &Json)> = o.iter().collect();
                members.sort_by_key(|(key, _)| *key);
                for (key, value) in members {
                    string(key, out);
                    value.same(out);
                }
                out.push('}');
            }
        }
    }
}

impl PartialEq for Number {
    /// As Java's `BigDecimal.equals`: the same digits at the same scale. `1.0` is not `1.00`.
    fn eq(&self, other: &Self) -> bool {
        self.0 == other.0 || self.decimal() == other.decimal()
    }
}

/// The text of a JSON document from its bytes: UTF-8, or UTF-16 or UTF-32
/// told by a byte order mark or by where the zero bytes of the first
/// character are. Bytes that are not the encoding's become U+FFFD, as they do
/// in the reference.
pub fn decode(bytes: &[u8]) -> String {
    let utf16 = |bytes: &[u8], big: bool| {
        let units = bytes.chunks(2).map(|c| match c {
            [a, b] if big => u16::from_be_bytes([*a, *b]),
            [a, b] => u16::from_le_bytes([*a, *b]),
            _ => 0xFFFD,
        });
        char::decode_utf16(units).map(|c| c.unwrap_or('\u{FFFD}')).collect::<String>()
    };
    let utf32 = |bytes: &[u8], big: bool| {
        bytes
            .chunks(4)
            .map(|c| match c {
                [a, b, c, d] => {
                    char::from_u32(if big { u32::from_be_bytes([*a, *b, *c, *d]) } else { u32::from_le_bytes([*a, *b, *c, *d]) })
                }
                _ => None,
            })
            .map(|c| c.unwrap_or('\u{FFFD}'))
            .collect::<String>()
    };
    match bytes {
        [0xEF, 0xBB, 0xBF, rest @ ..] => String::from_utf8_lossy(rest).into_owned(),
        [0, 0, 0xFE, 0xFF, rest @ ..] => utf32(rest, true),
        [0xFF, 0xFE, 0, 0, rest @ ..] => utf32(rest, false),
        [0xFE, 0xFF, rest @ ..] => utf16(rest, true),
        [0xFF, 0xFE, rest @ ..] => utf16(rest, false),
        [0, 0, 0, _, ..] => utf32(bytes, true),
        [0, _, 0, _, ..] => utf16(bytes, true),
        [_, 0, 0, 0, ..] => utf32(bytes, false),
        [_, 0, _, 0, ..] => utf16(bytes, false),
        _ => String::from_utf8_lossy(bytes).into_owned(),
    }
}

/// How deep arrays and objects may nest: a bound for the stack this parser,
/// and what works on its values, runs on (`super::STACK`).
const MAX_DEPTH: usize = 20_000;

struct Parser<'a> {
    s: &'a str,
    at: usize,
    depth: usize,
}

impl Parser<'_> {
    fn error(&self, what: impl std::fmt::Display) -> Error {
        let before = &self.s[..self.at.min(self.s.len())];
        let line = 1 + before.bytes().filter(|&b| b == b'\n').count();
        let column = 1 + before.rsplit('\n').next().map_or(0, |l| l.chars().count());
        Error::invalid(format!("line {line}, column {column}: JSON: {what}"))
    }

    fn peek(&self) -> Option<u8> {
        self.s.as_bytes().get(self.at).copied()
    }

    fn skip_space(&mut self) {
        while matches!(self.peek(), Some(b' ' | b'\t' | b'\n' | b'\r')) {
            self.at += 1;
        }
    }

    fn literal(&mut self, word: &str, value: Json) -> Result<Json> {
        if self.s[self.at..].starts_with(word) {
            self.at += word.len();
            Ok(value)
        } else {
            Err(self.error("unexpected character"))
        }
    }

    fn value(&mut self) -> Result<Json> {
        self.skip_space();
        match self.peek() {
            None => Err(self.error("unexpected end of the document")),
            Some(b'{') => self.nested(Self::object),
            Some(b'[') => self.nested(Self::array),
            Some(b'"') => Ok(Json::String(self.string()?)),
            Some(b't') => self.literal("true", Json::Bool(true)),
            Some(b'f') => self.literal("false", Json::Bool(false)),
            Some(b'n') => self.literal("null", Json::Null),
            Some(b'-' | b'0'..=b'9') => self.number(),
            Some(_) => Err(self.error("unexpected character")),
        }
    }

    fn nested(&mut self, inner: fn(&mut Self) -> Result<Json>) -> Result<Json> {
        if self.depth >= MAX_DEPTH {
            return Err(self.error(format!("nested deeper than {MAX_DEPTH} levels")));
        }
        self.depth += 1;
        let value = inner(self);
        self.depth -= 1;
        value
    }

    fn object(&mut self) -> Result<Json> {
        self.at += 1;
        let mut object = Object::new();
        self.skip_space();
        if self.peek() == Some(b'}') {
            self.at += 1;
            return Ok(Json::Object(object));
        }
        loop {
            self.skip_space();
            if self.peek() != Some(b'"') {
                return Err(self.error("a member's name, in quotes, was expected"));
            }
            let name = self.string()?;
            self.skip_space();
            if self.peek() != Some(b':') {
                return Err(self.error("':' was expected after a member's name"));
            }
            self.at += 1;
            let value = self.value()?;
            // A name written twice: the later value, where the first stood.
            object.insert(name, value);
            self.skip_space();
            match self.peek() {
                Some(b',') => self.at += 1,
                Some(b'}') => {
                    self.at += 1;
                    return Ok(Json::Object(object));
                }
                _ => return Err(self.error("',' or '}' was expected")),
            }
        }
    }

    fn array(&mut self) -> Result<Json> {
        self.at += 1;
        let mut array = Vec::new();
        self.skip_space();
        if self.peek() == Some(b']') {
            self.at += 1;
            return Ok(Json::Array(array));
        }
        loop {
            array.push(self.value()?);
            self.skip_space();
            match self.peek() {
                Some(b',') => self.at += 1,
                Some(b']') => {
                    self.at += 1;
                    return Ok(Json::Array(array));
                }
                _ => return Err(self.error("',' or ']' was expected")),
            }
        }
    }

    fn hex4(&mut self) -> Result<u16> {
        let digits = self.s.get(self.at..self.at + 4).filter(|d| d.bytes().all(|b| b.is_ascii_hexdigit()));
        let Some(digits) = digits else {
            return Err(self.error("four hexadecimal digits were expected after \\u"));
        };
        self.at += 4;
        Ok(u16::from_str_radix(digits, 16).expect("hexadecimal digits"))
    }

    fn string(&mut self) -> Result<String> {
        self.at += 1;
        let mut out = String::new();
        loop {
            let rest = &self.s[self.at..];
            let end = rest.find(|c: char| c == '"' || c == '\\' || c < ' ').ok_or_else(|| self.error("a string is not closed"))?;
            out.push_str(&rest[..end]);
            self.at += end;
            match rest.as_bytes()[end] {
                b'"' => {
                    self.at += 1;
                    return Ok(out);
                }
                b'\\' => {
                    self.at += 1;
                    let escape = self.peek().ok_or_else(|| self.error("a string is not closed"))?;
                    self.at += 1;
                    out.push(match escape {
                        b'"' => '"',
                        b'\\' => '\\',
                        b'/' => '/',
                        b'b' => '\u{8}',
                        b'f' => '\u{c}',
                        b'n' => '\n',
                        b'r' => '\r',
                        b't' => '\t',
                        b'u' => {
                            let first = self.hex4()?;
                            let unit = if (0xD800..0xDC00).contains(&first) && self.s[self.at..].starts_with("\\u") {
                                self.at += 2;
                                char::decode_utf16([first, self.hex4()?]).next()
                            } else {
                                char::decode_utf16([first]).next()
                            };
                            match unit {
                                Some(Ok(c)) => c,
                                // A string of Java's can hold half a surrogate pair, and the reference
                                // stores a question mark for it; one here cannot, and has the question mark at once.
                                _ => '?',
                            }
                        }
                        _ => return Err(self.error("an unknown escape in a string")),
                    });
                }
                _ => return Err(self.error("a control character in a string")),
            }
        }
    }

    fn number(&mut self) -> Result<Json> {
        let start = self.at;
        let digits = |p: &mut Self| {
            let from = p.at;
            while matches!(p.peek(), Some(b'0'..=b'9')) {
                p.at += 1;
            }
            p.at - from
        };
        if self.peek() == Some(b'-') {
            self.at += 1;
        }
        match self.peek() {
            Some(b'0') => self.at += 1,
            Some(b'1'..=b'9') => {
                digits(self);
            }
            _ => return Err(self.error("a digit was expected")),
        }
        if self.peek() == Some(b'.') {
            self.at += 1;
            if digits(self) == 0 {
                return Err(self.error("a digit was expected after the decimal point"));
            }
        }
        if matches!(self.peek(), Some(b'e' | b'E')) {
            self.at += 1;
            if matches!(self.peek(), Some(b'+' | b'-')) {
                self.at += 1;
            }
            if digits(self) == 0 {
                return Err(self.error("a digit was expected in the exponent"));
            }
        }
        let text = &self.s[start..self.at];
        // "-0" is the integer 0 to the reference's parser.
        Ok(Json::Number(Number(if text == "-0" { "0".into() } else { text.into() })))
    }
}

/// The first JSON value of `text`. What follows it is not read: the
/// reference's processor takes one value from its parser, and does not ask
/// whether the document ends there.
pub fn parse(text: &str) -> Result<Json> {
    let mut parser = Parser { s: text, at: 0, depth: 0 };
    parser.skip_space();
    if parser.peek().is_none() {
        return Err(Error::invalid("JSON: nothing to read: the document is empty"));
    }
    parser.value()
}

/// `value` as Parsson's pretty printer writes it (the Jakarta JSON writer with
/// `PRETTY_PRINTING`): four spaces an indent, a space after a colon, no line
/// break after the last bracket. One that nests deeper than
/// `DEEPEST` is an error.
pub fn pretty(value: &Json) -> Result<String> {
    let mut out = String::new();
    pretty_into(value, 0, &mut out)?;
    Ok(out)
}

fn pretty_into(value: &Json, indent: usize, out: &mut String) -> Result<()> {
    if indent > super::DEEPEST {
        return Err(super::too_deep());
    }
    crate::par::step();
    let pad = |n: usize, out: &mut String| {
        for _ in 0..n {
            out.push_str("    ");
        }
    };
    match value {
        Json::Null => out.push_str("null"),
        Json::Bool(b) => out.push_str(if *b { "true" } else { "false" }),
        Json::Number(n) => out.push_str(&n.parsson_text()),
        Json::String(s) => escaped(s, out),
        Json::Array(items) => {
            out.push('[');
            for (i, item) in items.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                out.push('\n');
                pad(indent + 1, out);
                pretty_into(item, indent + 1, out)?;
            }
            out.push('\n');
            pad(indent, out);
            out.push(']');
        }
        Json::Object(members) => {
            out.push('{');
            for (i, (key, item)) in members.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                out.push('\n');
                pad(indent + 1, out);
                escaped(key, out);
                out.push_str(": ");
                pretty_into(item, indent + 1, out)?;
            }
            out.push('\n');
            pad(indent, out);
            out.push('}');
        }
    }
    Ok(())
}

/// A string as Parsson writes one.
fn escaped(s: &str, out: &mut String) {
    out.push('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\u{8}' => out.push_str("\\b"),
            '\u{c}' => out.push_str("\\f"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
}

/// `value` as Titanium's canonicalizer writes it - the lexical form of an
/// `rdf:JSON` literal in the reference: no white space, members in the order
/// of their names' UTF-16 code units, numbers by [`Number::titanium_canonical`].
/// It is the JSON Canonicalization Scheme (RFC 8785) but for the numbers.
pub fn canonical(value: &Json, out: &mut String) {
    match value {
        Json::Null => out.push_str("null"),
        Json::Bool(b) => out.push_str(if *b { "true" } else { "false" }),
        Json::Number(n) => out.push_str(&n.titanium_canonical()),
        Json::String(s) => canonical_string(s, false, out),
        Json::Array(items) => {
            out.push('[');
            for (i, item) in items.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                canonical(item, out);
            }
            out.push(']');
        }
        Json::Object(members) => {
            let mut names: Vec<&String> = members.keys().collect();
            names.sort_by(|a, b| crate::order::utf16::cmp(a, b));
            out.push('{');
            for (i, name) in names.into_iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                canonical_string(name, true, out);
                out.push(':');
                canonical(&members[name], out);
            }
            out.push('}');
        }
    }
}

/// A string between its quotes. A member's name has U+007F escaped too: the
/// names are written by Titanium, the values by the JSON library under it.
fn canonical_string(s: &str, name: bool, out: &mut String) {
    out.push('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\u{8}' => out.push_str("\\b"),
            '\u{c}' => out.push_str("\\f"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if c < ' ' || (name && c == '\u{7f}') => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
}

#[cfg(test)]
mod tests {
    use super::*;

    fn number(text: &str) -> Number {
        match parse(text).unwrap() {
            Json::Number(n) => n,
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn values() {
        let v =
            parse(" {\"a\": [1, 2.50, -3e2, true, false, null, \"x\\n\\u00e9\\ud83d\\ude00\\/\"], \"b\": {}, \"a\": \"last\"} trailing")
                .unwrap();
        let o = v.as_object().unwrap();
        assert_eq!(o.keys().collect::<Vec<_>>(), ["a", "b"]);
        assert_eq!(o["a"], Json::string("last"));
        let v = parse("[\"x\\n\\u00e9\\ud83d\\ude00\\/\"]").unwrap();
        assert_eq!(v, Json::Array(vec![Json::string("x\n\u{e9}\u{1F600}/")]));
        assert_eq!(parse("{\"a\":1,\"b\":[2]}").unwrap(), parse("{\"b\":[2],\"a\":1}").unwrap());
        assert_ne!(parse("[1,2]").unwrap(), parse("[2,1]").unwrap());
        for bad in ["", "  ", "{", "[1,]", "{\"a\":}", "{a:1}", "[01]", "1.", ".5", "+1", "\"a\nb\"", "\"\\x\"", "tru", "[1 2]", "'a'"] {
            assert!(parse(bad).is_err(), "{bad}");
        }
        assert_eq!(parse("[\"a\\ud800b\\udc00\"]").unwrap(), Json::Array(vec![Json::string("a?b?")]));
        assert_eq!(decode(b"\xEF\xBB\xBF[1]"), "[1]");
        assert_eq!(decode(b"[\0\x31\0]\0"), "[1]");
        assert_eq!(decode(b"\0[\0\x31\0]"), "[1]");
        assert_eq!(decode(b"\xFF\xFE[\0]\0"), "[]");
    }

    #[test]
    fn numbers_as_decimals() {
        assert_eq!(number("1"), number("1"));
        assert_ne!(number("1"), number("1.0"));
        assert_ne!(number("1.0"), number("1.00"));
        assert_eq!(number("10"), number("1.0e1"));
        assert_eq!(number("-0"), number("0"));
        for (text, integral) in
            [("1", true), ("1.0", false), ("1e2", false), ("1.0e1", true), ("12345678901234567890", true), ("0.0", false), ("1E0", true)]
        {
            assert_eq!(number(text).is_integral(), integral, "{text}");
        }
        for (text, integer) in [
            ("1.0", "1"),
            ("1e2", "100"),
            ("-1.9", "-1"),
            ("1234.5e2", "123450"),
            ("0.999", "0"),
            ("-0.5", "0"),
            ("12345678901234567890", "12345678901234567890"),
            ("1e-200000", "0"),
        ] {
            assert_eq!(number(text).integer_text(), integer, "{text}");
        }
        for (text, big) in [
            ("1e21", true),
            ("999999999999999999999", false),
            ("1000000000000000000000", true),
            ("999999999999999999999.9", false),
            ("-1e30", false),
            ("0.1e22", true),
        ] {
            assert_eq!(number(text).at_least_1e21(), big, "{text}");
        }
    }

    #[test]
    fn doubles_as_java_formats_a_decimal() {
        for (text, lexical) in [
            ("1.5", "1.5E0"),
            ("0.1", "1.0E-1"),
            ("100.5", "1.005E2"),
            ("1e21", "1.0E21"),
            ("0", "0.0E0"),
            ("0.0", "0.0E0"),
            ("-0.0", "0.0E0"),
            ("-2.5e-7", "-2.5E-7"),
            ("5", "5.0E0"),
            ("1234567890123456789", "1.234567890123457E18"),
            ("0.12345678901234565", "1.234567890123456E-1"),
            ("0.12345678901234575", "1.234567890123458E-1"),
            ("0.123456789012345650001", "1.234567890123457E-1"),
            ("99999999999999995", "1.0E17"),
            ("9999999999999999.4", "9.999999999999999E15"),
            ("1e400", "1.0E400"),
            ("1.10", "1.1E0"),
        ] {
            assert_eq!(number(text).xsd_double(), lexical, "{text}");
        }
    }

    #[test]
    fn canonical_json_as_titanium_writes_it() {
        for (text, canonical_form) in [
            (
                "{\"b\": 1, \"a\": [true, null, \"x\\u0001\\n\\\"\\u007f/\"], \"\\u00e9\": 1.0, \"A\": 1e2, \"k\\u007f\": 0}",
                "{\"A\":100,\"a\":[true,null,\"x\\u0001\\n\\\"\u{7f}/\"],\"b\":1,\"k\\u007f\":0,\"\u{e9}\":1}",
            ),
            (
                "[1e21, 1e-7, 0.000001, 123456789012345680000, 1.7976931348623157e308, -0.0, 0.1, 333333333.33333329, 4.50, 2e-3, 1e20, 12345678901234567890, 1e400]",
                "[1e+21,0.0000001,0.000001,123456789012345680000,2e+308,0,0.1,333333333.3333333,4.5,0.002,100000000000000000000,12345678901234567890,1e+400]",
            ),
            // Below 10^-21, and below zero: one digit and an exponent.
            (
                "[5e-324, 1e-21, 1.1e-21, 1e-22, -1.5, -2.5, -1, -10, -0.5, -123.456e5]",
                "[5e-324,1e-21,0,1e-22,-2e00,-2e00,-1e00,-1e01,-5e-01,-1e07]",
            ),
            // Seven digits of a fraction, half to even.
            (
                "[0.12345675, 0.12345685, 0.123456751, 1e-8, 0.00000005, 0.00000015, 9.99999995, 99999999999999999999.99999999]",
                "[0.1234568,0.1234568,0.1234568,0,0,0.0000002,10,100000000000000000000]",
            ),
        ] {
            let mut out = String::new();
            canonical(&parse(text).unwrap(), &mut out);
            assert_eq!(out, canonical_form, "{text}");
        }
    }
}
