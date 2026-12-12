//! A small XML 1.0 parser: what an RDF/XML reader needs of one.
//!
//! It gives the events of a namespace-aware SAX parser - start and end of an
//! element with its attributes, character data, comments, processing
//! instructions - for a whole document held in memory. It reads the internal
//! subset of a document type declaration, because RDF/XML in the wild keeps
//! its namespaces in entities there (`&xsd;integer`), and it never reads an
//! external entity or an external subset: the reference's parser is set up
//! the same way.
//!
//! What it checks is what decides whether the reference takes a document:
//! well-formedness (tags that match, attributes written once, references that
//! are declared, characters XML allows) and the namespace constraints. It
//! does not validate.

use std::borrow::Cow;
use std::collections::HashMap;
use std::rc::Rc;

use crate::{Error, Result};

/// The namespace the `xml` prefix is bound to.
pub const XML_NS: &str = "http://www.w3.org/XML/1998/namespace";
/// The namespace of namespace declarations themselves.
const XMLNS_NS: &str = "http://www.w3.org/2000/xmlns/";

/// How much text entity references may expand to in one document.
const EXPANSION_LIMIT: usize = 1 << 30;

/// An attribute of a start tag. Namespace declarations are not among them.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Attribute {
    /// The namespace name; empty for an attribute without a prefix.
    pub uri: String,
    /// The name without its prefix.
    pub local: String,
    /// The name as written.
    pub qname: String,
    /// The value: references expanded, white space normalized.
    pub value: String,
}

/// One event of a document.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Event {
    /// A start tag, or the start of an empty-element tag.
    Start {
        /// The namespace name; empty when the element is in none.
        uri: String,
        /// The name without its prefix.
        local: String,
        /// The name as written.
        qname: String,
        /// The attributes, in the order they were written; declared defaults after them.
        attributes: Vec<Attribute>,
    },
    /// An end tag, or the end of an empty-element tag.
    End {
        /// The namespace name.
        uri: String,
        /// The name without its prefix.
        local: String,
        /// The name as written.
        qname: String,
    },
    /// Character data inside the document element: text, CDATA sections and
    /// expanded references, as one run up to the next markup.
    Text(String),
    /// A comment's text.
    Comment(String),
    /// A processing instruction.
    Pi {
        /// Its target.
        target: String,
        /// What follows the target and the white space after it.
        data: String,
    },
    /// The end of the document.
    Eof,
}

/// The text of an XML document from its bytes: the encoding told by a byte
/// order mark or by the XML declaration (UTF-8 without either), and line
/// ends normalized to a line feed, as XML has a parser hand them on.
pub fn decode(bytes: &[u8]) -> Result<Cow<'_, str>> {
    let utf16 = |bytes: &[u8], big: bool| -> Result<String> {
        if !bytes.len().is_multiple_of(2) {
            return Err(Error::invalid("XML: a UTF-16 document of an odd number of bytes"));
        }
        let units = bytes.chunks_exact(2).map(|c| if big { u16::from_be_bytes([c[0], c[1]]) } else { u16::from_le_bytes([c[0], c[1]]) });
        char::decode_utf16(units)
            .collect::<std::result::Result<String, _>>()
            .map_err(|_| Error::invalid("XML: an unpaired surrogate in a UTF-16 document"))
    };
    let text = match bytes {
        [0xEF, 0xBB, 0xBF, rest @ ..] => utf8(rest)?,
        [0xFF, 0xFE, 0, 0, ..] | [0, 0, 0xFE, 0xFF, ..] => return Err(Error::unsupported("XML: a UTF-32 document is not read")),
        [0xFE, 0xFF, rest @ ..] => Cow::Owned(utf16(rest, true)?),
        [0xFF, 0xFE, rest @ ..] => Cow::Owned(utf16(rest, false)?),
        [0, b'<', 0, b'?', ..] => Cow::Owned(utf16(bytes, true)?),
        [b'<', 0, b'?', 0, ..] => Cow::Owned(utf16(bytes, false)?),
        _ => match declared_encoding(bytes).map(|e| e.to_ascii_lowercase()).as_deref() {
            None | Some("utf-8" | "utf8") => utf8(bytes)?,
            Some("iso-8859-1" | "iso8859-1" | "iso_8859-1" | "iso8859_1" | "latin1" | "l1" | "iso-ir-100" | "cp819" | "ibm819") => {
                if bytes.is_ascii() { utf8(bytes)? } else { Cow::Owned(bytes.iter().map(|&b| b as char).collect()) }
            }
            Some("us-ascii" | "ascii" | "iso646-us" | "ansi_x3.4-1968") => {
                if !bytes.is_ascii() {
                    return Err(Error::invalid("XML: a byte that is not ASCII in a document declared as US-ASCII"));
                }
                utf8(bytes)?
            }
            Some("windows-1252" | "cp1252") => {
                if bytes.is_ascii() {
                    utf8(bytes)?
                } else {
                    Cow::Owned(bytes.iter().map(|&b| windows_1252(b)).collect())
                }
            }
            Some(other) => {
                return Err(Error::unsupported(format!(
                    "XML: the encoding '{other}' is not read; UTF-8, UTF-16, ISO-8859-1, windows-1252 and US-ASCII are"
                )));
            }
        },
    };
    if !text.contains('\r') {
        return Ok(text);
    }
    Ok(Cow::Owned(text.replace("\r\n", "\n").replace('\r', "\n")))
}

fn utf8(bytes: &[u8]) -> Result<Cow<'_, str>> {
    std::str::from_utf8(bytes).map(Cow::Borrowed).map_err(|e| Error::invalid(format!("XML: invalid UTF-8 at byte {}", e.valid_up_to())))
}

/// The encoding an XML declaration names, when the document starts with one
/// in an ASCII-compatible encoding.
fn declared_encoding(bytes: &[u8]) -> Option<&str> {
    let head = bytes.strip_prefix(b"<?xml")?;
    let end = head.windows(2).position(|w| w == b"?>")?;
    let declaration = std::str::from_utf8(&head[..end]).ok()?;
    let after = &declaration[declaration.find("encoding")? + "encoding".len()..];
    let after = after.trim_start().strip_prefix('=')?.trim_start();
    let quote = after.chars().next().filter(|q| matches!(q, '"' | '\''))?;
    let name = &after[1..];
    Some(&name[..name.find(quote)?])
}

/// A byte of windows-1252 as the character it is.
fn windows_1252(b: u8) -> char {
    const HIGH: [char; 32] = [
        '\u{20AC}', '\u{81}', '\u{201A}', '\u{192}', '\u{201E}', '\u{2026}', '\u{2020}', '\u{2021}', '\u{2C6}', '\u{2030}', '\u{160}',
        '\u{2039}', '\u{152}', '\u{8D}', '\u{17D}', '\u{8F}', '\u{90}', '\u{2018}', '\u{2019}', '\u{201C}', '\u{201D}', '\u{2022}',
        '\u{2013}', '\u{2014}', '\u{2DC}', '\u{2122}', '\u{161}', '\u{203A}', '\u{153}', '\u{9D}', '\u{17E}', '\u{178}',
    ];
    match b {
        0x80..=0x9F => HIGH[(b - 0x80) as usize],
        b => b as char,
    }
}

fn is_name_start(c: char) -> bool {
    matches!(c,
        ':' | 'A'..='Z' | '_' | 'a'..='z'
        | '\u{C0}'..='\u{D6}' | '\u{D8}'..='\u{F6}' | '\u{F8}'..='\u{2FF}' | '\u{370}'..='\u{37D}' | '\u{37F}'..='\u{1FFF}'
        | '\u{200C}'..='\u{200D}' | '\u{2070}'..='\u{218F}' | '\u{2C00}'..='\u{2FEF}' | '\u{3001}'..='\u{D7FF}'
        | '\u{F900}'..='\u{FDCF}' | '\u{FDF0}'..='\u{FFFD}' | '\u{10000}'..='\u{EFFFF}')
}

fn is_name_char(c: char) -> bool {
    is_name_start(c) || matches!(c, '-' | '.' | '0'..='9' | '\u{B7}' | '\u{300}'..='\u{36F}' | '\u{203F}'..='\u{2040}')
}

/// The length of the XML name `s` starts with; 0 when it starts with none.
fn name_len(s: &str) -> usize {
    let mut chars = s.char_indices();
    match chars.next() {
        Some((_, c)) if is_name_start(c) => {}
        _ => return 0,
    }
    chars.find(|&(_, c)| !is_name_char(c)).map_or(s.len(), |(i, _)| i)
}

fn is_space(b: u8) -> bool {
    matches!(b, b' ' | b'\t' | b'\n' | b'\r')
}

/// `s` without the white space it starts with.
fn skip_space(s: &str) -> &str {
    s.trim_start_matches([' ', '\t', '\n', '\r'])
}

/// A general entity of the document type declaration.
#[derive(Clone, Debug)]
enum Entity {
    /// Declared with its text.
    Internal(Rc<str>),
    /// Declared by a system identifier: never read.
    External,
}

/// One attribute of an `<!ATTLIST>` declaration.
#[derive(Clone, Debug)]
struct Declared {
    name: String,
    /// Declared `CDATA`: any other type has its value's spaces collapsed.
    cdata: bool,
    default: Option<String>,
}

/// A text being read: the document, or an entity's replacement text inside it.
#[derive(Clone)]
enum Text<'a> {
    Document(&'a str),
    Entity(Rc<str>),
}

impl<'a> Text<'a> {
    fn get(&self) -> &str {
        match self {
            Text::Document(s) => s,
            Text::Entity(s) => s,
        }
    }
}

struct Source<'a> {
    text: Text<'a>,
    at: usize,
    /// The entity this is the text of.
    name: Option<String>,
    /// How many elements were open where it was referenced.
    depth: usize,
}

struct Open {
    uri: String,
    local: String,
    qname: String,
    /// How many namespace bindings were in scope outside it.
    bindings: usize,
}

/// A reference, as [`Reader::reference`] read it.
enum Reference<'s> {
    Char(char),
    Named(&'s str),
}

/// A pull parser over one document.
pub struct Reader<'a> {
    sources: Vec<Source<'a>>,
    elements: Vec<Open>,
    /// Prefix and namespace name, innermost last; an empty name undeclares the default namespace.
    bindings: Vec<(String, String)>,
    entities: HashMap<String, Entity>,
    parameter_entities: HashMap<String, Option<Rc<str>>>,
    attlists: HashMap<String, Vec<Declared>>,
    /// An empty-element tag was read: its end is the next event.
    empty: bool,
    doctype_seen: bool,
    root_seen: bool,
    root_closed: bool,
    /// The document type declaration names an external subset, or refers to an
    /// external parameter entity: an entity it does not declare may be declared there.
    undeclared_allowed: bool,
    standalone: bool,
    xml11: bool,
    expanded: usize,
}

impl<'a> Reader<'a> {
    /// A reader at the start of `text`, a document as [`decode`] gives it.
    pub fn new(text: &'a str) -> Result<Self> {
        let mut reader = Reader {
            sources: vec![Source { text: Text::Document(text), at: 0, name: None, depth: 0 }],
            elements: Vec::new(),
            bindings: Vec::new(),
            entities: HashMap::new(),
            parameter_entities: HashMap::new(),
            attlists: HashMap::new(),
            empty: false,
            doctype_seen: false,
            root_seen: false,
            root_closed: false,
            undeclared_allowed: false,
            standalone: false,
            xml11: false,
            expanded: 0,
        };
        reader.xml_declaration(text)?;
        Ok(reader)
    }

    /// The line of the document the reader stands at, from 1.
    pub fn line(&self) -> usize {
        let document = &self.sources[0];
        1 + document.text.get().as_bytes()[..document.at.min(document.text.get().len())].iter().filter(|&&b| b == b'\n').count()
    }

    fn error(&self, what: impl std::fmt::Display) -> Error {
        Error::invalid(format!("line {}: XML: {what}", self.line()))
    }

    fn xml_declaration(&mut self, text: &str) -> Result<()> {
        let Some(rest) = text.strip_prefix("<?xml") else {
            return Ok(());
        };
        if !rest.starts_with([' ', '\t', '\n', '\r']) {
            // `<?xml-stylesheet ...?>` and its like: a processing instruction.
            return Ok(());
        }
        let end = rest.find("?>").ok_or_else(|| self.error("the XML declaration is not closed"))?;
        let mut body = skip_space(&rest[..end]);
        let mut seen = Vec::new();
        while !body.is_empty() {
            let n = name_len(body);
            let (name, after) = body.split_at(n);
            let after = skip_space(after).strip_prefix('=').map(skip_space);
            let quoted = after.and_then(|a| {
                let quote = a.chars().next().filter(|q| matches!(q, '"' | '\''))?;
                let close = a[1..].find(quote)?;
                Some((&a[1..1 + close], &a[close + 2..]))
            });
            let Some((value, after)) = quoted.filter(|_| n > 0) else {
                return Err(self.error("the XML declaration is not well-formed"));
            };
            match name {
                "version" if seen.is_empty() => match value {
                    "1.0" => {}
                    "1.1" => self.xml11 = true,
                    other => return Err(self.error(format!("XML version \"{other}\" is not supported, only XML 1.0 and 1.1 are"))),
                },
                "encoding" if seen == ["version"] => {}
                "standalone" if seen.first() == Some(&"version") && !seen.contains(&"standalone") => match value {
                    "yes" => self.standalone = true,
                    "no" => {}
                    _ => return Err(self.error("the standalone document declaration value must be \"yes\" or \"no\"")),
                },
                _ => return Err(self.error("the XML declaration is not well-formed")),
            }
            seen.push(name);
            if !after.is_empty() && !after.starts_with([' ', '\t', '\n', '\r']) {
                return Err(self.error("the XML declaration is not well-formed"));
            }
            body = skip_space(after);
        }
        if seen.is_empty() {
            return Err(self.error("the version is required in the XML declaration"));
        }
        self.sources[0].at = "<?xml".len() + end + 2;
        Ok(())
    }

    /// Characters XML 1.0 allows: tab, line feed, carriage return, and from
    /// U+0020 on, but for the surrogates and U+FFFE and U+FFFF.
    fn check_chars(&self, text: &str) -> Result<()> {
        let b = text.as_bytes();
        for (i, &byte) in b.iter().enumerate() {
            let bad = match byte {
                0x09 | 0x0A | 0x0D => false,
                0x00..=0x1F => true,
                0xEF => b.get(i + 1) == Some(&0xBF) && matches!(b.get(i + 2), Some(0xBE | 0xBF)),
                _ => false,
            };
            if bad {
                let c = text[i..].chars().next().unwrap_or('\u{0}');
                return Err(self.error(format!("an invalid XML character (Unicode: 0x{:X}) was found", c as u32)));
            }
        }
        Ok(())
    }

    /// A reference at the start of `s`, which starts with `&`: what it is, and its length.
    fn reference<'s>(&self, s: &'s str) -> Result<(Reference<'s>, usize)> {
        let end = s.find(';').ok_or_else(|| self.error("a reference must end with the ';' delimiter"))?;
        let body = &s[1..end];
        if let Some(number) = body.strip_prefix('#') {
            let code = match number.strip_prefix('x') {
                Some(hex) if !hex.is_empty() && hex.bytes().all(|b| b.is_ascii_hexdigit()) => u32::from_str_radix(hex, 16).ok(),
                None if !number.is_empty() && number.bytes().all(|b| b.is_ascii_digit()) => number.parse().ok(),
                _ => return Err(self.error(format!("the character reference \"&{body};\" is not well-formed"))),
            };
            let allowed = |c: char| match c {
                '\t' | '\n' | '\r' | '\u{20}'..='\u{D7FF}' | '\u{E000}'..='\u{FFFD}' | '\u{10000}'..='\u{10FFFF}' => true,
                '\u{1}'..='\u{1F}' => self.xml11,
                _ => false,
            };
            return match code.and_then(char::from_u32).filter(|&c| allowed(c)) {
                Some(c) => Ok((Reference::Char(c), end + 1)),
                None => Err(self.error(format!("character reference \"&{body}\" is an invalid XML character"))),
            };
        }
        if body.is_empty() || name_len(body) != body.len() {
            return Err(self.error("the entity name must immediately follow the '&' in the entity reference"));
        }
        Ok((Reference::Named(body), end + 1))
    }

    fn predefined(name: &str) -> Option<char> {
        Some(match name {
            "lt" => '<',
            "gt" => '>',
            "amp" => '&',
            "apos" => '\'',
            "quot" => '"',
            _ => return None,
        })
    }

    fn count_expansion(&mut self, len: usize) -> Result<()> {
        self.expanded = self.expanded.saturating_add(len.max(1));
        if self.expanded > EXPANSION_LIMIT {
            return Err(self.error("entity references expand to more than a gigabyte of text"));
        }
        Ok(())
    }

    /// An attribute value from what stands between its quotes: references
    /// expanded - an entity's text read in turn - and each white space
    /// character written, in the value or in an entity's text, a space.
    fn attribute_value(&mut self, raw: &str, out: &mut String, within: &mut Vec<String>) -> Result<()> {
        let mut rest = raw;
        while let Some(c) = rest.chars().next() {
            match c {
                '<' => return Err(self.error("the value of an attribute must not contain the '<' character")),
                '&' => {
                    let (reference, len) = self.reference(rest)?;
                    match reference {
                        Reference::Char(c) => out.push(c),
                        Reference::Named(name) => match (Self::predefined(name), self.entities.get(name).cloned()) {
                            (Some(c), _) => out.push(c),
                            (None, Some(Entity::Internal(text))) => {
                                if within.iter().any(|w| w == name) {
                                    return Err(self.error(format!("recursive entity reference \"{name}\"")));
                                }
                                self.count_expansion(text.len())?;
                                within.push(name.to_owned());
                                self.attribute_value(&text, out, within)?;
                                within.pop();
                            }
                            (None, Some(Entity::External)) => {
                                return Err(self
                                    .error(format!("the external entity reference \"&{name};\" is not permitted in an attribute value")));
                            }
                            (None, None) if self.undeclared_allowed && !self.standalone => {}
                            (None, None) => return Err(self.error(format!("the entity \"{name}\" was referenced, but not declared"))),
                        },
                    }
                    rest = &rest[len..];
                    continue;
                }
                '\t' | '\n' | '\r' => out.push(' '),
                c => out.push(c),
            }
            rest = &rest[c.len_utf8()..];
        }
        Ok(())
    }

    // --- the document type declaration -------------------------------------

    /// A quoted literal at the start of `s`: what is between the quotes, and the rest.
    fn quoted<'s>(&self, s: &'s str) -> Result<(&'s str, &'s str)> {
        let quote = s
            .chars()
            .next()
            .filter(|q| matches!(q, '"' | '\''))
            .ok_or_else(|| self.error("a quoted string was expected in the document type declaration"))?;
        let close = s[1..].find(quote).ok_or_else(|| self.error("a quoted string is not closed in the document type declaration"))?;
        Ok((&s[1..1 + close], &s[close + 2..]))
    }

    /// `SYSTEM "..."` or `PUBLIC "..." "..."` at the start of `s`, if either is there: the rest.
    fn external_id<'s>(&self, s: &'s str) -> Result<Option<&'s str>> {
        if let Some(after) = s.strip_prefix("SYSTEM") {
            return Ok(Some(self.quoted(skip_space(after))?.1));
        }
        if let Some(after) = s.strip_prefix("PUBLIC") {
            let (_, after) = self.quoted(skip_space(after))?;
            return Ok(Some(self.quoted(skip_space(after))?.1));
        }
        Ok(None)
    }

    /// `<!DOCTYPE ...>` at the start of `s`: its length.
    fn doctype(&mut self, s: &str) -> Result<usize> {
        if self.doctype_seen || self.root_seen || self.sources.len() > 1 {
            return Err(self.error("a document type declaration is allowed once, before the document element"));
        }
        self.doctype_seen = true;
        let after = skip_space(&s["<!DOCTYPE".len()..]);
        let n = name_len(after);
        if n == 0 {
            return Err(self.error("the document type declaration must name the document element"));
        }
        let mut rest = skip_space(&after[n..]);
        if let Some(after) = self.external_id(rest)? {
            self.undeclared_allowed = true;
            rest = skip_space(after);
        }
        if let Some(subset) = rest.strip_prefix('[') {
            rest = skip_space(self.subset(subset, true)?);
        }
        match rest.strip_prefix('>') {
            Some(after) => Ok(s.len() - after.len()),
            None => Err(self.error("the document type declaration must end with '>'")),
        }
    }

    /// The markup declarations at the start of `s`, to the `]` that ends the
    /// internal subset (`top`) or to the end of a parameter entity's text: the rest.
    fn subset<'s>(&mut self, s: &'s str, top: bool) -> Result<&'s str> {
        let mut rest = s;
        loop {
            rest = skip_space(rest);
            if rest.is_empty() {
                return if top { Err(self.error("the document type declaration is not closed")) } else { Ok(rest) };
            }
            if top && rest.starts_with(']') {
                return Ok(&rest[1..]);
            }
            let skip_to = |rest: &'s str, end: &str, what: &str| match rest.find(end) {
                Some(i) => Ok(&rest[i + end.len()..]),
                None => Err(self.error(format!("{what} is not closed in the document type declaration"))),
            };
            if rest.starts_with("<!--") {
                rest = skip_to(&rest[4..], "-->", "a comment")?;
            } else if rest.starts_with("<?") {
                rest = skip_to(rest, "?>", "a processing instruction")?;
            } else if let Some(after) = rest.strip_prefix("<!ENTITY") {
                rest = self.entity_declaration(after)?;
            } else if let Some(after) = rest.strip_prefix("<!ATTLIST") {
                rest = self.attlist_declaration(after)?;
            } else if rest.starts_with("<!ELEMENT") || rest.starts_with("<!NOTATION") {
                // To the '>' that is not inside a quoted string.
                let mut quote = None;
                let end = rest.char_indices().find(|&(_, c)| {
                    match quote {
                        Some(q) if c == q => quote = None,
                        None if c == '"' || c == '\'' => quote = Some(c),
                        None if c == '>' => return true,
                        _ => {}
                    }
                    false
                });
                match end {
                    Some((i, _)) => rest = &rest[i + 1..],
                    None => return Err(self.error("a markup declaration is not closed in the document type declaration")),
                }
            } else if let Some(after) = rest.strip_prefix('%') {
                let n = name_len(after);
                if n == 0 || !after[n..].starts_with(';') {
                    return Err(self.error("a parameter entity reference is not well-formed"));
                }
                match self.parameter_entities.get(&after[..n]).cloned() {
                    Some(Some(text)) => {
                        self.count_expansion(text.len())?;
                        self.subset(&text, false)?;
                    }
                    // An external one is not read, and what it would have declared is not known.
                    Some(None) => self.undeclared_allowed = true,
                    None if self.undeclared_allowed => {}
                    None => return Err(self.error(format!("the parameter entity \"{}\" was referenced, but not declared", &after[..n]))),
                }
                rest = &after[n + 1..];
            } else {
                return Err(self.error("the markup declarations of the document type declaration must be well-formed"));
            }
        }
    }

    /// An entity declaration, after `<!ENTITY`: the rest after its `>`.
    fn entity_declaration<'s>(&mut self, s: &'s str) -> Result<&'s str> {
        let malformed = |r: &Self| r.error("an entity declaration is not well-formed");
        if !s.starts_with([' ', '\t', '\n', '\r']) {
            return Err(malformed(self));
        }
        let mut rest = skip_space(s);
        let parameter = rest.starts_with('%');
        if parameter {
            rest = skip_space(&rest[1..]);
        }
        let n = name_len(rest);
        if n == 0 || rest[..n].contains(':') {
            return Err(malformed(self));
        }
        let name = &rest[..n];
        rest = skip_space(&rest[n..]);
        let value = if let Some(after) = self.external_id(rest)? {
            rest = skip_space(after);
            if let Some(after) = rest.strip_prefix("NDATA") {
                let after = skip_space(after);
                rest = skip_space(&after[name_len(after)..]);
            }
            None
        } else {
            let (literal, after) = self.quoted(rest)?;
            rest = skip_space(after);
            Some(self.entity_value(literal)?)
        };
        let Some(after) = rest.strip_prefix('>') else {
            return Err(malformed(self));
        };
        // The first declaration of a name binds it.
        if parameter {
            self.parameter_entities.entry(name.to_owned()).or_insert(value.map(Rc::from));
        } else if Self::predefined(name).is_none() {
            self.entities.entry(name.to_owned()).or_insert(match value {
                Some(text) => Entity::Internal(Rc::from(text)),
                None => Entity::External,
            });
        }
        Ok(after)
    }

    /// The replacement text of an entity from its literal: character
    /// references are the characters; references to general entities stay,
    /// to be read where the entity is used.
    fn entity_value(&self, literal: &str) -> Result<String> {
        self.check_chars(literal)?;
        let mut out = String::with_capacity(literal.len());
        let mut rest = literal;
        while let Some(c) = rest.chars().next() {
            match c {
                '&' => {
                    let (reference, len) = self.reference(rest)?;
                    match reference {
                        Reference::Char(c) => out.push(c),
                        Reference::Named(_) => out.push_str(&rest[..len]),
                    }
                    rest = &rest[len..];
                    continue;
                }
                '%' => return Err(self.error("a parameter entity reference cannot occur within markup in the internal subset")),
                c => out.push(c),
            }
            rest = &rest[c.len_utf8()..];
        }
        Ok(out)
    }

    /// An attribute-list declaration, after `<!ATTLIST`: the rest after its `>`.
    fn attlist_declaration<'s>(&mut self, s: &'s str) -> Result<&'s str> {
        let malformed = |r: &Self| r.error("an attribute-list declaration is not well-formed");
        let mut rest = skip_space(s);
        let n = name_len(rest);
        if n == 0 {
            return Err(malformed(self));
        }
        let element = rest[..n].to_owned();
        rest = skip_space(&rest[n..]);
        loop {
            if let Some(after) = rest.strip_prefix('>') {
                return Ok(after);
            }
            let n = name_len(rest);
            if n == 0 {
                return Err(malformed(self));
            }
            let name = rest[..n].to_owned();
            rest = skip_space(&rest[n..]);
            // The type: a keyword, or a list of names in parentheses, `NOTATION` before it or not.
            let keyword = name_len(rest);
            let cdata = &rest[..keyword] == "CDATA";
            rest = skip_space(&rest[keyword..]);
            if rest.starts_with('(') {
                let close = rest.find(')').ok_or_else(|| malformed(self))?;
                rest = skip_space(&rest[close + 1..]);
            } else if keyword == 0 {
                return Err(malformed(self));
            }
            let mut default = None;
            if let Some(after) = rest.strip_prefix('#') {
                let keyword = name_len(after);
                rest = skip_space(&after[keyword..]);
                match &after[..keyword] {
                    "REQUIRED" | "IMPLIED" => {}
                    "FIXED" => {}
                    _ => return Err(malformed(self)),
                }
                if &after[..keyword] != "FIXED" {
                    self.declare_attribute(&element, Declared { name, cdata, default });
                    continue;
                }
            }
            let (literal, after) = self.quoted(rest)?;
            rest = skip_space(after);
            let mut value = String::new();
            self.attribute_value(literal, &mut value, &mut Vec::new())?;
            default = Some(if cdata { value } else { collapse_spaces(&value) });
            self.declare_attribute(&element, Declared { name, cdata, default });
        }
    }

    fn declare_attribute(&mut self, element: &str, declared: Declared) {
        let list = self.attlists.entry(element.to_owned()).or_default();
        // The first declaration of an attribute binds it.
        if !list.iter().any(|d| d.name == declared.name) {
            list.push(declared);
        }
    }

    // --- tags ----------------------------------------------------------------

    fn namespace_of(&self, prefix: &str) -> Option<&str> {
        if prefix == "xml" {
            return Some(XML_NS);
        }
        self.bindings.iter().rev().find(|(p, _)| p == prefix).map(|(_, uri)| uri.as_str())
    }

    /// A start tag at the start of `s`: the event, and the tag's length.
    fn start_tag(&mut self, s: &str) -> Result<(Event, usize)> {
        if self.root_closed {
            return Err(self.error("the markup in the document following the root element must be well-formed"));
        }
        let n = name_len(&s[1..]);
        if n == 0 {
            return Err(self.error("the content of elements must consist of well-formed character data or markup"));
        }
        let qname = &s[1..1 + n];
        let mut rest = &s[1 + n..];
        let mut raw: Vec<(String, String)> = Vec::new();
        let empty = loop {
            let after = skip_space(rest);
            let spaced = after.len() != rest.len();
            rest = after;
            if let Some(after) = rest.strip_prefix('>') {
                rest = after;
                break false;
            }
            if let Some(after) = rest.strip_prefix("/>") {
                rest = after;
                break true;
            }
            let n = name_len(rest);
            if n == 0 || !spaced {
                return Err(
                    self.error(format!("element type \"{qname}\" must be followed by either attribute specifications, \">\" or \"/>\""))
                );
            }
            let name = &rest[..n];
            let Some(after) = skip_space(&rest[n..]).strip_prefix('=') else {
                return Err(self.error(format!(
                    "attribute name \"{name}\" associated with an element type \"{qname}\" must be followed by the '=' character"
                )));
            };
            let after = skip_space(after);
            let quote = after.chars().next().filter(|q| matches!(q, '"' | '\''));
            let close = quote.and_then(|q| after[1..].find(q));
            let (Some(_), Some(close)) = (quote, close) else {
                return Err(self.error(format!("the value of attribute \"{name}\" must be quoted, and its quotes closed")));
            };
            if raw.iter().any(|(existing, _)| existing == name) {
                return Err(self.error(format!("attribute \"{name}\" was already specified for element \"{qname}\"")));
            }
            let literal = &after[1..1 + close];
            self.check_chars(literal)?;
            let mut value = String::with_capacity(literal.len());
            self.attribute_value(literal, &mut value, &mut Vec::new())?;
            raw.push((name.to_owned(), value));
            rest = &after[close + 2..];
        };
        // What the document type declaration says of this element's attributes.
        if let Some(declared) = self.attlists.get(qname) {
            for d in declared {
                match raw.iter_mut().find(|(name, _)| *name == d.name) {
                    Some((_, value)) if !d.cdata => *value = collapse_spaces(value),
                    Some(_) => {}
                    None => {
                        if let Some(default) = &d.default {
                            raw.push((d.name.clone(), default.clone()));
                        }
                    }
                }
            }
        }
        // Namespaces: the declarations of this tag first, since they hold for its own names.
        let outside = self.bindings.len();
        for (name, value) in &raw {
            let prefix = match name.as_str() {
                "xmlns" => "",
                other => match other.strip_prefix("xmlns:") {
                    Some(prefix) => prefix,
                    None => continue,
                },
            };
            if name != "xmlns" && (prefix.is_empty() || prefix.contains(':')) {
                return Err(self.error(format!("the namespace declaration \"{name}\" is not well-formed")));
            }
            let reserved = prefix == "xmlns" || (prefix == "xml") != (value == XML_NS) || value == XMLNS_NS;
            if reserved || (!prefix.is_empty() && value.is_empty() && !self.xml11) {
                return Err(self.error(format!("the namespace declaration {name}=\"{value}\" is not allowed")));
            }
            self.bindings.push((prefix.to_owned(), value.clone()));
        }
        let split = |r: &Self, name: &str| -> Result<(Option<String>, String)> {
            match name.split_once(':') {
                None => Ok((None, name.to_owned())),
                Some((prefix, local)) if !prefix.is_empty() && name_len(local) == local.len() && !local.contains(':') => {
                    Ok((Some(prefix.to_owned()), local.to_owned()))
                }
                Some(_) => Err(r.error(format!("\"{name}\" is not a qualified name"))),
            }
        };
        let (prefix, local) = split(self, qname)?;
        let uri = match &prefix {
            None => self.namespace_of("").unwrap_or("").to_owned(),
            Some(prefix) => match self.namespace_of(prefix).filter(|_| prefix != "xmlns") {
                Some(uri) => uri.to_owned(),
                None => return Err(self.error(format!("the prefix \"{prefix}\" for element \"{qname}\" is not bound"))),
            },
        };
        let mut attributes: Vec<Attribute> = Vec::with_capacity(raw.len());
        for (name, value) in raw {
            if name == "xmlns" || name.starts_with("xmlns:") {
                continue;
            }
            let (prefix, local) = split(self, &name)?;
            let uri = match &prefix {
                // An attribute without a prefix is in no namespace, whatever the default is.
                None => String::new(),
                Some(prefix) => match self.namespace_of(prefix) {
                    Some(uri) => uri.to_owned(),
                    None => {
                        return Err(self.error(format!(
                            "the prefix \"{prefix}\" for attribute \"{name}\" associated with an element type \"{qname}\" is not bound"
                        )));
                    }
                },
            };
            if prefix.is_some() && attributes.iter().any(|a| a.uri == uri && a.local == local) {
                return Err(
                    self.error(format!("attribute \"{local}\" bound to namespace \"{uri}\" was already specified for element \"{qname}\""))
                );
            }
            attributes.push(Attribute { uri, local, qname: name, value });
        }
        self.elements.push(Open { uri: uri.clone(), local: local.clone(), qname: qname.to_owned(), bindings: outside });
        self.root_seen = true;
        self.empty = empty;
        Ok((Event::Start { uri, local, qname: qname.to_owned(), attributes }, s.len() - rest.len()))
    }

    /// Closes the innermost element.
    fn close(&mut self) -> Event {
        let open = self.elements.pop().expect("an element is open");
        self.bindings.truncate(open.bindings);
        if self.elements.is_empty() {
            self.root_closed = true;
        }
        Event::End { uri: open.uri, local: open.local, qname: open.qname }
    }

    /// An end tag at the start of `s`: the event, and the tag's length.
    fn end_tag(&mut self, s: &str) -> Result<(Event, usize)> {
        let n = name_len(&s[2..]);
        let name = &s[2..2 + n];
        let Some(after) = skip_space(&s[2 + n..]).strip_prefix('>') else {
            return Err(self.error(format!("the end-tag for element type \"{name}\" must end with a '>' delimiter")));
        };
        // An element ends in the entity it started in.
        let within = self.sources.last().map_or(0, |source| source.depth);
        match self.elements.last() {
            Some(open) if open.qname == name && self.elements.len() > within => {}
            Some(open) if self.elements.len() > within => {
                return Err(self.error(format!(
                    "the element type \"{}\" must be terminated by the matching end-tag \"</{}>\"",
                    open.qname, open.qname
                )));
            }
            _ => return Err(self.error(format!("the end-tag \"</{name}>\" matches no start-tag"))),
        }
        Ok((self.close(), s.len() - after.len()))
    }

    // --- the events ------------------------------------------------------------

    /// The next event of the document.
    #[allow(clippy::should_implement_trait)]
    pub fn next(&mut self) -> Result<Event> {
        if self.empty {
            self.empty = false;
            return Ok(self.close());
        }
        let mut text = String::new();
        loop {
            let (source, at) = {
                let top = self.sources.last().expect("the document is never popped");
                (top.text.clone(), top.at)
            };
            let rest = &source.get()[at..];
            let advance = |r: &mut Self, len: usize| r.sources.last_mut().expect("a source").at = at + len;
            if rest.is_empty() {
                if self.sources.len() > 1 {
                    let ended = self.sources.pop().expect("more than one source");
                    if ended.depth != self.elements.len() {
                        return Err(self.error("an element must start and end within the same entity"));
                    }
                    continue;
                }
                if !text.is_empty() {
                    return Ok(Event::Text(text));
                }
                if let Some(open) = self.elements.last() {
                    return Err(self.error(format!(
                        "the element type \"{}\" must be terminated by the matching end-tag \"</{}>\"",
                        open.qname, open.qname
                    )));
                }
                if !self.root_seen {
                    return Err(self.error("premature end of file: the document has no element"));
                }
                return Ok(Event::Eof);
            }
            let inside = !self.elements.is_empty();
            if let Some(after) = rest.strip_prefix("<![CDATA[") {
                if !inside {
                    return Err(self.error("a CDATA section is not allowed outside the document element"));
                }
                let end = after.find("]]>").ok_or_else(|| self.error("a CDATA section must end with \"]]>\""))?;
                self.check_chars(&after[..end])?;
                text.push_str(&after[..end]);
                advance(self, "<![CDATA[".len() + end + 3);
            } else if rest.starts_with('<') {
                if !text.is_empty() {
                    return Ok(Event::Text(text));
                }
                if let Some(after) = rest.strip_prefix("<!--") {
                    let end = after.find("--").ok_or_else(|| self.error("a comment must end with \"-->\""))?;
                    if !after[end..].starts_with("-->") {
                        return Err(self.error("the string \"--\" is not permitted within comments"));
                    }
                    self.check_chars(&after[..end])?;
                    advance(self, 4 + end + 3);
                    return Ok(Event::Comment(after[..end].to_owned()));
                }
                if let Some(after) = rest.strip_prefix("<?") {
                    let end = after.find("?>").ok_or_else(|| self.error("a processing instruction must end with \"?>\""))?;
                    let n = name_len(after);
                    let target = &after[..n];
                    if n == 0 || n > end || target.eq_ignore_ascii_case("xml") {
                        return Err(self.error("a processing instruction must start with the name of its target, which may not be \"xml\""));
                    }
                    let data = &after[n..end];
                    if !data.is_empty() && !is_space(data.as_bytes()[0]) {
                        return Err(self.error("white space is required between a processing instruction's target and its data"));
                    }
                    self.check_chars(data)?;
                    advance(self, 2 + end + 2);
                    return Ok(Event::Pi { target: target.to_owned(), data: skip_space(data).to_owned() });
                }
                if rest.starts_with("<!DOCTYPE") {
                    let len = self.doctype(rest)?;
                    advance(self, len);
                    continue;
                }
                let (event, len) = if rest.starts_with("</") { self.end_tag(rest)? } else { self.start_tag(rest)? };
                advance(self, len);
                return Ok(event);
            } else if rest.starts_with('&') {
                if !inside {
                    return Err(self.error("a reference is not allowed outside the document element"));
                }
                let (reference, len) = self.reference(rest)?;
                advance(self, len);
                match reference {
                    Reference::Char(c) => text.push(c),
                    Reference::Named(name) => match (Self::predefined(name), self.entities.get(name).cloned()) {
                        (Some(c), _) => text.push(c),
                        (None, Some(Entity::Internal(replacement))) => {
                            if self.sources.iter().any(|s| s.name.as_deref() == Some(name)) {
                                return Err(self.error(format!("recursive entity reference \"{name}\"")));
                            }
                            self.count_expansion(replacement.len())?;
                            let depth = self.elements.len();
                            self.sources.push(Source { text: Text::Entity(replacement), at: 0, name: Some(name.to_owned()), depth });
                        }
                        // Not read: the reference stands for nothing.
                        (None, Some(Entity::External)) => {}
                        (None, None) if self.undeclared_allowed && !self.standalone => {}
                        (None, None) => return Err(self.error(format!("the entity \"{name}\" was referenced, but not declared"))),
                    },
                }
            } else {
                let end = rest.find(['<', '&']).unwrap_or(rest.len());
                let chunk = &rest[..end];
                if inside {
                    if chunk.contains("]]>") {
                        return Err(self.error("the character sequence \"]]>\" must not appear in content unless it ends a CDATA section"));
                    }
                    self.check_chars(chunk)?;
                    text.push_str(chunk);
                } else if !chunk.bytes().all(is_space) {
                    return Err(self.error(if self.root_closed {
                        "content is not allowed in the trailing section"
                    } else {
                        "content is not allowed in the prolog"
                    }));
                }
                advance(self, end);
            }
        }
    }
}

/// A value as a tokenized attribute type has it: no space at either end, one between tokens.
fn collapse_spaces(value: &str) -> String {
    value.split(' ').filter(|token| !token.is_empty()).collect::<Vec<_>>().join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The events of `text` in a compact spelling.
    fn events(text: &str) -> Result<Vec<String>> {
        let text = decode(text.as_bytes())?;
        let mut reader = Reader::new(&text)?;
        let mut out = Vec::new();
        loop {
            out.push(match reader.next()? {
                Event::Start { uri, qname, attributes, .. } => {
                    let attributes: Vec<String> = attributes.iter().map(|a| format!(" {{{}}}{}={:?}", a.uri, a.local, a.value)).collect();
                    format!("<{{{uri}}}{qname}{}>", attributes.concat())
                }
                Event::End { qname, .. } => format!("</{qname}>"),
                Event::Text(t) => format!("{t:?}"),
                Event::Comment(c) => format!("<!--{c}-->"),
                Event::Pi { target, data } => format!("<?{target} {data}?>"),
                Event::Eof => return Ok(out),
            });
        }
    }

    fn why(text: &str) -> String {
        events(text).expect_err("not well-formed").to_string()
    }

    #[test]
    fn elements_text_and_namespaces() {
        assert_eq!(
            events("<?xml version='1.0' encoding=\"UTF-8\"?>\n<!-- c -->\n<a xmlns='u:d' xmlns:p='u:p' x='1' p:y='2'>t<p:b/><c xmlns=''>&lt;&#65;&#x42;<![CDATA[<&]]></c>\r\n</a>\n<?pi  some data ?>").unwrap(),
            [
                "<!-- c -->",
                "<{u:d}a {}x=\"1\" {u:p}y=\"2\">",
                "\"t\"",
                "<{u:p}p:b>",
                "</p:b>",
                "<{}c>",
                "\"<AB<&\"",
                "</c>",
                "\"\\n\"",
                "</a>",
                "<?pi some data ?>",
            ]
        );
    }

    #[test]
    fn entities_of_the_internal_subset() {
        let doc = r#"<!DOCTYPE r [
  <!-- a comment with a > and a ] in it -->
  <!ENTITY xsd "http://www.w3.org/2001/XMLSchema#">
  <!ENTITY int "&xsd;integer">
  <!ENTITY xsd "the first declaration binds">
  <!ENTITY markup "<i>in</i> &amp; out">
  <!ENTITY amp2 "&#38;#38;">
  <!ENTITY % pe "<!ENTITY viaPe 'from a parameter entity'>">
  %pe;
  <!ELEMENT r ANY>
  <!ATTLIST r fixed CDATA #FIXED "d &amp; e" tokens NMTOKENS #IMPLIED>
  <!ENTITY ext SYSTEM "http://example.org/never-read">
]>
<r a="&int;" b="x&#10;y
z" tokens="  p   q ">[&markup;][&amp2;][&viaPe;][&ext;]</r>"#;
        assert_eq!(
            events(doc).unwrap(),
            [
                "<{}r {}a=\"http://www.w3.org/2001/XMLSchema#integer\" {}b=\"x\\ny z\" {}tokens=\"p q\" {}fixed=\"d & e\">",
                "\"[\"",
                "<{}i>",
                "\"in\"",
                "</i>",
                "\" & out][&][from a parameter entity][]\"",
                "</r>",
            ]
        );
    }

    #[test]
    fn encodings() {
        let latin1 = b"<?xml version=\"1.0\" encoding=\"ISO-8859-1\"?><a>caf\xe9</a>";
        assert_eq!(decode(latin1).unwrap(), "<?xml version=\"1.0\" encoding=\"ISO-8859-1\"?><a>caf\u{e9}</a>");
        let mut utf16 = vec![0xFF, 0xFE];
        utf16.extend("<a>\u{e9}\u{1F600}</a>".encode_utf16().flat_map(u16::to_le_bytes));
        assert_eq!(decode(&utf16).unwrap(), "<a>\u{e9}\u{1F600}</a>");
        assert_eq!(decode(b"\xEF\xBB\xBF<a>\r\n\r</a>").unwrap(), "<a>\n\n</a>");
        assert!(decode(b"<a>\xff</a>").is_err());
        assert!(decode(b"<?xml version='1.0' encoding='EBCDIC-CP-US'?><a/>").is_err());
    }

    #[test]
    fn what_is_not_well_formed() {
        for (doc, part) in [
            ("<a><b></a></b>", "must be terminated by the matching end-tag \"</b>\""),
            ("<a>", "must be terminated by the matching end-tag \"</a>\""),
            ("", "premature end of file"),
            ("<a/><b/>", "following the root element"),
            ("<a/>text", "trailing section"),
            ("text<a/>", "prolog"),
            ("<a x='1' x='2'/>", "already specified"),
            ("<a xmlns:p='u' xmlns:q='u' p:x='1' q:x='2'/>", "already specified"),
            ("<p:a/>", "prefix \"p\" for element \"p:a\" is not bound"),
            ("<a p:x='1'/>", "prefix \"p\" for attribute \"p:x\""),
            ("<a x=1/>", "must be quoted"),
            ("<a x='<'/>", "must not contain the '<' character"),
            ("<a>&undeclared;</a>", "was referenced, but not declared"),
            ("<a>&#0;</a>", "invalid XML character"),
            ("<a>\u{1}</a>", "invalid XML character"),
            ("<a>]]></a>", "\"]]>\" must not appear"),
            ("<a><!-- a -- b --></a>", "\"--\" is not permitted"),
            ("<!DOCTYPE a [<!ENTITY e '&e;'>]><a>&e;</a>", "recursive entity reference"),
            ("<!DOCTYPE a [<!ENTITY e '<b>'>]><a>&e;</b></a>", "must start and end within the same entity"),
            ("<!DOCTYPE a [<!ENTITY e '</a>'>]><a>&e;", "matches no start-tag"),
            ("<a xmlns:p=''/>", "is not allowed"),
            ("<a:b:c xmlns:a='u'/>", "is not a qualified name"),
            ("<?xml version='2.0'?><a/>", "is not supported"),
            ("<a><?xml version='1.0'?></a>", "may not be \"xml\""),
        ] {
            let message = why(doc);
            assert!(message.contains(part), "{doc}: {message}");
        }
        // With an external subset an entity may be declared where this parser does not look.
        assert_eq!(events("<!DOCTYPE a SYSTEM 'a.dtd'><a>[&elsewhere;]</a>").unwrap(), ["<{}a>", "\"[]\"", "</a>"]);
        assert_eq!(why("<a>\n\n<b></c></a>"), "line 3: XML: the element type \"b\" must be terminated by the matching end-tag \"</b>\"");
    }
}
