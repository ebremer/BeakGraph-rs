//! N-Triples and N-Quads (RDF 1.2), with rdf-array's sequences when it is on.
//!
//! One statement a line: subject, predicate, object, an optional graph name,
//! a full stop. Objects may be triple terms, `<<( s p o )>>`, and, with
//! rdf-array on, sequences, `( e1 e2 ... )`, whose elements may be `undef`, an
//! empty slot; with it off a `(` is an error, as these syntaxes have no lists.
//! This is the syntax the reference's `-export NT|NQ` writes, so a store
//! exported there is read here, and one exported here there.

use super::turtle::{Lexer, Tok, language_literal};
use crate::term::{Literal, Term};
use crate::{Error, Result};

/// One statement as it was written: the graph name is `None` in the default graph.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Statement {
    /// The subject.
    pub subject: Term,
    /// The predicate.
    pub predicate: Term,
    /// The object.
    pub object: Term,
    /// The graph name, when the statement has one.
    pub graph: Option<Term>,
}

/// How deep triple terms and sequences may nest in one statement (SPEC §9.5).
const MAX_DEPTH: usize = crate::dict::MAX_NESTING;

/// One line, read with the tokens of the Turtle family: the reference's Jena
/// has one tokenizer for all of them, and what it takes or refuses in a
/// Turtle document - white space before `@en` and `^^`, a blank node label's
/// characters, a space in an IRI - it takes or refuses here.
struct Line<'a> {
    lexer: Lexer<'a>,
    tok: Tok,
    tok_at: usize,
    /// Whether `( ... )` is a sequence (rdf-array) or an error.
    rdf_array: bool,
}

impl Line<'_> {
    fn advance(&mut self) -> Result<Tok> {
        let (next, at) = self.lexer.token()?;
        self.tok_at = at;
        Ok(std::mem::replace(&mut self.tok, next))
    }

    fn error(&self, what: impl std::fmt::Display) -> Error {
        self.lexer.error(self.tok_at, what)
    }

    fn iri(&mut self, what: &str) -> Result<Term> {
        match self.advance()? {
            // IRIs are taken as they are written: these syntaxes have no base to resolve against.
            Tok::Iri(iri) => Ok(Term::Iri(iri.into())),
            other => Err(self.error(format!("expected an IRI for {what}: found {}", other.describe()))),
        }
    }

    /// Any term an object, or an element of a sequence, can be.
    fn term(&mut self, depth: usize) -> Result<Term> {
        if depth > MAX_DEPTH {
            return Err(self.error(format!("terms nested deeper than {MAX_DEPTH} levels")));
        }
        Ok(match self.advance()? {
            Tok::Iri(iri) => Term::Iri(iri.into()),
            Tok::Bnode(label) => Term::Blank(label.into()),
            Tok::Str(value, false) => Term::Literal(Literal::simple(value)),
            Tok::LitLang(value, tag) => language_literal(value, &tag).map_err(|what| self.error(what))?,
            Tok::LitDt(value, datatype) => match *datatype {
                Tok::Iri(iri) => Term::Literal(Literal::typed(value, iri)),
                other => return Err(self.error(format!("a datatype must be an IRI: found {}", other.describe()))),
            },
            Tok::LTriple => {
                let subject = self.term(depth + 1)?;
                let predicate = self.iri("a predicate")?;
                let object = self.term(depth + 1)?;
                if self.tok != Tok::RTriple {
                    return Err(self.error(format!("expected )>>: found {}", self.tok.describe())));
                }
                self.advance()?;
                Term::triple(subject, predicate, object)
            }
            Tok::LParen if !self.rdf_array => {
                return Err(self.error("'( ... )' is an RDF-array sequence, and rdf-array is off"));
            }
            Tok::LParen => {
                let mut elements = Vec::new();
                loop {
                    match &self.tok {
                        Tok::RParen => {
                            self.advance()?;
                            break Term::Sequence(elements);
                        }
                        Tok::Keyword(word) if word.eq_ignore_ascii_case("undef") => {
                            self.advance()?;
                            elements.push(None);
                        }
                        _ => elements.push(Some(self.term(depth + 1)?)),
                    }
                }
            }
            other => return Err(self.error(format!("expected a term: found {}", other.describe()))),
        })
    }
}

/// Parses one line. `None` for a line that holds no statement: an empty one,
/// a comment, a `VERSION` directive. `( ... )` is a sequence with `rdf_array`,
/// an error without.
pub fn parse_line(line: &str, rdf_array: bool) -> Result<Option<Statement>> {
    let mut l = Line { lexer: Lexer::of_str(line), tok: Tok::Eof, tok_at: 0, rdf_array };
    let in_line = |e: Error| match e {
        // The lexer counts lines in what it is given, which is one line.
        Error::Invalid(m) => Error::Invalid(format!("{}: {}", m.strip_prefix("line 1, ").unwrap_or(&m), line.trim_end())),
        other => other,
    };
    let mut statement = || -> Result<Option<Statement>> {
        l.advance()?;
        match &l.tok {
            Tok::Eof => return Ok(None),
            Tok::Keyword(word) if word.eq_ignore_ascii_case("VERSION") => {
                l.advance()?;
                return match l.advance()? {
                    Tok::Str(_, false) if l.tok == Tok::Eof => Ok(None),
                    _ => Err(l.error("VERSION takes one quoted string")),
                };
            }
            _ => {}
        }
        let subject = l.term(0)?;
        let predicate = l.iri("a predicate")?;
        let object = l.term(0)?;
        let graph = match l.tok {
            Tok::Iri(_) | Tok::Bnode(_) => Some(l.term(0)?),
            _ => None,
        };
        if l.tok != Tok::Dot {
            return Err(l.error(format!("expected '.': found {}", l.tok.describe())));
        }
        l.advance()?;
        if l.tok != Tok::Eof {
            return Err(l.error(format!("text after the statement's full stop: {}", l.tok.describe())));
        }
        Ok(Some(Statement { subject, predicate, object, graph }))
    };
    statement().map_err(in_line)
}

/// Reads statements from `input`, one a line ([`parse_line`]), and hands each
/// to `sink`. An error names the line.
pub fn parse(input: impl std::io::BufRead, rdf_array: bool, mut sink: impl FnMut(Statement) -> Result<()>) -> Result<()> {
    let mut number = 0u64;
    for line in input.lines() {
        number += 1;
        let line = line?;
        if let Some(statement) = numbered_line(number, &line, rdf_array)? {
            sink(statement)?;
        }
    }
    Ok(())
}

/// Line `number` (from 1), its line end taken off: its statement, if it holds one.
fn numbered_line(number: u64, line: &str, rdf_array: bool) -> Result<Option<Statement>> {
    let line = if number == 1 { line.trim_start_matches('\u{feff}') } else { line };
    match parse_line(line, rdf_array) {
        Err(Error::Invalid(what)) => Err(Error::invalid(format!("line {number}: {what}"))),
        other => other,
    }
}

/// Text a piece, cut at a line end: enough that a piece is worth a thread.
const PIECE: usize = 1 << 20;

/// What a piece of text gave: its statements, and the error that ended it,
/// as its last item.
struct Parsed {
    statements: Vec<Statement>,
    error: Option<Error>,
}

/// The lines of `text`, a piece whose first line is line `first`, as
/// [`std::io::BufRead::lines`] cuts them.
fn parse_piece(text: &[u8], first: u64, rdf_array: bool) -> Parsed {
    let mut parsed = Parsed { statements: Vec::new(), error: None };
    let (mut rest, mut number) = (text, first);
    while !rest.is_empty() {
        let line = match rest.iter().position(|&b| b == b'\n') {
            Some(i) => {
                let line = &rest[..i];
                rest = &rest[i + 1..];
                line.strip_suffix(b"\r").unwrap_or(line)
            }
            None => std::mem::take(&mut rest),
        };
        let Ok(line) = std::str::from_utf8(line) else {
            // As `lines()` refuses it.
            parsed.error = Some(std::io::Error::new(std::io::ErrorKind::InvalidData, "stream did not contain valid UTF-8").into());
            return parsed;
        };
        match numbered_line(number, line, rdf_array) {
            Ok(Some(statement)) => parsed.statements.push(statement),
            Ok(None) => {}
            Err(e) => {
                parsed.error = Some(e);
                return parsed;
            }
        }
        number += 1;
    }
    parsed
}

/// As [`parse`], the lines read on up to `threads` threads: the text is cut
/// into pieces at line ends, the pieces parsed at once, and their statements
/// handed to `sink` in their order, on this thread. What `sink` sees, and the
/// error that stops it, are what [`parse`] gives.
pub fn parse_parallel(
    mut input: impl std::io::Read + Send,
    threads: usize,
    rdf_array: bool,
    mut sink: impl FnMut(Statement) -> Result<()>,
) -> Result<()> {
    use std::collections::BTreeMap;
    use std::sync::mpsc::{Receiver, channel, sync_channel};
    use std::sync::{Arc, Mutex};
    if threads <= 1 {
        return parse(std::io::BufReader::new(input), rdf_array, sink);
    }
    // Pieces read but not yet given to `sink`, at most: enough to keep the
    // parsers ahead of `sink`, which is slower than they are, and few enough
    // that the statements waiting are a bounded heap, whatever the threads.
    let in_flight = (threads * 2).clamp(4, 16);
    // A piece: its place in the text, the number of its first line, its bytes.
    type Piece = (u64, u64, Vec<u8>);
    let (work_tx, work_rx) = sync_channel::<Piece>(in_flight);
    let work_rx: Arc<Mutex<Receiver<Piece>>> = Arc::new(Mutex::new(work_rx));
    let (done_tx, done_rx) = channel::<(u64, Parsed)>();
    let (token_tx, token_rx) = sync_channel::<()>(in_flight);
    for _ in 0..in_flight {
        token_tx.send(()).expect("room for every token");
    }
    std::thread::scope(|scope| {
        // The reader: pieces cut after a line end, numbered, each with the number of its first line.
        let reader = scope.spawn(move || -> Result<()> {
            let (mut carry, mut seq, mut line) = (Vec::new(), 0u64, 1u64);
            loop {
                if token_rx.recv().is_err() {
                    return Ok(()); // `sink` has stopped
                }
                let mut piece: Vec<u8> = std::mem::take(&mut carry);
                let mut failed = None;
                let at_end = loop {
                    let start = piece.len();
                    piece.resize(start + PIECE, 0);
                    let mut filled = start;
                    while filled < piece.len() {
                        match input.read(&mut piece[filled..]) {
                            Ok(0) => break,
                            Ok(n) => filled += n,
                            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
                            Err(e) => {
                                failed = Some(e);
                                break;
                            }
                        }
                    }
                    piece.truncate(filled);
                    if failed.is_some() {
                        // The lines read whole before the failed read are still read.
                        let whole = piece.iter().rposition(|&b| b == b'\n').map_or(0, |i| i + 1);
                        piece.truncate(whole);
                        break true;
                    }
                    if filled < start + PIECE {
                        break true;
                    }
                    // Cut after the last line end; a line longer than a piece reads on.
                    if let Some(i) = piece[start..].iter().rposition(|&b| b == b'\n') {
                        carry = piece.split_off(start + i + 1);
                        break false;
                    }
                };
                let first = line;
                line += piece.iter().filter(|&&b| b == b'\n').count() as u64;
                if work_tx.send((seq, first, piece)).is_err() {
                    return Ok(());
                }
                seq += 1;
                if at_end {
                    return failed.map_or(Ok(()), |e| Err(e.into()));
                }
            }
        });
        // The parsers.
        let workers: Vec<_> = (0..threads)
            .map(|_| {
                let (work_rx, done_tx) = (Arc::clone(&work_rx), done_tx.clone());
                scope.spawn(move || {
                    loop {
                        let next = work_rx.lock().unwrap_or_else(|e| e.into_inner()).recv();
                        let Ok((seq, first, piece)) = next else { break };
                        if done_tx.send((seq, parse_piece(&piece, first, rdf_array))).is_err() {
                            break;
                        }
                    }
                })
            })
            .collect();
        drop(done_tx);
        // This thread: the pieces in their order, to `sink`.
        let mut waiting: BTreeMap<u64, Parsed> = BTreeMap::new();
        let mut next = 0u64;
        let outcome = (|| -> Result<()> {
            for (seq, parsed) in done_rx.iter() {
                waiting.insert(seq, parsed);
                while let Some(Parsed { statements, error }) = waiting.remove(&next) {
                    for statement in statements {
                        sink(statement)?;
                    }
                    if let Some(error) = error {
                        return Err(error);
                    }
                    next += 1;
                    let _ = token_tx.send(());
                }
            }
            Ok(())
        })();
        // Stop the reader and the parsers, whatever happened.
        drop(token_tx);
        drop(done_rx);
        let read = reader.join().unwrap_or_else(|e| std::panic::resume_unwind(e));
        for w in workers {
            w.join().unwrap_or_else(|e| std::panic::resume_unwind(e));
        }
        outcome?;
        read
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::term::XSD;

    fn one(line: &str) -> Statement {
        parse_line(line, true).unwrap_or_else(|e| panic!("{line}: {e}")).expect("a statement")
    }

    #[test]
    fn the_lines_an_export_writes_are_read_back() {
        for line in [
            "<http://ex/s> <http://ex/p> <http://ex/o> .",
            "_:Bb00000000000000000002 <http://ex/q> \"plain\" .",
            "<http://ex/s1> <http://ex/lang> \"hello\"@en--rtl .",
            "<http://ex/s1> <http://ex/lang> \"hello\"@en-US .",
            "<http://ex/s1> <http://ex/num> \"-7\"^^<http://www.w3.org/2001/XMLSchema#int> .",
            "<http://ex/s> <http://ex/v> \"a\\nb\\t\\\"q\\\"\\\\\" .",
            "<http://ex/s3> <http://ex/p> \"in-bnode-graph\" _:Bb00000000000000000003 .",
            "<http://ex/s2> <http://ex/p> <http://ex/o1> <http://ex/g1> .",
            "<http://ex/r> <http://ex/says> <<( <http://ex/a> <http://ex/b> <<( <http://ex/x> <http://ex/y> \"42\"^^<http://www.w3.org/2001/XMLSchema#integer> )>> )>> .",
            "<http://ex/q> <http://ex/seq> () .",
            "<http://ex/q> <http://ex/seq> ( \"a\"@en _:Bb00000000000000000002 ) .",
            "<http://ex/q> <http://ex/seq> ( \"1\"^^<http://www.w3.org/2001/XMLSchema#integer> undef ( undef ) <http://ex/a> ) <http://ex/g> .",
        ] {
            let st = one(line);
            let mut written = format!("{} {} {}", st.subject, st.predicate, st.object);
            if let Some(g) = &st.graph {
                written.push_str(&format!(" {g}"));
            }
            written.push_str(" .");
            // Blank node labels are written with Jena's B prefix; the rest is the line itself.
            assert_eq!(written.replace("_:BBb", "_:Bb"), line);
        }
    }

    #[test]
    fn terms() {
        let st = one("<http://ex/s> <http://ex/p> \"caf\\u00E9 \\U0001F600\"@EN-us .  # a comment");
        assert_eq!(st.object, Term::Literal(Literal::lang("café 😀", "en-US", None)));
        let st = one("  <http://ex/s>\t<http://ex/p>\t\"5\"^^<http://www.w3.org/2001/XMLSchema#int>.");
        assert_eq!(st.object, Term::Literal(Literal::typed("5", format!("{XSD}int"))));
        let st = one("_:b1 <http://ex/p> _:b2.");
        assert_eq!((st.subject, st.object), (Term::blank("b1"), Term::blank("b2")));
        let st = one("<http://ex/s> <http://ex/p> <http://ex/caf\\u00E9> <http://ex/g>.");
        assert_eq!(st.object, Term::iri("http://ex/café"));
        assert_eq!(st.graph, Some(Term::iri("http://ex/g")));
        assert_eq!(parse_line("", true).unwrap(), None);
        assert_eq!(parse_line("   # nothing here", true).unwrap(), None);
        assert_eq!(parse_line("VERSION \"1.2\"", true).unwrap(), None);
    }

    #[test]
    fn a_sequence_is_refused_with_rdf_array_off() {
        let triple = "<http://ex/s> <http://ex/p> <<( <http://ex/a> <http://ex/b> 'x' )>> .";
        assert_eq!(parse_line(triple, false).unwrap(), parse_line(triple, true).unwrap());
        for line in ["<http://ex/s> <http://ex/p> () .", "<http://ex/s> <http://ex/p> ( <http://ex/a> undef ) ."] {
            assert!(parse_line(line, true).is_ok(), "{line}");
            let e = parse_line(line, false).unwrap_err().to_string();
            assert!(e.contains("rdf-array is off"), "{line}: {e}");
        }
    }

    #[test]
    fn what_is_not_a_statement_is_an_error_that_shows_where() {
        for bad in [
            "<http://ex/s> <http://ex/p> <http://ex/o>",
            "<http://ex/s> <http://ex/p> .",
            "<http://ex/s> \"p\" <http://ex/o> .",
            "<http://ex/s> <http://ex/p> \"unterminated .",
            "<http://ex/s> <http://ex/p> \"x\"@en--up .",
            "<http://ex/s> <http://ex/p> \"x\"^^int .",
            "<http://ex/s> <http://ex/p> \"\\q\" .",
            "<http://ex/s> <http://ex/p> ( <http://ex/a> .",
            "<http://ex/s> <http://ex/p> <<( <http://ex/a> <http://ex/b> )>> .",
            "<http://ex/s> <http://ex/p> <http://ex/o> . extra",
            "<http://ex/s <http://ex/p> <http://ex/o> .",
        ] {
            let e = parse_line(bad, true).unwrap_err().to_string();
            assert!(e.contains("column"), "{bad}: {e}");
        }
        let input = "<http://ex/s> <http://ex/p> <http://ex/o> .\n\nbroken\n";
        let e = parse(input.as_bytes(), true, |_| Ok(())).unwrap_err().to_string();
        assert!(e.starts_with("line 3:"), "{e}");
    }
}
