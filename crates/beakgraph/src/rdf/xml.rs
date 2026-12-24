//! A small XML 1.0 parser: what an RDF/XML reader needs of one.
//!
//! It gives the events of a namespace-aware SAX parser - start and end of an
//! element with its attributes, character data, comments, processing
//! instructions - for a document held in memory, or read as a stream
//! ([`Reader::from_reader`]) through a window that holds the markup or the
//! text being read and drops what is behind it. It reads the internal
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
use std::cell::Cell;
use std::collections::HashMap;
use std::io::Read;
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
    let (encoding, skip) = encoding_of(bytes)?;
    let bytes = &bytes[skip..];
    if encoding == Encoding::Utf8 || (bytes.is_ascii() && matches!(encoding, Encoding::Latin1 | Encoding::Windows1252)) {
        let text = utf8(bytes)?;
        if !text.contains('\r') {
            return Ok(text);
        }
    }
    let mut decoder = Decoder::new(encoding);
    let mut text = String::with_capacity(bytes.len());
    decoder.feed(bytes, &mut text, true)?;
    Ok(Cow::Owned(text))
}

/// The encodings a document is read in.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Encoding {
    Utf8,
    Utf16Be,
    Utf16Le,
    Latin1,
    Ascii,
    Windows1252,
}

/// The encoding of a document from its first bytes - a byte order mark, the
/// XML declaration's - and how many bytes of a mark to skip.
fn encoding_of(bytes: &[u8]) -> Result<(Encoding, usize)> {
    Ok(match bytes {
        [0xEF, 0xBB, 0xBF, ..] => (Encoding::Utf8, 3),
        [0xFF, 0xFE, 0, 0, ..] | [0, 0, 0xFE, 0xFF, ..] => return Err(Error::unsupported("XML: a UTF-32 document is not read")),
        [0xFE, 0xFF, ..] => (Encoding::Utf16Be, 2),
        [0xFF, 0xFE, ..] => (Encoding::Utf16Le, 2),
        [0, b'<', 0, b'?', ..] => (Encoding::Utf16Be, 0),
        [b'<', 0, b'?', 0, ..] => (Encoding::Utf16Le, 0),
        _ => match declared_encoding(bytes).map(|e| e.to_ascii_lowercase()).as_deref() {
            None | Some("utf-8" | "utf8") => (Encoding::Utf8, 0),
            Some("iso-8859-1" | "iso8859-1" | "iso_8859-1" | "iso8859_1" | "latin1" | "l1" | "iso-ir-100" | "cp819" | "ibm819") => {
                (Encoding::Latin1, 0)
            }
            Some("us-ascii" | "ascii" | "iso646-us" | "ansi_x3.4-1968") => (Encoding::Ascii, 0),
            Some("windows-1252" | "cp1252") => (Encoding::Windows1252, 0),
            Some(other) => {
                return Err(Error::unsupported(format!(
                    "XML: the encoding '{other}' is not read; UTF-8, UTF-16, ISO-8859-1, windows-1252 and US-ASCII are"
                )));
            }
        },
    })
}

/// Bytes to text in an encoding, a piece at a time, line ends normalized
/// to a line feed as XML has a parser hand them on.
struct Decoder {
    encoding: Encoding,
    /// The bytes of a character read in part.
    pending: Vec<u8>,
    /// Whether the last character was a carriage return: a line feed after it is part of it.
    cr: bool,
    /// How many bytes were decoded before `pending`.
    offset: usize,
}

impl Decoder {
    fn new(encoding: Encoding) -> Decoder {
        Decoder { encoding, pending: Vec::new(), cr: false, offset: 0 }
    }

    /// Decodes `bytes` onto `out`; `end` when they are the last.
    fn feed(&mut self, bytes: &[u8], out: &mut String, end: bool) -> Result<()> {
        let mut text = String::new();
        let text: &str = match self.encoding {
            Encoding::Utf8 => {
                self.pending.extend_from_slice(bytes);
                let valid = match std::str::from_utf8(&self.pending) {
                    Ok(t) => t.len(),
                    Err(e) if e.error_len().is_none() && !end => e.valid_up_to(),
                    Err(e) => return Err(Error::invalid(format!("XML: invalid UTF-8 at byte {}", self.offset + e.valid_up_to()))),
                };
                text.push_str(std::str::from_utf8(&self.pending[..valid]).expect("checked"));
                self.pending.drain(..valid);
                self.offset += valid;
                &text
            }
            Encoding::Utf16Be | Encoding::Utf16Le => {
                self.pending.extend_from_slice(bytes);
                let big = self.encoding == Encoding::Utf16Be;
                let mut units: Vec<u16> = self
                    .pending
                    .as_chunks::<2>()
                    .0
                    .iter()
                    .map(|&c| if big { u16::from_be_bytes(c) } else { u16::from_le_bytes(c) })
                    .collect();
                // A high surrogate last waits for its pair.
                if !end && units.last().is_some_and(|u| (0xD800..0xDC00).contains(u)) {
                    units.pop();
                }
                let used = units.len() * 2;
                if end && !self.pending.len().is_multiple_of(2) {
                    return Err(Error::invalid("XML: a UTF-16 document of an odd number of bytes"));
                }
                for c in char::decode_utf16(units) {
                    text.push(c.map_err(|_| Error::invalid("XML: an unpaired surrogate in a UTF-16 document"))?);
                }
                self.pending.drain(..used);
                &text
            }
            Encoding::Latin1 => {
                text.extend(bytes.iter().map(|&b| b as char));
                &text
            }
            Encoding::Ascii => {
                if !bytes.is_ascii() {
                    return Err(Error::invalid("XML: a byte that is not ASCII in a document declared as US-ASCII"));
                }
                std::str::from_utf8(bytes).expect("ASCII")
            }
            Encoding::Windows1252 => {
                text.extend(bytes.iter().map(|&b| windows_1252(b)));
                &text
            }
        };
        out.reserve(text.len());
        for c in text.chars() {
            match c {
                '\r' => {
                    out.push('\n');
                    self.cr = true;
                }
                '\n' if self.cr => self.cr = false,
                c => {
                    out.push(c);
                    self.cr = false;
                }
            }
        }
        Ok(())
    }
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
    Internal(Rc<Internal>),
    /// Declared by a system identifier: never read.
    External,
}

/// An entity declared with its text, a general or a parameter entity.
#[derive(Debug)]
struct Internal {
    name: String,
    /// Its replacement text.
    text: String,
    /// It is being read: a reference to it is within its own text.
    open: Cell<bool>,
}

/// One attribute of an `<!ATTLIST>` declaration.
#[derive(Clone, Debug)]
struct Declared {
    name: String,
    /// Declared `CDATA`: any other type has its value's spaces collapsed.
    cdata: bool,
    default: Option<String>,
}

/// A text being read: the document, all of it or a window onto it, or an
/// entity's replacement text inside it.
#[derive(Clone)]
enum Text<'a> {
    Document(&'a str),
    Window(Rc<String>),
    Entity(Rc<Internal>),
}

impl<'a> Text<'a> {
    fn get(&self) -> &str {
        match self {
            Text::Document(s) => s,
            Text::Window(s) => s,
            Text::Entity(entity) => &entity.text,
        }
    }
}

/// How much is read from a stream at a time.
const CHUNK: usize = 1 << 16;

/// How much read text a window keeps behind the reader before it drops it.
const KEEP: usize = 1 << 20;

/// The reader behind a window.
struct Stream<'a> {
    reader: Box<dyn Read + 'a>,
    decoder: Decoder,
    done: bool,
}

/// Where the markup that starts `s` - or the text - ends, if `s` holds all
/// of it: a tag at its `>` outside quotes, a comment, a processing
/// instruction, a CDATA section, the document type declaration with its
/// internal subset, a reference at its `;`, text at the next markup. What
/// is not well-formed ends where the parser will find it so.
fn whole(s: &str) -> bool {
    let b = s.as_bytes();
    let found = |from: usize, what: &str| s.get(from..).is_some_and(|rest| rest.contains(what));
    match b.first() {
        None => false,
        // Too little to tell which markup this is.
        Some(b'<') if b.len() < 9 => false,
        Some(b'<') if s.starts_with("<![CDATA[") => found(9, "]]>"),
        Some(b'<') if s.starts_with("<!--") => s[4..].find("--").is_some_and(|i| b.len() > 4 + i + 2),
        Some(b'<') if s.starts_with("<?") => found(2, "?>"),
        Some(b'<') if s.starts_with("<!DOCTYPE") => doctype_end(s).is_some(),
        Some(b'<') => {
            let mut quote = None;
            for &c in &b[1..] {
                match quote {
                    Some(q) if c == q => quote = None,
                    Some(_) => {}
                    None if matches!(c, b'"' | b'\'') => quote = Some(c),
                    None if matches!(c, b'>' | b'<') => return true,
                    None => {}
                }
            }
            false
        }
        Some(b'&') => s.contains(';'),
        Some(_) => s.contains(['<', '&']),
    }
}

/// The end of the document type declaration `s` starts with: its `>`,
/// after the internal subset, its quoted literals, comments and processing
/// instructions.
fn doctype_end(s: &str) -> Option<usize> {
    let b = s.as_bytes();
    let (mut i, mut depth) = (9, 0usize);
    while i < b.len() {
        match b[i] {
            q @ (b'"' | b'\'') => i += 1 + s[i + 1..].find(q as char)?,
            b'<' if s[i..].starts_with("<!--") => i += 4 + s[i + 4..].find("-->")? + 2,
            b'<' if s[i..].starts_with("<?") => i += 2 + s[i + 2..].find("?>")? + 1,
            b'[' => depth += 1,
            b']' => depth = depth.saturating_sub(1),
            b'>' if depth == 0 => return Some(i + 1),
            _ => {}
        }
        i += 1;
    }
    None
}

struct Source<'a> {
    text: Text<'a>,
    at: usize,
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
    /// `None` for one declared by a system identifier: never read.
    parameter_entities: HashMap<String, Option<Rc<Internal>>>,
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
    /// The reader of a document read as a stream.
    stream: Option<Stream<'a>>,
    /// Line breaks in the text a window dropped.
    dropped_lines: usize,
    /// How much read text a window keeps behind the reader ([`KEEP`]).
    keep: usize,
}

impl<'a> Reader<'a> {
    /// A reader at the start of `text`, a document as [`decode`] gives it.
    pub fn new(text: &'a str) -> Result<Self> {
        let mut reader = Self::of(Text::Document(text), None);
        reader.xml_declaration(text)?;
        Ok(reader)
    }

    /// A reader of the document `bytes` gives, in the encoding it declares,
    /// read as the events need it: it is never held whole.
    pub fn from_reader(bytes: impl Read + 'a) -> Result<Self> {
        let mut bytes: Box<dyn Read + 'a> = Box::new(bytes);
        // Enough to find the encoding: a byte order mark, an XML declaration.
        let mut head = Vec::new();
        let mut done = false;
        let mut chunk = vec![0u8; CHUNK];
        while !done && (head.len() < 5 || (head.starts_with(b"<?xml") && !head.windows(2).any(|w| w == b"?>") && head.len() < 4096)) {
            match bytes.read(&mut chunk) {
                Ok(0) => done = true,
                Ok(n) => head.extend_from_slice(&chunk[..n]),
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
                Err(e) => return Err(Error::invalid(format!("XML: {e}"))),
            }
        }
        let (encoding, skip) = encoding_of(&head)?;
        let mut decoder = Decoder::new(encoding);
        let mut window = String::new();
        decoder.feed(&head[skip..], &mut window, done)?;
        let stream = Stream { reader: bytes, decoder, done };
        let mut reader = Self::of(Text::Window(Rc::new(window)), Some(stream));
        reader.fill(|rest| rest.len() >= 6 && (!rest.starts_with("<?xml") || rest.contains("?>")))?;
        let text = reader.sources[0].text.clone();
        reader.xml_declaration(text.get())?;
        Ok(reader)
    }

    fn of(text: Text<'a>, stream: Option<Stream<'a>>) -> Self {
        Reader {
            sources: vec![Source { text, at: 0, depth: 0 }],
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
            stream,
            dropped_lines: 0,
            keep: KEEP,
        }
    }

    /// Reads on, a window's document, until what is ahead of the reader
    /// passes `enough` or the stream ends.
    fn fill(&mut self, enough: impl Fn(&str) -> bool) -> Result<()> {
        let Some(stream) = self.stream.as_mut() else { return Ok(()) };
        let document = &mut self.sources[0];
        let Text::Window(window) = &mut document.text else { return Ok(()) };
        let mut chunk = vec![0u8; CHUNK];
        while !stream.done && !enough(&window[document.at..]) {
            // Twice what is ahead each time, so that a long text is not looked through over and over.
            let target = window.len() + (window.len() - document.at).max(CHUNK);
            let text = Rc::get_mut(window).expect("a window is not shared between events");
            while text.len() < target && !stream.done {
                match stream.reader.read(&mut chunk) {
                    Ok(0) => {
                        stream.done = true;
                        stream.decoder.feed(&[], text, true)?;
                    }
                    Ok(n) => stream.decoder.feed(&chunk[..n], text, false)?,
                    Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
                    Err(e) => return Err(Error::invalid(format!("XML: {e}"))),
                }
            }
        }
        Ok(())
    }

    /// Drops what a window holds behind the reader, when it holds much.
    fn compact(&mut self) {
        let document = &mut self.sources[0];
        if document.at < self.keep {
            return;
        }
        let Text::Window(window) = &mut document.text else { return };
        let text = Rc::get_mut(window).expect("a window is not shared between events");
        self.dropped_lines += text.as_bytes()[..document.at].iter().filter(|&&b| b == b'\n').count();
        text.drain(..document.at);
        document.at = 0;
    }

    /// The line of the document the reader stands at, from 1.
    pub fn line(&self) -> usize {
        let document = &self.sources[0];
        let before = &document.text.get().as_bytes()[..document.at.min(document.text.get().len())];
        1 + self.dropped_lines + before.iter().filter(|&&b| b == b'\n').count()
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

    /// Begins to read the text of `entity`: an error if it is being read.
    fn open(&mut self, entity: &Internal) -> Result<()> {
        if entity.open.replace(true) {
            return Err(self.error(format!("recursive entity reference \"{}\"", entity.name)));
        }
        self.count_expansion(entity.text.len())
    }

    /// An attribute value from what stands between its quotes: references
    /// expanded - an entity's text read in turn - and each white space
    /// character written, in the value or in an entity's text, a space.
    fn attribute_value(&mut self, raw: &str) -> Result<String> {
        let mut out = String::with_capacity(raw.len());
        let mut rest = raw;
        // The entities whose texts are being read, one within another, and how far each is read:
        // however many, none of them on the stack.
        let mut within: Vec<(Rc<Internal>, usize)> = Vec::new();
        loop {
            let referenced = match within.last_mut() {
                None => self.value_part(&mut rest, &mut out)?,
                Some((entity, at)) => {
                    let mut rest = &entity.text[*at..];
                    let referenced = self.value_part(&mut rest, &mut out)?;
                    *at = entity.text.len() - rest.len();
                    referenced
                }
            };
            match referenced {
                Some(entity) => {
                    self.open(&entity)?;
                    within.push((entity, 0));
                }
                None => match within.pop() {
                    Some((entity, _)) => entity.open.set(false),
                    None => return Ok(out),
                },
            }
        }
    }

    /// [`Reader::attribute_value`] of `rest`, up to a reference to an entity
    /// whose text is to be read there, or to its end; leaves what follows.
    fn value_part(&self, rest: &mut &str, out: &mut String) -> Result<Option<Rc<Internal>>> {
        while let Some(c) = rest.chars().next() {
            match c {
                '<' => return Err(self.error("the value of an attribute must not contain the '<' character")),
                '&' => {
                    let (reference, len) = self.reference(rest)?;
                    *rest = &rest[len..];
                    match reference {
                        Reference::Char(c) => out.push(c),
                        Reference::Named(name) => match (Self::predefined(name), self.entities.get(name)) {
                            (Some(c), _) => out.push(c),
                            (None, Some(Entity::Internal(entity))) => return Ok(Some(Rc::clone(entity))),
                            (None, Some(Entity::External)) => {
                                return Err(self
                                    .error(format!("the external entity reference \"&{name};\" is not permitted in an attribute value")));
                            }
                            (None, None) if self.undeclared_allowed && !self.standalone => {}
                            (None, None) => return Err(self.error(format!("the entity \"{name}\" was referenced, but not declared"))),
                        },
                    }
                    continue;
                }
                '\t' | '\n' | '\r' => out.push(' '),
                c => out.push(c),
            }
            *rest = &rest[c.len_utf8()..];
        }
        Ok(None)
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
            rest = skip_space(self.subset(subset)?);
        }
        match rest.strip_prefix('>') {
            Some(after) => Ok(s.len() - after.len()),
            None => Err(self.error("the document type declaration must end with '>'")),
        }
    }

    /// The internal subset at the start of `s`, to the `]` that ends it: the rest.
    fn subset<'s>(&mut self, s: &'s str) -> Result<&'s str> {
        let mut rest = s;
        // The parameter entities whose texts are being read, as in an attribute's value.
        let mut within: Vec<(Rc<Internal>, usize)> = Vec::new();
        loop {
            let referenced;
            match within.last_mut() {
                None => (rest, referenced) = self.declarations(rest, true)?,
                Some((entity, at)) => {
                    let rest;
                    (rest, referenced) = self.declarations(&entity.text[*at..], false)?;
                    *at = entity.text.len() - rest.len();
                }
            }
            match referenced {
                Some(entity) => {
                    self.open(&entity)?;
                    within.push((entity, 0));
                }
                None => match within.pop() {
                    Some((entity, _)) => entity.open.set(false),
                    None => return Ok(rest),
                },
            }
        }
    }

    /// The markup declarations at the start of `s`, to the `]` that ends the
    /// internal subset (`top`), to the end of a parameter entity's text, or to
    /// a reference to a parameter entity whose text is to be read there: the
    /// rest, and that entity.
    fn declarations<'s>(&mut self, s: &'s str, top: bool) -> Result<(&'s str, Option<Rc<Internal>>)> {
        let mut rest = s;
        loop {
            rest = skip_space(rest);
            if rest.is_empty() {
                return if top { Err(self.error("the document type declaration is not closed")) } else { Ok((rest, None)) };
            }
            if top && rest.starts_with(']') {
                return Ok((&rest[1..], None));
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
                match self.parameter_entities.get(&after[..n]) {
                    Some(Some(entity)) => return Ok((&after[n + 1..], Some(Rc::clone(entity)))),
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
        let internal = value.map(|text| Rc::new(Internal { name: name.to_owned(), text, open: Cell::new(false) }));
        // The first declaration of a name binds it.
        if parameter {
            self.parameter_entities.entry(name.to_owned()).or_insert(internal);
        } else if Self::predefined(name).is_none() {
            self.entities.entry(name.to_owned()).or_insert(internal.map_or(Entity::External, Entity::Internal));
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
            let value = self.attribute_value(literal)?;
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
            let value = self.attribute_value(literal)?;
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
            if self.sources.len() == 1 && self.stream.is_some() {
                if text.is_empty() {
                    self.compact();
                }
                self.fill(whole)?;
            }
            let (source, at) = {
                let top = self.sources.last().expect("the document is never popped");
                (top.text.clone(), top.at)
            };
            let rest = &source.get()[at..];
            let advance = |r: &mut Self, len: usize| r.sources.last_mut().expect("a source").at = at + len;
            if rest.is_empty() {
                if self.sources.len() > 1 {
                    let ended = self.sources.pop().expect("more than one source");
                    if let Text::Entity(entity) = &ended.text {
                        entity.open.set(false);
                    }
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
                        (None, Some(Entity::Internal(entity))) => {
                            self.open(&entity)?;
                            let depth = self.elements.len();
                            self.sources.push(Source { text: Text::Entity(entity), at: 0, depth });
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

    /// The events of `bytes` read as a stream given `step` bytes at a time,
    /// the window dropped behind each event, or the error.
    fn streamed(bytes: &[u8], step: usize) -> std::result::Result<Vec<String>, String> {
        let mut reader = Reader::from_reader(Trickle(bytes, step)).map_err(|e| e.to_string())?;
        reader.keep = 1;
        let mut out = Vec::new();
        loop {
            out.push(match reader.next().map_err(|e| e.to_string())? {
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

    /// The events of `bytes` held whole, or the error.
    fn held(bytes: &[u8]) -> std::result::Result<Vec<String>, String> {
        let text = decode(bytes).map_err(|e| e.to_string())?;
        let mut reader = Reader::new(&text).map_err(|e| e.to_string())?;
        let mut out = Vec::new();
        loop {
            out.push(match reader.next().map_err(|e| e.to_string())? {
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

    #[test]
    fn a_stream_read_in_pieces_is_the_document() {
        let utf16: Vec<u8> = [0xFF, 0xFE]
            .into_iter()
            .chain("<?xml version='1.0'?><a>\u{e9}\u{1F600}\r\nz</a>".encode_utf16().flat_map(u16::to_le_bytes))
            .collect();
        let documents: Vec<Vec<u8>> = vec![
            b"<?xml version='1.0' encoding=\"UTF-8\"?>\n<!-- c -->\n<a xmlns='u:d' xmlns:p='u:p' x='1&gt;' p:y='a>b'>t<p:b/><c xmlns=''>&lt;&#65;&#x42;<![CDATA[<&]]></c>\r\n</a>\n<?pi  some data ?>".to_vec(),
            "<!DOCTYPE r [ <!ENTITY e 'x]>y'> <!-- ] > --> <?p ]>?> <!ATTLIST r d CDATA 'v'> ]><r>&e;\u{e9}\u{1F600}</r>".as_bytes().to_vec(),
            b"<?xml version='1.0' encoding='ISO-8859-1'?><a>caf\xe9\r</a>".to_vec(),
            b"\xEF\xBB\xBF<a>\r\r\n</a>".to_vec(),
            utf16,
            // Not well-formed: the same errors, at the same lines.
            b"<a>\n\n<b></a>".to_vec(),
            b"<a>\n x ]]> </a>".to_vec(),
            b"<a>&undefined;</a>".to_vec(),
            b"<a x='1".to_vec(),
            b"<a>\xff</a>".to_vec(),
            b"<a>\xc3".to_vec(),
        ];
        for bytes in &documents {
            let whole = held(bytes);
            for step in [1, 2, 3, 5, 4096] {
                assert_eq!(streamed(bytes, step), whole, "{:?} by {step}", String::from_utf8_lossy(bytes));
            }
        }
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

    /// Entities within entities take none of the stack, and one may be read
    /// again when it has been read: in content, in a value, in the subset.
    #[test]
    fn entities_nest_as_deep_as_they_are_written() {
        const DEEP: usize = 100_000;
        let mut general = String::from("<!ENTITY e0 'x'>");
        let mut parameter = String::from("<!ENTITY % p0 '<!ENTITY last \"y\">'>");
        for i in 1..=DEEP {
            general.push_str(&format!("<!ENTITY e{i} '&e{};'>", i - 1));
            parameter.push_str(&format!("<!ENTITY % p{i} '&#37;p{};'>", i - 1));
        }
        let doc = format!("<!DOCTYPE a [{general}{parameter}%p{DEEP};%p{DEEP};]><a x='&e{DEEP};&e{DEEP};'>&e{DEEP};&e{DEEP};&last;</a>");
        assert_eq!(events(&doc).unwrap(), ["<{}a {}x=\"xx\">", "\"xxy\"", "</a>"]);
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
            ("<!DOCTYPE a [<!ENTITY e '&e;'>]><a>&e;</a>", "recursive entity reference \"e\""),
            ("<!DOCTYPE a [<!ENTITY e '&f;'><!ENTITY f '&e;'>]><a x='&e;'/>", "recursive entity reference \"e\""),
            ("<!DOCTYPE a [<!ENTITY e '&e;'><!ATTLIST a x CDATA '&e;'>]><a/>", "recursive entity reference \"e\""),
            ("<!DOCTYPE a [<!ENTITY % p '&#37;p;'>%p;]><a/>", "recursive entity reference \"p\""),
            ("<!DOCTYPE a [<!ENTITY % p '&#37;q;'><!ENTITY % q ' &#37;p;'>%p;]><a/>", "recursive entity reference \"p\""),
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
