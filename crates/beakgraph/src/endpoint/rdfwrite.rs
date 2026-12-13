//! Triples written out: N-Triples, Turtle and RDF/XML, for what the endpoint
//! answers with a graph - a `CONSTRUCT` or `DESCRIBE`, a container's
//! description, the metadata cache. (JSON-LD is the reference's own, from
//! [`crate::export::write_graph_jsonld`], and so is a `CONSTRUCT`'s or
//! `DESCRIBE`'s Turtle, from [`crate::export::write_turtle_stream`].)
//!
//! The statements are the same as the reference's; the text here is not
//! Jena's: Turtle (a directory's descriptions, the metadata; Jena's pretty
//! writer there) groups a subject's statements and abbreviates with the
//! prefixes it is given, RDF/XML is one `rdf:Description` a subject.

use std::io::{self, Write};

use crate::term::Term;

/// A statement.
pub type Triple = (Term, Term, Term);

/// Writes triples as N-Triples.
pub fn write_ntriples(out: &mut dyn Write, triples: &mut dyn Iterator<Item = io::Result<Triple>>) -> io::Result<u64> {
    let mut n = 0;
    for t in triples {
        let (s, p, o) = t?;
        writeln!(out, "{s} {p} {o} .")?;
        n += 1;
    }
    Ok(n)
}

/// Writes triples as Jena's pretty Turtle writer writes them (`RDFFormat.TURTLE`,
/// which the reference's directory endpoint writes its models in), with
/// `prefixes` (name, namespace), the triples added in this order to a Jena
/// model ([`crate::export::write_turtle_pretty`]).
pub fn write_turtle(
    out: &mut dyn Write,
    prefixes: &[(String, String)],
    triples: &mut dyn Iterator<Item = io::Result<Triple>>,
) -> io::Result<u64> {
    let held = triples.collect::<io::Result<Vec<Triple>>>()?;
    crate::export::write_turtle_pretty(out, prefixes, &held)?;
    Ok(held.len() as u64)
}

/// The `PREFIX` declarations of a query's prologue, in order: what a Turtle
/// answer abbreviates with, as Jena's writer takes the query's prefixes.
pub fn query_prefixes(query: &str) -> Vec<(String, String)> {
    let mut out: Vec<(String, String)> = Vec::new();
    let mut rest = query;
    loop {
        rest = skip_space_and_comments(rest);
        if starts_with_keyword(rest, "BASE") {
            let after = skip_space_and_comments(&rest[4..]);
            match after.strip_prefix('<').and_then(|a| a.find('>').map(|i| &a[i + 1..])) {
                Some(next) => rest = next,
                None => break,
            }
        } else if starts_with_keyword(rest, "PREFIX") {
            let after = skip_space_and_comments(&rest[6..]);
            let Some(colon) = after.find(':') else { break };
            let name = after[..colon].trim().to_owned();
            let after = skip_space_and_comments(&after[colon + 1..]);
            let Some(iri) = after.strip_prefix('<') else { break };
            let Some(end) = iri.find('>') else { break };
            let ns = iri[..end].to_owned();
            out.retain(|(n, _)| *n != name);
            out.push((name, ns));
            rest = &iri[end + 1..];
        } else {
            break;
        }
    }
    out
}

fn starts_with_keyword(s: &str, kw: &str) -> bool {
    s.len() > kw.len() && s[..kw.len()].eq_ignore_ascii_case(kw) && !s.as_bytes()[kw.len()].is_ascii_alphanumeric()
}

fn skip_space_and_comments(mut s: &str) -> &str {
    loop {
        s = s.trim_start();
        if let Some(c) = s.strip_prefix('#') {
            s = c.find('\n').map_or("", |i| &c[i..]);
        } else {
            return s;
        }
    }
}

/// Whether a statement holds what JSON-LD and RDF/XML cannot say: a triple
/// term or a sequence.
pub fn needs_rdf12(t: &Triple) -> bool {
    matches!(t.2, Term::Triple(_) | Term::Sequence(_))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Literal;

    fn t(s: &str, p: &str, o: Term) -> Triple {
        (Term::iri(s), Term::iri(p), o)
    }

    #[test]
    fn turtle_is_jenas_pretty_turtle() {
        let triples = vec![
            t("http://ex.org/s", "http://www.w3.org/1999/02/22-rdf-syntax-ns#type", Term::iri("http://ex.org/C")),
            t("http://ex.org/s", "http://ex.org/p", Term::Literal(Literal::simple("a"))),
            t("http://ex.org/s", "http://ex.org/p", Term::iri("http://ex.org/a b")),
            t("http://ex.org/t", "http://ex.org/p", Term::Literal(Literal::lang("x", "en", None))),
        ];
        let mut out = Vec::new();
        let prefixes = vec![("ex".to_owned(), "http://ex.org/".to_owned())];
        write_turtle(&mut out, &prefixes, &mut triples.into_iter().map(Ok)).unwrap();
        // A predicate's literals and its other objects are lists of their own.
        assert_eq!(
            String::from_utf8(out).unwrap(),
            "PREFIX ex: <http://ex.org/>\n\nex:s    a       ex:C;\n        ex:p    \"a\";\n        ex:p    <http://ex.org/a\\u0020b> .\n\nex:t    ex:p    \"x\"@en .\n"
        );
    }

    #[test]
    fn prefixes_come_from_the_prologue() {
        let q = "# a query\nBASE <http://b/>\nPREFIX ex: <http://ex.org/>\nprefix : <http://d/> CONSTRUCT {} WHERE {}";
        assert_eq!(query_prefixes(q), vec![("ex".to_owned(), "http://ex.org/".to_owned()), (String::new(), "http://d/".to_owned())]);
    }
}
