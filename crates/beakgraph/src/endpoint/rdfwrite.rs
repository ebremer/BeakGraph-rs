//! Triples written out: N-Triples, Turtle, JSON-LD and RDF/XML, for what the
//! endpoint answers with a graph - a `CONSTRUCT` or `DESCRIBE`, a container's
//! description, the metadata cache.
//!
//! The statements are the same as the reference's; the text is not Jena's:
//! Turtle groups a subject's statements and abbreviates with the prefixes it
//! is given, JSON-LD is in expanded form, RDF/XML is one `rdf:Description` a
//! subject.

use std::io::{self, Write};

use serde_json::{Map, Value, json};

use crate::term::{RDF, Term, XSD_STRING};

/// A statement.
pub type Triple = (Term, Term, Term);

const RDF_TYPE: &str = "http://www.w3.org/1999/02/22-rdf-syntax-ns#type";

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

/// Writes triples as Turtle with `prefixes` (name, namespace), a subject's
/// consecutive statements grouped.
pub fn write_turtle(
    out: &mut dyn Write,
    prefixes: &[(String, String)],
    triples: &mut dyn Iterator<Item = io::Result<Triple>>,
) -> io::Result<u64> {
    for (name, ns) in prefixes {
        writeln!(out, "@prefix {name}: <{}> .", escape_iri(ns))?;
    }
    if !prefixes.is_empty() {
        writeln!(out)?;
    }
    let mut last: Option<(Term, Term)> = None;
    let mut n = 0;
    for t in triples {
        let (s, p, o) = t?;
        let object = turtle_term(&o, prefixes);
        match &last {
            Some((ls, lp)) if *ls == s && *lp == p => write!(out, " ,\n        {object}")?,
            Some((ls, _)) if *ls == s => write!(out, " ;\n    {} {object}", turtle_predicate(&p, prefixes))?,
            other => {
                if other.is_some() {
                    writeln!(out, " .")?;
                }
                write!(out, "{} {} {object}", turtle_term(&s, prefixes), turtle_predicate(&p, prefixes))?;
            }
        }
        last = Some((s, p));
        n += 1;
    }
    if last.is_some() {
        writeln!(out, " .")?;
    }
    Ok(n)
}

fn turtle_predicate(p: &Term, prefixes: &[(String, String)]) -> String {
    if p.as_iri() == Some(RDF_TYPE) { "a".to_owned() } else { turtle_term(p, prefixes) }
}

/// A term in Turtle: an IRI abbreviated when a prefix covers it and the rest
/// is a name Turtle takes as it is; anything else as N-Triples spells it.
fn turtle_term(t: &Term, prefixes: &[(String, String)]) -> String {
    if let Term::Iri(iri) = t {
        for (name, ns) in prefixes {
            if let Some(local) = iri.strip_prefix(ns.as_str()) {
                if plain_local_name(local) {
                    return format!("{name}:{local}");
                }
            }
        }
    }
    t.to_string()
}

/// A local name written as it is: letters, digits, `_`, `-` and inner dots,
/// not beginning with `-` or `.`.
fn plain_local_name(local: &str) -> bool {
    let b = local.as_bytes();
    if b.is_empty() {
        return true;
    }
    b.iter().all(|c| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'-' | b'.'))
        && !matches!(b[0], b'-' | b'.')
        && *b.last().expect("not empty") != b'.'
}

fn escape_iri(iri: &str) -> String {
    let mut s = String::new();
    let _ = Term::iri(iri).write_nt(&mut s, &|i| std::borrow::Cow::Borrowed(i));
    s[1..s.len() - 1].to_owned()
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

/// Triples as JSON-LD in expanded form: a node object a subject, in the
/// order the subjects come.
pub fn jsonld(triples: &[Triple]) -> Vec<u8> {
    let mut nodes: indexmap::IndexMap<String, Map<String, Value>> = indexmap::IndexMap::new();
    for (s, p, o) in triples {
        let id = node_id(s);
        let node = nodes.entry(id.clone()).or_insert_with(|| {
            let mut m = Map::new();
            m.insert("@id".into(), Value::String(id.clone()));
            m
        });
        let (key, value) = if p.as_iri() == Some(RDF_TYPE) && matches!(o, Term::Iri(_) | Term::Blank(_)) {
            ("@type".to_owned(), Value::String(node_id(o)))
        } else {
            (p.as_iri().unwrap_or_default().to_owned(), jsonld_object(o))
        };
        match node.entry(key).or_insert_with(|| Value::Array(Vec::new())) {
            Value::Array(values) => values.push(value),
            _ => unreachable!("values are arrays"),
        }
    }
    let doc = Value::Array(nodes.into_values().map(Value::Object).collect());
    let mut out = serde_json::to_vec_pretty(&doc).expect("JSON values serialize");
    out.push(b'\n');
    out
}

fn node_id(t: &Term) -> String {
    match t {
        Term::Iri(i) => i.to_string(),
        Term::Blank(b) => format!("_:{b}"),
        other => other.to_string(),
    }
}

fn jsonld_object(o: &Term) -> Value {
    match o {
        Term::Literal(l) => {
            let mut m = Map::new();
            m.insert("@value".into(), Value::String(l.lexical().to_owned()));
            if let Some(lang) = l.language() {
                m.insert("@language".into(), Value::String(lang.to_owned()));
                if let Some(d) = l.direction() {
                    m.insert("@direction".into(), Value::String(d.as_str().to_owned()));
                }
            } else if l.datatype() != XSD_STRING {
                m.insert("@type".into(), Value::String(l.datatype().to_owned()));
            }
            Value::Object(m)
        }
        other => json!({ "@id": node_id(other) }),
    }
}

/// Triples as RDF/XML; `Err` names a predicate no QName can spell.
pub fn rdfxml(triples: &[Triple]) -> Result<Vec<u8>, String> {
    let mut namespaces: Vec<String> = vec![RDF.to_owned()];
    let mut split = Vec::with_capacity(triples.len());
    let mut directions = false;
    for (_, p, o) in triples {
        let iri = p.as_iri().unwrap_or_default();
        let cut = qname_cut(iri).ok_or_else(|| format!("a predicate RDF/XML cannot write as an element name: <{iri}>"))?;
        let ns = &iri[..cut];
        let index = match namespaces.iter().position(|n| n == ns) {
            Some(i) => i,
            None => {
                namespaces.push(ns.to_owned());
                namespaces.len() - 1
            }
        };
        split.push((index, &iri[cut..]));
        directions |= matches!(o, Term::Literal(l) if l.direction().is_some());
    }
    let prefix = |i: usize| if i == 0 { "rdf".to_owned() } else { format!("j.{}", i - 1) };
    let mut out = String::from("<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<rdf:RDF");
    for (i, ns) in namespaces.iter().enumerate() {
        out.push_str(&format!("\n    xmlns:{}=\"{}\"", prefix(i), xml_attr(ns)));
    }
    if directions {
        out.push_str("\n    xmlns:its=\"http://www.w3.org/2005/11/its\" its:version=\"2.0\"");
    }
    out.push_str(">\n");
    let mut current: Option<&Term> = None;
    for ((s, _, o), (ns, local)) in triples.iter().zip(&split) {
        if current != Some(s) {
            if current.is_some() {
                out.push_str("  </rdf:Description>\n");
            }
            match s {
                Term::Blank(b) => out.push_str(&format!("  <rdf:Description rdf:nodeID=\"{}\">\n", node_name(b))),
                other => out.push_str(&format!("  <rdf:Description rdf:about=\"{}\">\n", xml_attr(other.as_iri().unwrap_or_default()))),
            }
            current = Some(s);
        }
        let element = format!("{}:{local}", prefix(*ns));
        match o {
            Term::Iri(i) => out.push_str(&format!("    <{element} rdf:resource=\"{}\"/>\n", xml_attr(i))),
            Term::Blank(b) => out.push_str(&format!("    <{element} rdf:nodeID=\"{}\"/>\n", node_name(b))),
            Term::Literal(l) => {
                let mut attrs = String::new();
                if let Some(lang) = l.language() {
                    attrs.push_str(&format!(" xml:lang=\"{}\"", xml_attr(lang)));
                    if let Some(d) = l.direction() {
                        attrs.push_str(&format!(" its:dir=\"{}\"", d.as_str()));
                    }
                } else if l.datatype() != XSD_STRING {
                    attrs.push_str(&format!(" rdf:datatype=\"{}\"", xml_attr(l.datatype())));
                }
                out.push_str(&format!("    <{element}{attrs}>{}</{element}>\n", xml_text(l.lexical())));
            }
            _ => return Err("a triple term or a sequence, which RDF/XML cannot write".into()),
        }
    }
    if current.is_some() {
        out.push_str("  </rdf:Description>\n");
    }
    out.push_str("</rdf:RDF>\n");
    Ok(out.into_bytes())
}

/// Where an IRI splits into a namespace and a local name that is an NCName:
/// the local name the longest such suffix. `None` when there is none.
fn qname_cut(iri: &str) -> Option<usize> {
    let name_char = |c: char| c.is_alphanumeric() || matches!(c, '_' | '-' | '.' | '\u{B7}');
    let start_char = |c: char| c.is_alphabetic() || c == '_';
    let mut cut = iri.len();
    for (i, c) in iri.char_indices().rev() {
        if !name_char(c) {
            break;
        }
        cut = i;
    }
    // The local name must begin with a letter or `_`: move past any that cannot.
    let local = &iri[cut..];
    let skip = local.char_indices().find(|&(_, c)| start_char(c)).map(|(i, _)| i)?;
    let cut = cut + skip;
    (cut > 0 && cut < iri.len()).then_some(cut)
}

/// A blank node's label as an `rdf:nodeID`, which must be an NCName.
fn node_name(label: &str) -> String {
    let mut s = String::from("A");
    for c in label.chars() {
        if c.is_ascii_alphanumeric() {
            s.push(c);
        } else {
            s.push_str(&format!("_{:X}_", c as u32));
        }
    }
    s
}

fn xml_text(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '\r' => out.push_str("&#xD;"),
            c => out.push(c),
        }
    }
    out
}

fn xml_attr(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '"' => out.push_str("&quot;"),
            '\n' => out.push_str("&#xA;"),
            '\r' => out.push_str("&#xD;"),
            '\t' => out.push_str("&#x9;"),
            c => out.push(c),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Literal;

    fn t(s: &str, p: &str, o: Term) -> Triple {
        (Term::iri(s), Term::iri(p), o)
    }

    #[test]
    fn turtle_groups_and_abbreviates() {
        let triples = vec![
            t("http://ex.org/s", RDF_TYPE, Term::iri("http://ex.org/C")),
            t("http://ex.org/s", "http://ex.org/p", Term::Literal(Literal::simple("a"))),
            t("http://ex.org/s", "http://ex.org/p", Term::iri("http://ex.org/a b")),
            t("http://ex.org/t", "http://ex.org/p", Term::Literal(Literal::lang("x", "en", None))),
        ];
        let mut out = Vec::new();
        let prefixes = vec![("ex".to_owned(), "http://ex.org/".to_owned())];
        write_turtle(&mut out, &prefixes, &mut triples.into_iter().map(Ok)).unwrap();
        assert_eq!(
            String::from_utf8(out).unwrap(),
            "@prefix ex: <http://ex.org/> .\n\nex:s a ex:C ;\n    ex:p \"a\" ,\n        <http://ex.org/a\\u0020b> .\nex:t ex:p \"x\"@en .\n"
        );
    }

    #[test]
    fn prefixes_come_from_the_prologue() {
        let q = "# a query\nBASE <http://b/>\nPREFIX ex: <http://ex.org/>\nprefix : <http://d/> CONSTRUCT {} WHERE {}";
        assert_eq!(query_prefixes(q), vec![("ex".to_owned(), "http://ex.org/".to_owned()), (String::new(), "http://d/".to_owned())]);
    }

    #[test]
    fn rdfxml_splits_names() {
        assert_eq!(qname_cut("http://ex.org/ns#name"), Some(17));
        assert_eq!(qname_cut("http://ex.org/123abc"), Some(17));
        assert_eq!(qname_cut("http://ex.org/"), None);
        let xml =
            rdfxml(&[t("http://ex.org/s", "http://ex.org/p", Term::Literal(Literal::typed("1", "http://www.w3.org/2001/XMLSchema#int")))])
                .unwrap();
        let xml = String::from_utf8(xml).unwrap();
        assert!(xml.contains("<j.0:p rdf:datatype=\"http://www.w3.org/2001/XMLSchema#int\">1</j.0:p>"), "{xml}");
        assert!(rdfxml(&[t("http://ex.org/s", "http://ex.org/", Term::iri("http://o"))]).is_err());
    }
}
