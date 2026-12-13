//! Turtle and TriG as the reference writes them.
//!
//! The reference's `-export TTL|TRIG` feeds the store's statements, in index
//! order, to Jena's streaming "blocks" writer (`RDFFormat.TURTLE_BLOCKS` and
//! `TRIG_BLOCKS`, class `WriterStreamRDFBlocks`): one block a subject, its
//! predicate-object pairs one a line, aligned on a column, in a `{ }` block a
//! graph. A stream writer has no prefixes and no base, so every IRI is written
//! whole; only `rdf:type` is abbreviated, to `a`. Blank nodes are relabelled
//! `_:b0`, `_:b1`, ... in the order they are written.
//!
//! Each function below is the Jena method of the same name, followed line by
//! line where the layout depends on it; the comments name the quirks that an
//! export reproduces in order to be the reference's byte for byte:
//!
//! - the default graph is written as a named graph, `<urn:x-arq:DefaultGraph>
//!   { ... }`: the writer recognises the default graph by identity with
//!   another node (`Quad.defaultGraphNodeGenerated`), which the store's quads
//!   never carry;
//! - columns are counted in UTF-16 code units (Java's `char`), and the width
//!   of a predicate is that of its IRI as stored, not as escaped;
//! - `rdf:type` is measured as its whole IRI (49 columns, too wide to set the
//!   alignment) though it is written `a`;
//! - a literal is written bare when its lexical form passes the writer's own
//!   test, which is looser than Turtle's grammar: `"+"^^xsd:integer` is
//!   written `+`, `"e5"^^xsd:double` is written `e5`.

use std::collections::HashMap;
use std::fmt::Write as _;
use std::io::{self, Write};

use super::{Exported, Resolver, is_metadata_graph};
use crate::Result;
use crate::dict::IdSpace;
use crate::store::BeakGraph;
use crate::term::{Term, XSD, XSD_STRING, write_iri, write_quoted};

/// `rdf:type`, written `a`.
const RDF_TYPE: &str = "http://www.w3.org/1999/02/22-rdf-syntax-ns#type";

// WriterStreamRDFBlocks and WriterConst.
/// The indent of the predicate-object pairs, from the subject's column.
const INDENT_PREDICATE: usize = 8;
/// The narrowest predicate column.
const MIN_PREDICATE: usize = 6;
/// A predicate wider than this does not set the column.
const LONG_PREDICATE: usize = 30;
/// A subject that ends past this column has its pairs start on the next line.
const LONG_SUBJECT: usize = 20;
/// Spaces between a subject and its first predicate.
const GAP_S_P: usize = 2;
/// Spaces between a predicate and its object.
const GAP_P_O: usize = 2;
/// The indent of the statements of a named graph.
const INDENT_GNMD: usize = 4;

/// Writes the store as TriG (`quads`), or its default graph as Turtle, as the
/// reference's `-export TRIG` and `-export TTL` write them: the same blocks, in
/// the same order, the same bytes.
///
/// TriG leaves out the graphs a writer derives (statistics, the spatial index);
/// Turtle writes the default graph alone, so a store with named graphs of its
/// own is to be written as TriG (the reference's export upgrades `TTL` to
/// `TRIG` for one, as it does `NT` to `NQ`). A document-relative IRI is
/// resolved against `base`; without one it is written as stored, which both
/// syntaxes can carry, and [`Exported::relative_iris`] says so.
pub fn write_turtle(bg: &BeakGraph, out: impl Write, quads: bool, base: Option<&str>) -> Result<Exported> {
    crate::remote::caught(|| turtle(bg, out, quads, base))
}

fn turtle(bg: &BeakGraph, out: impl Write, quads: bool, base: Option<&str>) -> Result<Exported> {
    let dictionary = bg.dictionary();
    let mut blocks = Blocks {
        w: Indented::new(out),
        terms: TurtleTerms { iris: Resolver::new(base), labels: HashMap::new(), prefixes: None, labelled: false },
        predicates: HashMap::new(),
        last_graph: None,
        last_subject: false,
        graph_indent: 0,
    };
    let mut exported = Exported::default();
    let mut batch: Vec<(u64, u64)> = Vec::new();
    for g in bg.graph_ids() {
        let graph = dictionary.entity(g)?;
        if is_metadata_graph(&graph) || (!quads && !graph.is_default_graph()) {
            continue;
        }
        let mut subject = None;
        let mut any = false;
        for ids in bg.quad_ids(g, None, None, None) {
            if subject != Some(ids.subject) {
                if let Some(s) = subject {
                    blocks.batch(bg, quads.then_some((g, &graph)), s, &batch)?;
                    batch.clear();
                }
                subject = Some(ids.subject);
            }
            batch.push((ids.predicate, ids.object));
            exported.quads += 1;
            any = true;
        }
        if let Some(s) = subject {
            blocks.batch(bg, quads.then_some((g, &graph)), s, &batch)?;
            batch.clear();
        }
        if any {
            exported.graphs += 1;
            exported.named_graphs |= !graph.is_default_graph();
        }
    }
    blocks.finalize_run();
    blocks.w.finish()?;
    exported.relative_iris = blocks.terms.iris.unresolved.get();
    Ok(exported)
}

/// Terms as Jena's `NodeFormatterTTL` writes them, with no base, and with the
/// prefixes of a stream writer when it was given any.
struct TurtleTerms<'a> {
    iris: Resolver<'a>,
    /// `NodeToLabel.createScopeByDocument()`: a blank node's number, in the
    /// order of first writing, over the whole document.
    labels: HashMap<Box<str>, u64>,
    prefixes: Option<&'a Prefixes>,
    /// Blank nodes by their own labels, not numbered.
    labelled: bool,
}

impl TurtleTerms<'_> {
    /// `formatURI`: a prefixed name where the prefix map has one and both its
    /// parts pass the writer's test, else the IRI in brackets.
    fn write_iri(&self, iri: &str, out: &mut String) {
        let iri = self.iris.map(iri);
        if let Some((prefix, local)) = self.prefixes.and_then(|p| p.abbrev(&iri)) {
            if safe_prefix_name(prefix, local) {
                out.push_str(prefix);
                out.push(':');
                out.push_str(local);
                return;
            }
        }
        out.push('<');
        let _ = write_iri(out, &iri);
        out.push('>');
    }

    fn write(&mut self, term: &Term, out: &mut String) {
        match term {
            Term::Iri(i) => self.write_iri(i, out),
            Term::Blank(label) if self.labelled => {
                out.push_str("_:");
                out.push_str(label);
            }
            Term::Blank(label) => {
                let next = self.labels.len() as u64;
                let n = *self.labels.entry(label.clone()).or_insert(next);
                let _ = write!(out, "_:b{n}");
            }
            Term::Literal(l) => {
                let lexical = l.lexical();
                if let Some(lang) = l.language() {
                    let _ = write_quoted(out, lexical);
                    out.push('@');
                    out.push_str(lang);
                    if let Some(d) = l.direction() {
                        out.push_str("--");
                        out.push_str(d.as_str());
                    }
                } else if l.datatype() == XSD_STRING {
                    let _ = write_quoted(out, lexical);
                } else if abbreviated(lexical, l.datatype()) {
                    out.push_str(lexical);
                } else {
                    let _ = write_quoted(out, lexical);
                    out.push_str("^^");
                    self.write_iri(l.datatype(), out);
                }
            }
            Term::Triple(t) => {
                out.push_str("<<( ");
                self.write(&t.subject, out);
                out.push(' ');
                self.write(&t.predicate, out);
                out.push(' ');
                self.write(&t.object, out);
                out.push_str(" )>>");
            }
            // As the reference's N-Triples spell a sequence, its elements in Turtle's forms.
            Term::Sequence(elements) => {
                if elements.is_empty() {
                    out.push_str("()");
                    return;
                }
                out.push_str("( ");
                for e in elements {
                    match e {
                        Some(t) => self.write(t, out),
                        None => out.push_str("undef"),
                    }
                    out.push(' ');
                }
                out.push(')');
            }
        }
    }
}

/// `NodeFormatterTTL.writeLiteralAbbreviated`: whether a literal of this
/// datatype is written as its bare lexical form.
fn abbreviated(lexical: &str, datatype: &str) -> bool {
    let Some(local) = datatype.strip_prefix(XSD) else {
        return false;
    };
    match local {
        "decimal" => valid_decimal(lexical.as_bytes()),
        "integer" => valid_integer(lexical.as_bytes()),
        "double" => valid_double(lexical.as_bytes()),
        // "0" and "1" are left as written, "assuming there was a reason".
        "boolean" => lexical == "true" || lexical == "false",
        _ => false,
    }
}

// The writer's tests of a lexical form, on bytes: each looks only for ASCII
// signs, digits, `.` and `e`, so a position is the end of the form in bytes
// exactly when it is in Java's UTF-16 code units.

fn skip_digits(s: &[u8], start: usize) -> usize {
    start + s[start.min(s.len())..].iter().take_while(|b| b.is_ascii_digit()).count()
}

fn skip_sign(s: &[u8], i: usize) -> usize {
    if matches!(s[i], b'+' | b'-') { i + 1 } else { i }
}

/// A sign, then digits - none at all will do: `+` passes.
fn valid_integer(s: &[u8]) -> bool {
    if s.is_empty() {
        return false;
    }
    skip_digits(s, skip_sign(s, 0)) == s.len()
}

/// A sign, digits or none, a `.`, at least one digit.
fn valid_decimal(s: &[u8]) -> bool {
    let n = s.len();
    if n <= 1 {
        return false;
    }
    let mut i = skip_digits(s, skip_sign(s, 0));
    if i >= n || s[i] != b'.' {
        return false;
    }
    i += 1;
    if i >= n {
        return false;
    }
    skip_digits(s, i) == n
}

/// A mantissa, then an exponent, which is required. The mantissa's digits are
/// asked for only when it has a `.`, so `e5` passes.
fn valid_double(s: &[u8]) -> bool {
    let n = s.len();
    if n == 0 {
        return false;
    }
    let mut i = skip_sign(s, 0);
    let after = skip_digits(s, i);
    let initial_digits = after != i;
    i = after;
    if i >= n {
        return false;
    }
    if s[i] == b'.' {
        i += 1;
        if i >= n {
            return false;
        }
        let after = skip_digits(s, i);
        let trailing_digits = after != i;
        i = after;
        if i >= n || (!initial_digits && !trailing_digits) {
            return false;
        }
    }
    if s[i] != b'e' && s[i] != b'E' {
        return false;
    }
    i += 1;
    if i >= n {
        return false;
    }
    i = skip_sign(s, i);
    if i >= n {
        return false;
    }
    skip_digits(s, i) == n
}

/// `WriterStreamRDFBlocks` with `WriterStreamRDFBatched` above it: the
/// statements of one subject in one graph are a batch.
struct Blocks<'a, W: Write> {
    w: Indented<W>,
    terms: TurtleTerms<'a>,
    /// A predicate's text and the width it is measured at.
    predicates: HashMap<u64, (String, usize)>,
    /// The graph whose block is open: its id.
    last_graph: Option<u64>,
    last_subject: bool,
    graph_indent: usize,
}

impl<W: Write> Blocks<'_, W> {
    /// The statements of subject `s`, in graph `graph` for TriG, as pairs of
    /// predicate and object ids.
    fn batch(&mut self, bg: &BeakGraph, graph: Option<(u64, &Term)>, s: u64, pairs: &[(u64, u64)]) -> Result<()> {
        let dictionary = bg.dictionary();
        for &(p, _) in pairs {
            if !self.predicates.contains_key(&p) {
                let term = dictionary.term(IdSpace::Predicate, p)?;
                let mut text = String::new();
                let width = match &term {
                    Term::Iri(i) => {
                        let iri = self.terms.iris.map(i);
                        // Widths.calcWidth: Java's length of the IRI, plus the brackets.
                        let width = iri.encode_utf16().count() + 2;
                        if &**i == RDF_TYPE {
                            text.push('a');
                        } else {
                            self.terms.write(&term, &mut text);
                        }
                        width
                    }
                    other => {
                        self.terms.write(other, &mut text);
                        utf16_len(&text)
                    }
                };
                self.predicates.insert(p, (text, width));
            }
        }
        let subject = dictionary.term(IdSpace::Entity, s)?;
        match graph {
            Some((g, name)) => self.print_batch_quads(g, name, &subject, pairs, dictionary)?,
            None => self.print_batch_triples(&subject, pairs, dictionary)?,
        }
        Ok(())
    }

    fn print_batch_quads(
        &mut self,
        g: u64,
        name: &Term,
        s: &Term,
        pairs: &[(u64, u64)],
        dictionary: &crate::dict::Dictionary,
    ) -> Result<()> {
        if self.last_graph == Some(g) {
            // Same graph, another subject.
            self.w.println(" .");
        } else {
            self.end_graph(Some(g));
            self.start_graph(g, name);
            self.last_graph = Some(g);
        }
        self.print_batch(s, pairs, dictionary)?;
        // No trailing "." yet.
        self.last_subject = true;
        Ok(())
    }

    fn print_batch_triples(&mut self, s: &Term, pairs: &[(u64, u64)], dictionary: &crate::dict::Dictionary) -> Result<()> {
        self.start_batch();
        self.print_batch(s, pairs, dictionary)?;
        self.w.println(" .");
        self.last_graph = None;
        Ok(())
    }

    fn start_batch(&mut self) {
        if self.last_graph.is_some() {
            // The last batch was quads.
            self.end_graph(None);
            self.last_graph = None;
        }
        // A blank line after anything written before.
        if self.w.row > 1 {
            self.w.newline();
        }
    }

    fn print_batch(&mut self, s: &Term, pairs: &[(u64, u64)], dictionary: &crate::dict::Dictionary) -> Result<()> {
        let mut text = String::new();
        self.terms.write(s, &mut text);
        self.w.print(&text);
        if self.w.col() > LONG_SUBJECT {
            self.w.newline();
        } else {
            self.w.print_spaces(GAP_S_P);
        }
        self.w.indent += INDENT_PREDICATE;
        self.w.pad();
        self.write_predicate_object_list(pairs, dictionary)?;
        self.w.indent -= INDENT_PREDICATE;
        Ok(())
    }

    fn write_predicate_object_list(&mut self, pairs: &[(u64, u64)], dictionary: &crate::dict::Dictionary) -> Result<()> {
        // Widths.calcWidthTriples: the widest predicate that is not too wide.
        let width = pairs.iter().map(|(p, _)| self.predicates[p].1).filter(|&w| w <= LONG_PREDICATE).fold(MIN_PREDICATE, usize::max);
        let mut text = String::new();
        for (i, &(p, o)) in pairs.iter().enumerate() {
            if i > 0 {
                self.w.println(";");
            }
            self.w.print(&self.predicates[&p].0);
            self.w.pad_to(width);
            self.w.print_spaces(GAP_P_O);
            text.clear();
            self.terms.write(&dictionary.term(IdSpace::Object, o)?, &mut text);
            self.w.print(&text);
        }
        Ok(())
    }

    fn finalize_run(&mut self) {
        if self.last_graph.is_some() {
            // The last batch was a quad's.
            self.end_graph(None);
        }
    }

    fn start_graph(&mut self, g: u64, name: &Term) {
        self.start_batch();
        if self.last_graph.is_none() {
            self.last_subject = false;
            // Never Jena's generated default-graph node: the graph is named,
            // and the brace ends its line.
            let mut text = String::new();
            self.terms.write(name, &mut text);
            self.w.print(&text);
            self.w.print(" ");
            self.w.println("{");
            self.graph_indent = INDENT_GNMD;
            self.w.indent += self.graph_indent;
        }
        self.last_graph = Some(g);
    }

    fn end_graph(&mut self, g: Option<u64>) {
        let Some(last) = self.last_graph else {
            return;
        };
        if Some(last) != g {
            if self.last_subject {
                self.w.print(" .");
            }
            // The brace on a line of its own.
            self.w.indent -= self.graph_indent;
            self.w.newline();
            self.w.println("}");
            self.last_subject = false;
            self.last_graph = None;
        }
    }
}

/// Writes triples as the reference's endpoint answers a `CONSTRUCT` or
/// `DESCRIBE` in Turtle: Jena's streaming blocks writer (`TURTLE_BLOCKS`),
/// given the query's prefixes first, then the triples in the order they come.
///
/// The prefixes are written `PREFIX p: <iri>`, in the order Jena gives a
/// query's back (`java::prefix_map`), and each is put in the writer's prefix
/// map, by which IRIs are written as prefixed names. A run of triples with
/// one subject is a block, as in [`write_turtle`]; `rdf:type` is written `a`
/// unless a prefix names the RDF namespace, and is then a prefixed name.
/// Returns how many triples were written.
pub fn write_turtle_stream(
    out: impl Write,
    prefixes: &[(String, String)],
    triples: &mut dyn Iterator<Item = io::Result<(Term, Term, Term)>>,
) -> io::Result<u64> {
    let given = super::java::prefix_map(prefixes);
    let map = Prefixes::new(&given);
    let mut w = Indented::new(out);
    for (prefix, iri) in &given {
        // RiotLib.writePrefixNewStyle; "PREFIX p: " is past the column it pads to.
        w.print("PREFIX ");
        w.print(prefix);
        w.print(": ");
        w.print("<");
        w.print(iri);
        w.print(">");
        w.newline();
    }
    let mut stream =
        Stream { w, terms: TurtleTerms { iris: Resolver::new(None), labels: HashMap::new(), prefixes: Some(&map), labelled: false } };
    let mut count = 0;
    let mut batch: Vec<(Term, Term)> = Vec::new();
    let mut subject: Option<Term> = None;
    for t in triples {
        let (s, p, o) = t?;
        if subject.as_ref() != Some(&s) {
            if let Some(subject) = &subject {
                stream.batch(subject, &batch);
            }
            batch.clear();
            subject = Some(s);
        }
        batch.push((p, o));
        count += 1;
    }
    if let Some(subject) = &subject {
        stream.batch(subject, &batch);
    }
    stream.w.finish()?;
    Ok(count)
}

/// `NodeFunctions.str` of a triple term, as Jena gives it outside strict
/// SPARQL: `<< s p o >>`, each part as `NodeFmtLib.strTTL` writes it (Turtle
/// with no prefixes: `37` bare, `"42"^^<...#int>`, a triple term `<<( ... )>>`).
/// `None` for another term.
pub fn jena_str_of_triple(t: &Term) -> Option<String> {
    let Term::Triple(t) = t else { return None };
    let mut terms = TurtleTerms { iris: Resolver::new(None), labels: HashMap::new(), prefixes: None, labelled: true };
    let mut out = String::from("<< ");
    terms.write(&t.subject, &mut out);
    out.push(' ');
    terms.write(&t.predicate, &mut out);
    out.push(' ');
    terms.write(&t.object, &mut out);
    out.push_str(" >>");
    Some(out)
}

/// `WriterStreamRDFBlocks` for triples alone, over terms.
struct Stream<'a, W: Write> {
    w: Indented<W>,
    terms: TurtleTerms<'a>,
}

impl<W: Write> Stream<'_, W> {
    /// `printBatchTriples`.
    fn batch(&mut self, s: &Term, pairs: &[(Term, Term)]) {
        // startBatch: a blank line after anything written before.
        if self.w.row > 1 {
            self.w.newline();
        }
        let mut text = String::new();
        self.terms.write(s, &mut text);
        self.w.print(&text);
        if self.w.col() > LONG_SUBJECT {
            self.w.newline();
        } else {
            self.w.print_spaces(GAP_S_P);
        }
        self.w.indent += INDENT_PREDICATE;
        self.w.pad();
        let prefixes = self.terms.prefixes.expect("a stream writer has a prefix map");
        // Widths.calcWidthTriples, skipping a predicate that repeats the one before.
        let mut width = MIN_PREDICATE;
        let mut previous: Option<&Term> = None;
        for (p, _) in pairs {
            if previous == Some(p) {
                continue;
            }
            let w = prefixes.width(p);
            if w > LONG_PREDICATE {
                continue;
            }
            width = width.max(w);
            previous = Some(p);
        }
        for (i, (p, o)) in pairs.iter().enumerate() {
            if i > 0 {
                self.w.println(";");
            }
            text.clear();
            match p {
                Term::Iri(i) if !prefixes.rdf && &**i == RDF_TYPE => text.push('a'),
                p => self.terms.write(p, &mut text),
            }
            self.w.print(&text);
            self.w.pad_to(width);
            self.w.print_spaces(GAP_P_O);
            text.clear();
            self.terms.write(o, &mut text);
            self.w.print(&text);
        }
        self.w.indent -= INDENT_PREDICATE;
        self.w.println(" .");
    }
}

/// Jena's `PrefixMapStd`, as a stream writer fills it from its `prefix` calls.
pub(crate) struct Prefixes {
    /// Each prefix and its IRI in the order its `ConcurrentHashMap` gives
    /// them back: the order a prefix is looked for in, when the IRI's
    /// namespace is no prefix's.
    entries: Vec<(String, String)>,
    /// `uriToPrefix`: an IRI's prefix, the last one given for it.
    by_iri: HashMap<String, String>,
    /// Whether a prefix names the RDF namespace (`countPrefixesForRDF`).
    rdf: bool,
}

impl Prefixes {
    /// The map of prefixes given in this order.
    pub(crate) fn new(given: &[(String, String)]) -> Prefixes {
        let hashes: Vec<i32> = given.iter().map(|(prefix, _)| super::java::string_hash(prefix)).collect();
        let entries = super::java::concurrent_hash_map_order(&hashes).into_iter().map(|i| given[i].clone()).collect();
        let mut by_iri = HashMap::new();
        for (prefix, iri) in given {
            by_iri.insert(iri.clone(), prefix.clone());
        }
        Prefixes { entries, by_iri, rdf: given.iter().any(|(_, iri)| iri == crate::term::RDF) }
    }

    /// `abbrev`: the prefix of the IRI's namespace (up to its last `#`, else
    /// its last `/`), else the first prefix whose IRI starts it, with what
    /// follows, if that holds no `/` or `#`.
    pub(crate) fn abbrev<'i>(&self, iri: &'i str) -> Option<(&str, &'i str)> {
        let safe = |local: &str| !local.contains(['/', '#']);
        let cut = iri.rfind('#').or_else(|| iri.rfind('/'));
        if let Some(cut) = cut {
            if let Some(prefix) = self.by_iri.get(&iri[..=cut]) {
                let local = &iri[cut + 1..];
                if safe(local) {
                    return Some((prefix, local));
                }
            }
        }
        self.entries.iter().find_map(|(prefix, ns)| {
            let local = iri.strip_prefix(ns.as_str())?;
            safe(local).then_some((prefix.as_str(), local))
        })
    }

    /// `Widths.calcWidth` of a predicate: its prefixed name's length (tested
    /// by `abbrev` alone), 1 for `rdf:type` written `a`, else the IRI's and
    /// its brackets'. Java lengths.
    fn width(&self, p: &Term) -> usize {
        let Term::Iri(iri) = p else { return utf16_len(&p.to_string()) };
        match self.abbrev(iri) {
            None => utf16_len(iri) + 2,
            Some(_) if !self.rdf && &**iri == RDF_TYPE => 1,
            Some((prefix, local)) => utf16_len(prefix) + 1 + utf16_len(local),
        }
    }
}

/// `NodeFormatterTTL.safePrefixName`: whether `prefix:local` is written as is.
/// On UTF-16 code units, as Java's `charAt`; a surrogate counts as a letter.
fn safe_prefix_name(prefix: &str, local: &str) -> bool {
    safe_name(prefix, pn_chars_base, |c| pn_chars(c) || c == u16::from(b'.'), pn_chars)
        && safe_name(
            local,
            |c| pn_chars_u(c) || is_digit(c) || c == u16::from(b':'),
            |c| pn_chars(c) || c == u16::from(b'.') || c == u16::from(b':'),
            |c| pn_chars(c) || c == u16::from(b':'),
        )
}

/// `safeForPrefix` and `safeForPrefixLocalname`: a first unit, any middle
/// ones, a last one. As in Jena, the middle's scan ends at the last unit even
/// when it started past it, so a single unit is tested as first and as last.
fn safe_name(s: &str, first: impl Fn(u16) -> bool, middle: impl Fn(u16) -> bool, last: impl Fn(u16) -> bool) -> bool {
    let units: Vec<u16> = s.encode_utf16().collect();
    let n = units.len();
    if n == 0 {
        return true;
    }
    if !first(units[0]) {
        return false;
    }
    let max = n - 1;
    let idx = (1..max).find(|&i| !middle(units[i])).unwrap_or(max);
    last(units[idx]) && idx + 1 == n
}

fn is_digit(c: u16) -> bool {
    (u16::from(b'0')..=u16::from(b'9')).contains(&c)
}

/// `RiotChars.isPNCharsBase`, on a UTF-16 unit.
fn pn_chars_base(c: u16) -> bool {
    matches!(c, 0x41..=0x5A | 0x61..=0x7A | 0xC0..=0xD6 | 0xD8..=0xF6 | 0xF8..=0x2FF | 0x370..=0x37D | 0x37F..=0x1FFF
        | 0x200C..=0x200D | 0x2070..=0x218F | 0x2C00..=0x2FEF | 0x3001..=0xD7FF | 0xD800..=0xDFFF | 0xF900..=0xFDCF
        | 0xFDF0..=0xFFFD)
}

fn pn_chars_u(c: u16) -> bool {
    pn_chars_base(c) || c == u16::from(b'_')
}

fn pn_chars(c: u16) -> bool {
    pn_chars_u(c) || is_digit(c) || c == u16::from(b'-') || c == 0xB7 || (0x300..=0x36F).contains(&c) || (0x203F..=0x2040).contains(&c)
}

/// Jena's `IndentedWriter`, as far as the blocks writer uses it: a column, an
/// indent that the first character of a line pads up to, a count of lines.
/// Columns are UTF-16 code units. Text given to it holds no line break.
struct Indented<W: Write> {
    out: W,
    buf: String,
    error: Option<io::Error>,
    column: usize,
    row: usize,
    indent: usize,
    starting_new_line: bool,
}

impl<W: Write> Indented<W> {
    fn new(out: W) -> Self {
        Indented { out, buf: String::with_capacity(1 << 17), error: None, column: 0, row: 1, indent: 0, starting_new_line: true }
    }

    /// `lineStart`: the indent, if the line is not that far yet.
    fn line_start(&mut self) {
        self.pad_internal();
        self.starting_new_line = false;
    }

    fn pad_internal(&mut self) {
        while self.column < self.indent {
            self.buf.push(' ');
            self.column += 1;
        }
    }

    fn print(&mut self, s: &str) {
        debug_assert!(!s.contains(['\n', '\r']));
        if s.is_empty() {
            return;
        }
        // Every character starts with lineStart; only the first one can pad.
        self.line_start();
        self.buf.push_str(s);
        self.column += utf16_len(s);
    }

    /// `print(char, n)`: lineStart even for none.
    fn print_spaces(&mut self, n: usize) {
        self.line_start();
        self.buf.extend(std::iter::repeat_n(' ', n));
        self.column += n;
    }

    fn println(&mut self, s: &str) {
        self.print(s);
        self.newline();
    }

    fn newline(&mut self) {
        self.line_start();
        self.buf.push('\n');
        self.starting_new_line = true;
        self.row += 1;
        self.column = 0;
        if self.buf.len() >= 1 << 16 {
            self.flush_buf();
        }
    }

    /// `pad()`: to the indent.
    fn pad(&mut self) {
        if self.starting_new_line && self.indent > 0 {
            self.line_start();
        }
        self.pad_internal();
    }

    /// `pad(col)`: to `col` past the indent, with no lineStart.
    fn pad_to(&mut self, col: usize) {
        let col = col + self.indent;
        while self.column < col {
            self.buf.push(' ');
            self.column += 1;
        }
    }

    /// `getCol()`.
    fn col(&self) -> usize {
        self.column.max(self.indent)
    }

    fn flush_buf(&mut self) {
        if self.error.is_none() {
            if let Err(e) = self.out.write_all(self.buf.as_bytes()) {
                self.error = Some(e);
            }
        }
        self.buf.clear();
    }

    fn finish(mut self) -> io::Result<()> {
        self.flush_buf();
        if let Some(e) = self.error.take() {
            return Err(e);
        }
        self.out.flush()
    }
}

fn utf16_len(s: &str) -> usize {
    if s.is_ascii() { s.len() } else { s.chars().map(char::len_utf16).sum() }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::term::RDF;

    #[test]
    fn bare_literals() {
        let integer = |s: &str| valid_integer(s.as_bytes());
        let decimal = |s: &str| valid_decimal(s.as_bytes());
        let double = |s: &str| valid_double(s.as_bytes());
        assert!(integer("0") && integer("-1") && integer("+5") && integer("007"));
        // The writer's own leniency: a sign alone.
        assert!(integer("+") && integer("-"));
        assert!(!integer("") && !integer(" 6 ") && !integer("1.0") && !integer("x"));
        assert!(decimal("0.0") && decimal(".5") && decimal("-.5") && decimal("+1.0"));
        assert!(!decimal(".") && !decimal("1.") && !decimal("+.") && !decimal("1") && !decimal("1.5e0"));
        assert!(double("1.5E10") && double("-2E-3") && double(".5e1") && double("5.e1") && double("e5"));
        assert!(!double("1.0") && !double("5.") && !double(".e1") && !double("1e") && !double("1e+") && !double("INF"));
        assert!(abbreviated("true", &format!("{XSD}boolean")) && !abbreviated("1", &format!("{XSD}boolean")));
        assert!(!abbreviated("1", &format!("{XSD}int")) && !abbreviated("1", &format!("{RDF}langString")));
    }

    #[test]
    fn columns_are_utf16() {
        let mut w = Indented::new(Vec::new());
        w.print("😀a");
        assert_eq!(w.col(), 3);
        w.indent = 8;
        w.pad();
        w.newline();
        w.print("x");
        assert_eq!(w.column, 9);
    }
}
