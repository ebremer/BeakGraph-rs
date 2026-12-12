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
    let dictionary = bg.dictionary();
    let mut blocks = Blocks {
        w: Indented::new(out),
        terms: TurtleTerms { iris: Resolver::new(base), labels: HashMap::new() },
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

/// Terms as Jena's `NodeFormatterTTL` writes them, with no prefixes and no base.
struct TurtleTerms<'a> {
    iris: Resolver<'a>,
    /// `NodeToLabel.createScopeByDocument()`: a blank node's number, in the
    /// order of first writing, over the whole document.
    labels: HashMap<Box<str>, u64>,
}

impl TurtleTerms<'_> {
    fn write(&mut self, term: &Term, out: &mut String) {
        match term {
            Term::Iri(i) => {
                out.push('<');
                let _ = write_iri(out, &self.iris.map(i));
                out.push('>');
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
                    out.push_str("^^<");
                    let _ = write_iri(out, &self.iris.map(l.datatype()));
                    out.push('>');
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
