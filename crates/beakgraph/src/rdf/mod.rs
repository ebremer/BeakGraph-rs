//! Reading RDF documents.

#[doc(hidden)]
pub mod jsonld;
#[doc(hidden)]
pub mod ntriples;
#[doc(hidden)]
pub mod rdfxml;
#[doc(hidden)]
pub mod turtle;
#[doc(hidden)]
pub mod xml;

pub use jsonld::allow_remote_contexts;
pub use ntriples::Statement;

/// A language tag in the case the reference's Jena gives it (and stores, and
/// sorts by) - its `LangTagX.formatLanguageTag`. `EN-us` and `en-US` are one
/// tag, and so one term.
///
/// A tag Jena's reading of RFC 5646 takes is written part by part: language
/// in lower case, script with a capital, region in upper case, the rest in
/// lower case; a private-use tag, `x-...`, all in lower case. A tag it does
/// not take, but which is letters, digits and hyphens, is written by the
/// lengths of its subtags; anything else stays as it is.
#[doc(hidden)]
pub fn format_language_tag(tag: &str) -> String {
    if tag.is_empty() || !tag.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-') {
        return tag.to_owned();
    }
    rfc5646(tag).or_else(|| by_lengths(tag)).unwrap_or_else(|| tag.to_owned())
}

/// Jena's `LangTags.basicFormat`: the first subtag in lower case; the others
/// by their length - two letters a region, four a script - until one of a
/// single character, after which all are in lower case. `None` for a tag
/// that ends in a hyphen.
fn by_lengths(tag: &str) -> Option<String> {
    if tag.ends_with('-') {
        return None;
    }
    let mut out = String::with_capacity(tag.len());
    let mut after_singleton = false;
    for (i, subtag) in tag.split('-').enumerate() {
        if i > 0 {
            out.push('-');
        }
        if i == 0 || after_singleton {
            out.push_str(&subtag.to_ascii_lowercase());
            continue;
        }
        match subtag.len() {
            2 => out.push_str(&subtag.to_ascii_uppercase()),
            4 => out.push_str(&title_case(subtag)),
            _ => out.push_str(&subtag.to_ascii_lowercase()),
        }
        after_singleton = subtag.len() == 1;
    }
    Some(out)
}

fn title_case(subtag: &str) -> String {
    let mut out = subtag.to_ascii_lowercase();
    out[..1].make_ascii_uppercase();
    out
}

/// Jena's parser of RFC 5646 (`LangTagRFC5646`), and the spelling it gives a
/// tag it takes; `None` for one it does not. This follows that parser, not
/// the RFC: any subtag of four characters where a variant may stand is one
/// (`en-Latn-Cyrl` has the variant `cyrl`), and any number of three-letter
/// subtags after a short language are its extensions.
fn rfc5646(tag: &str) -> Option<String> {
    const IRREGULAR_I: [&str; 13] = [
        "i-ami",
        "i-bnn",
        "i-default",
        "i-enochian",
        "i-hak",
        "i-klingon",
        "i-lux",
        "i-mingo",
        "i-navajo",
        "i-pwn",
        "i-tao",
        "i-tay",
        "i-tsu",
    ];
    const OTHER_GRANDFATHERED: [&str; 12] = [
        "sgn-be-fr",
        "sgn-be-nl",
        "sgn-ch-de",
        "art-lojban",
        "cel-gaulish",
        "no-bok",
        "no-nyn",
        "zh-guoyu",
        "zh-hakka",
        "zh-min",
        "zh-min-nan",
        "zh-xiang",
    ];
    let s = tag.as_bytes();
    let n = s.len() as isize;
    let lower = tag.to_ascii_lowercase();
    if lower == "en-gb-oed" {
        return Some("en-GB-oed".into());
    }
    if IRREGULAR_I.contains(&lower.as_str()) {
        return Some(lower);
    }
    if OTHER_GRANDFATHERED.contains(&lower.as_str()) {
        return Some(match lower.strip_prefix("sgn-") {
            Some(region) => format!("sgn-{}", region.to_ascii_uppercase()),
            None => lower,
        });
    }

    // Where the segment that starts at `idx` ends: at a hyphen, or -1 at the end of the tag.
    let finish = |idx: isize| -> Option<isize> {
        if idx == -1 || idx >= n {
            return Some(-1);
        }
        match s[idx as usize..].iter().position(|&b| b == b'-') {
            Some(i) if idx + i as isize == n - 1 => None,
            Some(i) => Some(idx + i as isize),
            None => Some(-1),
        }
    };
    let length = |idx: isize, idx2: isize| {
        if idx < 0 {
            -1
        } else if idx2 < 0 {
            n - idx
        } else {
            idx2 - idx
        }
    };
    let next = |idx2: isize| if idx2 == -1 { -1 } else { idx2 + 1 };
    let all = |from: isize, to: isize, test: fn(&u8) -> bool| s[from as usize..to as usize].iter().all(test);
    let alpha: fn(&u8) -> bool = |b| b.is_ascii_alphabetic();
    let alphanum: fn(&u8) -> bool = |b| b.is_ascii_alphanumeric();
    let digit: fn(&u8) -> bool = |b| b.is_ascii_digit();
    // Subtags of `min` to `max` characters of one kind, each after a hyphen, from `from`: where they end.
    let subtags = |from: isize, test: fn(&u8) -> bool, min: isize, max: isize| -> Option<isize> {
        let mut x = from;
        while x >= 0 && x < n {
            if s[x as usize] != b'-' {
                break;
            }
            let start = x + 1;
            if start >= n {
                break;
            }
            let len = length(start, finish(start)?);
            if len == 0 {
                return None;
            }
            if len < min || len > max || !all(start, start + len, test) {
                break;
            }
            x = start + len;
        }
        Some(x)
    };

    let mut idx = 0isize;
    let mut idx2 = finish(idx)?;
    let mut len = length(idx, idx2);
    if len == 1 {
        // "x-...": a tag by private agreement.
        if !(s[0] == b'x' || s[0] == b'X') || subtags(1, alphanum, 1, 8)? < n {
            return None;
        }
        return Some(lower);
    }
    if len > 8 {
        return None;
    }
    if idx2 < 0 {
        return all(0, n, alpha).then_some(lower);
    }
    if idx == idx2 {
        return None;
    }
    if len == 2 || len == 3 {
        let extended = idx + len;
        if !all(0, extended, alpha) {
            return None;
        }
        let end = subtags(extended, alpha, 3, 3)?;
        if end > extended {
            idx2 = end;
        }
    } else if !all(0, idx2, alpha) {
        return None;
    }
    let mut parts: Vec<String> = vec![tag[..idx2 as usize].to_ascii_lowercase()];
    let step = |idx: &mut isize, idx2: &mut isize, len: &mut isize| -> Option<()> {
        *idx = next(*idx2);
        *idx2 = finish(*idx)?;
        *len = length(*idx, *idx2);
        Some(())
    };
    let piece = |from: isize, to: isize| &tag[from as usize..to as usize];
    step(&mut idx, &mut idx2, &mut len)?;
    // script
    if len == 4 && s[idx as usize].is_ascii_alphabetic() {
        if !all(idx, idx + 4, alpha) {
            return None;
        }
        parts.push(title_case(piece(idx, idx + 4)));
        step(&mut idx, &mut idx2, &mut len)?;
    }
    // region
    if len == 2 || len == 3 {
        if !all(idx, idx + len, if len == 2 { alpha } else { digit }) {
            return None;
        }
        parts.push(piece(idx, idx + len).to_ascii_uppercase());
        step(&mut idx, &mut idx2, &mut len)?;
    }
    // variants: of five to eight characters - and of four, whatever they are
    let mut variant: Option<(isize, isize)> = None;
    while (4..=8).contains(&len) {
        if !all(idx, idx + len, alphanum) {
            return None;
        }
        variant = Some((variant.map_or(idx, |(from, _)| from), idx + len));
        step(&mut idx, &mut idx2, &mut len)?;
    }
    if let Some((from, to)) = variant {
        parts.push(piece(from, to).to_ascii_lowercase());
    }
    // extensions
    let mut extension: Option<(isize, isize)> = None;
    let mut singletons: Vec<u8> = Vec::new();
    let mut private_use = false;
    while len == 1 {
        let singleton = s[idx as usize];
        if singleton == b'x' || singleton == b'X' {
            private_use = true;
            break;
        }
        if singletons.contains(&singleton) {
            return None;
        }
        singletons.push(singleton);
        let from = extension.map_or(idx, |(from, _)| from);
        let start = idx + len;
        let end = subtags(start, alphanum, 2, 8)?;
        if start == end {
            return None;
        }
        idx2 = end;
        extension = Some((from, idx2));
        if !all(from, idx2, |b| b.is_ascii_alphanumeric() || *b == b'-') {
            return None;
        }
        step(&mut idx, &mut idx2, &mut len)?;
        if len == 0 {
            return None;
        }
    }
    if let Some((from, to)) = extension {
        parts.push(piece(from, to).to_ascii_lowercase());
    }
    if private_use {
        let from = idx;
        let start = idx + len;
        let end = subtags(start, alphanum, 1, 8)?;
        if start == end {
            return None;
        }
        idx2 = end;
        parts.push(piece(from, idx2).to_ascii_lowercase());
        step(&mut idx, &mut idx2, &mut len)?;
        if len == 0 {
            return None;
        }
    }
    if (idx != -1 && idx < n) || idx2 >= 0 {
        return None;
    }
    Some(parts.join("-"))
}

#[cfg(test)]
mod tests {
    use super::format_language_tag;

    #[test]
    fn language_tags_as_jena_formats_them() {
        for (written, stored) in [
            ("en", "en"),
            ("EN", "en"),
            ("en-us", "en-US"),
            ("EN-gb", "en-GB"),
            ("zh-hans", "zh-Hans"),
            ("ZH-HANT-tw", "zh-Hant-TW"),
            ("de-latn-de", "de-Latn-DE"),
            ("de-1996", "de-1996"),
            ("x-Private", "x-private"),
            ("X-AB-cdEF", "x-ab-cdef"),
            // To Jena's parser any four characters where a variant may stand are one.
            ("en-Latn-Cyrl", "en-Latn-cyrl"),
            ("EN-LATN-us-POSIX", "en-Latn-US-posix"),
            ("ZH-hant-TW-x-PRIV", "zh-Hant-TW-x-priv"),
            ("zh-YUE-hk", "zh-yue-HK"),
            ("I-KLINGON", "i-klingon"),
            ("sgn-be-fr", "sgn-BE-FR"),
            ("EN-gb-OED", "en-GB-oed"),
            ("ZH-MIN-NAN", "zh-min-nan"),
            // An extension singleton written twice is no tag; by lengths, all is lower case after the first.
            ("en-a-BB-a-CC", "en-a-bb-a-cc"),
            ("en-a-BB-b-CC", "en-a-bb-b-cc"),
            // Not tags at all: by lengths where that can be done, as written where not.
            ("123", "123"),
            ("-en", "-EN"),
            ("en-", "en-"),
            ("en-US-GB", "en-US-GB"),
            ("toolonglanguage", "toolonglanguage"),
            ("en_US", "en_US"),
            ("x", "x"),
            // Not a private-use tag: a subtag of nine letters. The fallback goes by lengths.
            ("x-AB-toolongsub", "x-AB-toolongsub"),
            ("en-a-BB-cccc", "en-a-bb-cccc"),
            ("sl-rozaj-biske", "sl-rozaj-biske"),
            ("es-419", "es-419"),
        ] {
            assert_eq!(format_language_tag(written), stored, "{written}");
        }
    }
}

/// The syntax of an RDF document, told by its file name.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum Syntax {
    /// `.nt`
    NTriples,
    /// `.nq`
    NQuads,
    /// `.ttl`
    Turtle,
    /// `.trig`
    TriG,
    /// `.rdf`
    RdfXml,
    /// `.jsonld`
    JsonLd,
}

/// How a source file is packed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum Packing {
    /// As it is.
    Plain,
    /// `.gz`
    Gzip,
    /// `.zip`: the archive's one RDF document is read.
    Zip,
}

/// What the reference's Jena makes of a file name (`RDFLanguages.filenameToLang`).
enum Named {
    /// A syntax read here.
    As(Syntax),
    /// A syntax, or a kind of file, that is not: the extension.
    Other(String),
    /// Nothing: the name says no syntax.
    Unknown,
}

/// The syntax Jena reads a document of this name as. It is not quite "by the
/// extension": a `#` and what follows it are a fragment to Jena and are cut
/// off first - `a#b.nq` is `a`, a name without an extension - then one
/// compression suffix, and the extension that remains is looked up without
/// regard to case.
fn named(name: &str) -> Named {
    let name = match name.find('#') {
        Some(hash) if hash > 0 => &name[..hash],
        _ => name,
    };
    let extension = |name: &str| -> Option<(usize, String)> {
        let dot = name.rfind('.')?;
        (!name[dot..].contains(['/', '\\'])).then(|| (dot, name[dot + 1..].to_owned()))
    };
    let name = match extension(name) {
        Some((dot, e)) if matches!(e.as_str(), "gz" | "bz2" | "sz") => &name[..dot],
        _ => name,
    };
    let Some((_, e)) = extension(name) else {
        return Named::Unknown;
    };
    Named::As(match e.to_ascii_lowercase().as_str() {
        "nt" => Syntax::NTriples,
        "nq" => Syntax::NQuads,
        // N3 is read by the Turtle parser.
        "ttl" | "n3" => Syntax::Turtle,
        "trig" => Syntax::TriG,
        "rdf" | "owl" | "xml" => Syntax::RdfXml,
        "jsonld" | "jsonld11" => Syntax::JsonLd,
        // RDF/JSON, TriX, RDF Thrift and Protobuf, SHACL-C; SPARQL results and other things Jena has a name for.
        other @ ("rj" | "trix" | "rt" | "trdf" | "rpb" | "pbrdf" | "shaclc" | "shc" | "jena" | "csv" | "tsv" | "srj" | "srx") => {
            return Named::Other(other.to_owned());
        }
        _ => return Named::Unknown,
    })
}

/// Strips `.gz` or `.zip`, whatever its case, and says which it was.
fn unpacked(name: &str) -> (&str, Packing) {
    let ends_with = |suffix: &str| {
        name.len() >= suffix.len()
            && name.is_char_boundary(name.len() - suffix.len())
            && name[name.len() - suffix.len()..].eq_ignore_ascii_case(suffix)
    };
    if ends_with(".gz") {
        (&name[..name.len() - 3], Packing::Gzip)
    } else if ends_with(".zip") {
        (&name[..name.len() - 4], Packing::Zip)
    } else {
        (name, Packing::Plain)
    }
}

/// Whether a file of this name is an RDF source: `name.<ext>`, also with
/// `.gz` or `.zip` after it, for `ttl`, `nt`, `nq`, `trig`, `rdf`, `jsonld`.
fn is_source(name: &str) -> bool {
    let (stem, _) = unpacked(name);
    stem.rsplit_once('.').is_some_and(|(_, e)| ["ttl", "nt", "nq", "trig", "rdf", "jsonld"].iter().any(|x| e.eq_ignore_ascii_case(x)))
}

impl Syntax {
    /// The syntax and packing of the document at `path`, by its name: `.ttl`,
    /// `.nt`, `.nq`, `.trig`, `.rdf`, `.jsonld`, each also as `.gz` or `.zip`.
    /// `None` for any other name: not an RDF source.
    ///
    /// The syntax is the one the reference reads the file as, which is the
    /// extension's but for a name with a `#` in it (see `named`): such a
    /// file is read as Turtle whatever it is called. And the document of a
    /// `.zip` is read as its own name in the archive says, when it says.
    pub fn of(path: &std::path::Path) -> Option<(Syntax, Packing)> {
        let name = path.file_name()?.to_string_lossy();
        if !is_source(&name) {
            return None;
        }
        let (stem, packing) = unpacked(&name);
        Some((
            match named(stem) {
                Named::As(syntax) => syntax,
                _ => Syntax::Turtle,
            },
            packing,
        ))
    }

    /// Whether the syntax can name graphs.
    pub fn has_graphs(self) -> bool {
        matches!(self, Syntax::NQuads | Syntax::TriG | Syntax::JsonLd)
    }
}

/// Read-ahead in front of a parser, and in front of an inflater.
const READ_BUFFER: usize = 1 << 20;

/// A source opened for parsing: its bytes, unpacked, and its syntax.
struct Opened {
    reader: Box<dyn std::io::BufRead + Send>,
    syntax: Syntax,
}

fn open(path: &std::path::Path) -> crate::Result<Opened> {
    use crate::Error;
    use std::io::BufReader;
    let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    if !is_source(&name) {
        return Err(Error::invalid(format!("{}: not an RDF source this tool knows by its name", path.display())));
    }
    let (stem, packing) = unpacked(&name);
    let syntax_of = |name: &str, otherwise: Option<Syntax>| match named(name) {
        Named::As(syntax) => Ok(Some(syntax)),
        Named::Unknown => Ok(otherwise),
        Named::Other(extension) => Err(Error::unsupported(format!(
            "{}: a '.{extension}' document is not RDF in a syntax this tool reads (Turtle, TriG, N-Triples, N-Quads, RDF/XML, JSON-LD)",
            path.display()
        ))),
    };
    let io = |e: std::io::Error| Error::Io(std::io::Error::new(e.kind(), format!("{}: {e}", path.display())));
    let file = std::fs::File::open(path).map_err(io)?;
    Ok(match packing {
        Packing::Plain => Opened {
            reader: Box::new(BufReader::with_capacity(READ_BUFFER, file)),
            syntax: syntax_of(stem, Some(Syntax::Turtle))?.expect("a default was given"),
        },
        Packing::Gzip => Opened {
            reader: Box::new(BufReader::with_capacity(
                READ_BUFFER,
                flate2::read::MultiGzDecoder::new(BufReader::with_capacity(READ_BUFFER, file)),
            )),
            syntax: syntax_of(stem, Some(Syntax::Turtle))?.expect("a default was given"),
        },
        Packing::Zip => {
            use std::io::{Read, Seek, SeekFrom};
            let (entry_name, entry) = zip_document(path)?;
            // The entry's own name says the syntax; the archive's, less `.zip`, when it does not.
            let syntax = match syntax_of(&entry_name, None)? {
                Some(syntax) => syntax,
                None => syntax_of(stem, Some(Syntax::Turtle))?.expect("a default was given"),
            };
            let mut file = file;
            file.seek(SeekFrom::Start(entry.offset)).map_err(io)?;
            let packed = BufReader::with_capacity(READ_BUFFER, file.take(entry.stored));
            let reader: Box<dyn std::io::BufRead + Send> = match entry.method {
                0 => Box::new(packed),
                8 => Box::new(BufReader::with_capacity(READ_BUFFER, flate2::bufread::DeflateDecoder::new(packed))),
                other => {
                    return Err(Error::unsupported(format!(
                        "{}: entry '{entry_name}' is packed by ZIP method {other}; only stored and deflated entries are read",
                        path.display()
                    )));
                }
            };
            Opened { reader, syntax }
        }
    })
}

/// The one RDF document of the archive at `path`: its name, and its entry,
/// which says where its bytes are.
///
/// A source archive is one document, zipped. Which entry is chosen by name
/// over the whole archive: directories, `__MACOSX/` resource forks and
/// dot-files are passed over; if exactly one of the rest has the name of an
/// RDF source it is the document; otherwise, if exactly one file is left at
/// all, that is. None, or several, is an error that names the entries.
fn zip_document(path: &std::path::Path) -> crate::Result<(String, multara_zarr::ZipEntry)> {
    use crate::Error;
    use crate::container::source::{Bytes, Source};
    let mapped = crate::io::Mapped::open(path)?;
    let source = std::sync::Arc::new(Source::new(Bytes::Local(mapped), &path.display().to_string()));
    let strict = multara_core::OpenOptions::default().with_strict(true);
    let zip = multara_zarr::ZipStore::open_with(source, &strict).map_err(|e| {
        Error::invalid(format!("{}: not a ZIP archive, or its central directory is damaged: {}", path.display(), e.message()))
    })?;
    // The archive's files; directories are not among them.
    let entries: Vec<&str> = zip.keys().collect();
    let base_name = |name: &str| name.rsplit_once('/').map_or(name, |(_, base)| base).to_owned();
    let files: Vec<&str> =
        entries.iter().copied().filter(|name| !name.starts_with("__MACOSX/") && !base_name(name).starts_with('.')).collect();
    let rdf: Vec<&str> = files.iter().copied().filter(|name| is_source(&base_name(name))).collect();
    let candidates = if rdf.len() == 1 { rdf } else { files };
    let [name] = candidates.as_slice() else {
        let names = &entries;
        return Err(Error::invalid(format!(
            "{}: a ZIP archive must contain exactly one RDF document, found {}; entries: [{}]",
            path.display(),
            if candidates.is_empty() { "none".to_owned() } else { format!("{} candidates", candidates.len()) },
            names.join(", ")
        )));
    };
    let found = zip.entry(name).map_err(|e| Error::invalid(format!("{}: entry '{name}': {}", path.display(), e.message())))?;
    let entry = found.ok_or_else(|| Error::invalid(format!("{}: entry '{name}' is not in the archive", path.display())))?;
    if entry.encrypted {
        return Err(Error::unsupported(format!("{}: entry '{name}' is encrypted", path.display())));
    }
    Ok(((*name).to_owned(), entry))
}

/// How a document is read, besides its syntax and its base.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct ReadOptions {
    /// Read RDF-array sequences: a collection `( 1 2 )` of Turtle, TriG,
    /// N-Triples or N-Quads is one term ([`crate::Term::Sequence`]), and
    /// `undef` in it an empty slot. Off, the default, as in RDF 1.2: a Turtle
    /// or TriG collection is an `rdf:first` / `rdf:rest` list and `()` is
    /// `rdf:nil`, and N-Triples and N-Quads refuse one. RDF/XML's and
    /// JSON-LD's lists are lists either way.
    pub rdf_array: bool,
    /// Threads an N-Triples or N-Quads document is parsed on; 0, the default,
    /// and 1 are the caller's alone. The other syntaxes are read on one.
    pub threads: usize,
}

/// Reads the RDF document at `path` and hands each statement to `sink`.
/// Relative IRIs are resolved against the sentinel base of SPEC §9.2, from
/// which ingest takes them back to the references they were.
pub fn read_file(path: &std::path::Path, sink: impl FnMut(ntriples::Statement) -> crate::Result<()>) -> crate::Result<()> {
    read_file_with(path, &crate::iri::sentinel_base(), &ReadOptions::default(), sink)
}

/// As [`read_file`], with the base IRI the document's relative references are
/// resolved against, and `options`. `sink` is called on this thread, with the
/// statements in the document's order.
pub fn read_file_with(
    path: &std::path::Path,
    base: &str,
    options: &ReadOptions,
    sink: impl FnMut(ntriples::Statement) -> crate::Result<()>,
) -> crate::Result<()> {
    use crate::Error;
    use std::io::Read;
    let Opened { mut reader, syntax } = open(path)?;
    let located = |e: Error| match e {
        Error::Invalid(m) => Error::Invalid(format!("{}: {m}", path.display())),
        other => other,
    };
    let unreadable = |e: std::io::Error| Error::invalid(format!("{}: {e}", path.display()));
    let ReadOptions { rdf_array, threads } = *options;
    match syntax {
        Syntax::NTriples | Syntax::NQuads if threads > 1 => ntriples::parse_parallel(reader, threads, rdf_array, sink).map_err(located),
        Syntax::NTriples | Syntax::NQuads => ntriples::parse(reader, rdf_array, sink).map_err(located),
        // Read as the parser goes, through a window of the text.
        Syntax::Turtle | Syntax::TriG => turtle::parse_reader(reader, syntax == Syntax::TriG, base, rdf_array, sink).map_err(located),
        Syntax::RdfXml => rdfxml::parse_reader(reader, base, sink).map_err(located),
        Syntax::JsonLd => {
            let mut bytes = Vec::new();
            reader.read_to_end(&mut bytes).map_err(unreadable)?;
            jsonld::parse(&bytes, base, path, sink).map_err(located)
        }
    }
}

/// Reads an RDF document held in memory, of the syntax `syntax`, and hands
/// each statement to `sink`, as [`read_file_with`] does a file's, on one thread.
/// `source` names it, for a JSON-LD document's local contexts and for messages.
pub fn read_bytes(
    syntax: Syntax,
    bytes: &[u8],
    base: &str,
    source: &std::path::Path,
    options: &ReadOptions,
    sink: impl FnMut(ntriples::Statement) -> crate::Result<()>,
) -> crate::Result<()> {
    match syntax {
        Syntax::NTriples | Syntax::NQuads => ntriples::parse(bytes, options.rdf_array, sink),
        Syntax::Turtle | Syntax::TriG => turtle::parse_reader(bytes, syntax == Syntax::TriG, base, options.rdf_array, sink),
        Syntax::RdfXml => rdfxml::parse_reader(bytes, base, sink),
        Syntax::JsonLd => jsonld::parse(bytes, base, source, sink),
    }
}

#[cfg(test)]
mod name_tests {
    use super::*;
    use std::path::Path;

    #[test]
    fn sources_by_their_names() {
        for (name, expected) in [
            ("a.ttl", Some((Syntax::Turtle, Packing::Plain))),
            ("a.TTL", Some((Syntax::Turtle, Packing::Plain))),
            ("a.nt.gz", Some((Syntax::NTriples, Packing::Gzip))),
            ("a.NQ.GZ", Some((Syntax::NQuads, Packing::Gzip))),
            ("a.trig.zip", Some((Syntax::TriG, Packing::Zip))),
            ("a.rdf", Some((Syntax::RdfXml, Packing::Plain))),
            ("a.jsonld", Some((Syntax::JsonLd, Packing::Plain))),
            ("a.b.nq", Some((Syntax::NQuads, Packing::Plain))),
            // Not sources: other extensions, a second packing, no stem's extension.
            ("a.owl", None),
            ("a.xml", None),
            ("a.txt", None),
            ("a.ttl.gz.gz", None),
            ("ttl", None),
            ("a.h5", None),
            // To Jena a '#' starts a fragment, and what is left has no extension: Turtle, as the default is.
            ("a#b.nq", Some((Syntax::Turtle, Packing::Plain))),
            ("a#b.rdf.gz", Some((Syntax::Turtle, Packing::Gzip))),
            ("a.nt#b.ttl", Some((Syntax::NTriples, Packing::Plain))),
            ("#a.nq", Some((Syntax::NQuads, Packing::Plain))),
        ] {
            assert_eq!(Syntax::of(Path::new(name)), expected, "{name}");
        }
    }
}
