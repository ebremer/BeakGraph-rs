//! Query results in the SPARQL formats, with RDF-array sequences.
//!
//! The writers write what `sparesults` writes - the same events through the
//! same XML writer, the bytes its JSON serializer writes (a row at a time
//! here, held to it by the tests), the same TSV - but for CSV, where every value
//! is quoted as Jena quotes it: an IRI with a comma, which `sparesults` leaves
//! two fields, an empty string, and a triple term, in one field. They add what
//! it has no term for: a sequence (SPARQL-array's results formats, the reference's
//! `RDFARRY.md` §1 item 9), `{"type": "seq", "value": [...]}` in JSON with
//! `{"type": "undef"}` for an empty slot, `<seq>` in XML with `<unbound/>`,
//! one cell in CSV, the Turtle spelling in TSV.

use std::io::Write;

use oxrdf as ox;
use oxrdf::vocab::xsd;
use quick_xml::Writer;
use quick_xml::events::{BytesDecl, BytesEnd, BytesStart, BytesText, Event};
use spareval::QuerySolutionIter;

use super::seq::{sequence_of, spelled};
use super::{QueryResultsFormat, query_error};
use crate::Result;
use crate::term::Term;

/// Writes `solutions` in `format`; returns how many there were.
pub(super) fn write_solutions(solutions: QuerySolutionIter<'_>, format: QueryResultsFormat, out: impl Write) -> Result<u64> {
    let variables: Vec<ox::Variable> = solutions.variables().to_vec();
    let mut writer = match format {
        QueryResultsFormat::Json => Solutions::Json { out, row: Vec::new(), rows: 0 },
        QueryResultsFormat::Xml => Solutions::Xml(Writer::new(out)),
        QueryResultsFormat::Csv => Solutions::Csv(out),
        // TSV, and any format sparesults may add.
        _ => Solutions::Tsv(out),
    };
    writer.start(&variables)?;
    let mut n = 0;
    for solution in solutions {
        let solution = solution.map_err(query_error)?;
        let values: Vec<(&ox::Variable, &ox::Term)> = solution.iter().collect();
        writer.solution(&variables, &values)?;
        n += 1;
    }
    writer.finish()?;
    Ok(n)
}

enum Solutions<W: Write> {
    /// The writer, a row's bytes, and how many rows are written.
    Json {
        out: W,
        row: Vec<u8>,
        rows: u64,
    },
    Xml(Writer<W>),
    Csv(W),
    Tsv(W),
}

impl<W: Write> Solutions<W> {
    fn start(&mut self, variables: &[ox::Variable]) -> Result<()> {
        match self {
            Solutions::Json { out, row, .. } => {
                json_head(row, variables);
                out.write_all(row)?;
                row.clear();
            }
            Solutions::Xml(w) => {
                w.write_event(Event::Decl(BytesDecl::new("1.0", None, None)))?;
                w.write_event(Event::Start(
                    BytesStart::new("sparql").with_attributes([("xmlns", "http://www.w3.org/2005/sparql-results#")]),
                ))?;
                w.write_event(Event::Start(BytesStart::new("head")))?;
                for v in variables {
                    w.write_event(Event::Empty(BytesStart::new("variable").with_attributes([("name", v.as_str())])))?;
                }
                w.write_event(Event::End(BytesEnd::new("head")))?;
                w.write_event(Event::Start(BytesStart::new("results")))?;
            }
            Solutions::Csv(w) => {
                let names: Vec<&str> = variables.iter().map(ox::Variable::as_str).collect();
                w.write_all(format!("{}\r\n", names.join(",")).as_bytes())?;
            }
            Solutions::Tsv(w) => {
                let names: Vec<String> = variables.iter().map(|v| format!("?{}", v.as_str())).collect();
                w.write_all(format!("{}\n", names.join("\t")).as_bytes())?;
            }
        }
        Ok(())
    }

    fn solution(&mut self, variables: &[ox::Variable], values: &[(&ox::Variable, &ox::Term)]) -> Result<()> {
        match self {
            Solutions::Json { out, row, rows } => {
                if *rows > 0 {
                    row.push(b',');
                }
                json_row(row, values);
                out.write_all(row)?;
                row.clear();
                *rows += 1;
            }
            Solutions::Xml(w) => {
                w.write_event(Event::Start(BytesStart::new("result")))?;
                for (v, t) in values {
                    w.write_event(Event::Start(BytesStart::new("binding").with_attributes([("name", v.as_str())])))?;
                    xml_term(w, t)?;
                    w.write_event(Event::End(BytesEnd::new("binding")))?;
                }
                w.write_event(Event::End(BytesEnd::new("result")))?;
            }
            Solutions::Csv(_) | Solutions::Tsv(_) => {
                let tsv = matches!(self, Solutions::Tsv(_));
                let mut line = String::new();
                for (i, v) in variables.iter().enumerate() {
                    if i > 0 {
                        line.push(if tsv { '\t' } else { ',' });
                    }
                    if let Some((_, t)) = values.iter().find(|(w, _)| *w == v) {
                        if tsv { tsv_term(&mut line, t) } else { csv_term(&mut line, t) }
                    }
                }
                line.push_str(if tsv { "\n" } else { "\r\n" });
                let (Solutions::Csv(w) | Solutions::Tsv(w)) = self else { unreachable!() };
                w.write_all(line.as_bytes())?;
            }
        }
        Ok(())
    }

    fn finish(self) -> Result<()> {
        match self {
            Solutions::Json { mut out, .. } => {
                out.write_all(JSON_TAIL)?;
                out.flush()?;
            }
            Solutions::Xml(mut w) => {
                w.write_event(Event::End(BytesEnd::new("results")))?;
                w.write_event(Event::End(BytesEnd::new("sparql")))?;
                w.into_inner().flush()?;
            }
            Solutions::Csv(mut w) | Solutions::Tsv(mut w) => w.flush()?,
        }
        Ok(())
    }
}

// -- JSON ------------------------------------------------------------------

/// JSON as `json_event_parser`'s serializer writes it - no white space, a
/// string escaped as its `write_escaped_json_string` escapes one - written a
/// row at a time into a buffer: the serializer wrote a string a character
/// at a time, each a call through the writer (a third of a 2 GB answer's time).
fn json_string(out: &mut Vec<u8>, s: &str) {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    out.push(b'"');
    let bytes = s.as_bytes();
    let mut from = 0;
    for (i, &b) in bytes.iter().enumerate() {
        let short: &[u8] = match b {
            b'\\' => b"\\\\",
            b'"' => b"\\\"",
            0x08 => b"\\b",
            0x0C => b"\\f",
            b'\n' => b"\\n",
            b'\r' => b"\\r",
            b'\t' => b"\\t",
            0..=0x1F => &[b'\\', b'u', b'0', b'0', HEX[usize::from(b >> 4)], HEX[usize::from(b & 15)]],
            _ => continue,
        };
        out.extend_from_slice(&bytes[from..i]);
        out.extend_from_slice(short);
        from = i + 1;
    }
    out.extend_from_slice(&bytes[from..]);
    out.push(b'"');
}

/// `{"type":kind,"value":value`, the object left open.
fn json_object(out: &mut Vec<u8>, kind: &str, value: &str) {
    out.extend_from_slice(b"{\"type\":");
    json_string(out, kind);
    out.extend_from_slice(b",\"value\":");
    json_string(out, value);
}

/// What a JSON answer starts with, up to its first row.
pub(super) fn json_head(out: &mut Vec<u8>, variables: &[ox::Variable]) {
    out.extend_from_slice(b"{\"head\":{\"vars\":[");
    for (i, v) in variables.iter().enumerate() {
        if i > 0 {
            out.push(b',');
        }
        json_string(out, v.as_str());
    }
    out.extend_from_slice(b"]},\"results\":{\"bindings\":[");
}

/// What a JSON answer ends with, after its last row.
pub(super) const JSON_TAIL: &[u8] = b"]}}";

/// One solution: `{"variable":term,...}`.
pub(super) fn json_row(out: &mut Vec<u8>, values: &[(&ox::Variable, &ox::Term)]) {
    out.push(b'{');
    for (i, (v, t)) in values.iter().enumerate() {
        if i > 0 {
            out.push(b',');
        }
        json_string(out, v.as_str());
        out.push(b':');
        json_term(out, t);
    }
    out.push(b'}');
}

fn json_term(out: &mut Vec<u8>, term: &ox::Term) {
    if let Some(seq) = sequence_of(term) {
        return json_stored(out, Some(&seq));
    }
    match term {
        ox::Term::NamedNode(n) => {
            json_object(out, "uri", n.as_str());
            out.push(b'}');
        }
        ox::Term::BlankNode(b) => {
            json_object(out, "bnode", b.as_str());
            out.push(b'}');
        }
        ox::Term::Literal(l) => {
            json_object(out, "literal", l.value());
            if let Some(language) = l.language() {
                out.extend_from_slice(b",\"xml:lang\":");
                json_string(out, language);
                if let Some(direction) = l.direction() {
                    out.extend_from_slice(b",\"its:dir\":");
                    json_string(out, &direction.to_string());
                }
            } else if l.datatype() != xsd::STRING {
                out.extend_from_slice(b",\"datatype\":");
                json_string(out, l.datatype().as_str());
            }
            out.push(b'}');
        }
        ox::Term::Triple(t) => {
            out.extend_from_slice(b"{\"type\":\"triple\",\"value\":{\"subject\":");
            json_term(out, &t.subject.clone().into());
            out.extend_from_slice(b",\"predicate\":");
            json_term(out, &t.predicate.clone().into());
            out.extend_from_slice(b",\"object\":");
            json_term(out, &t.object);
            out.extend_from_slice(b"}}");
        }
    }
}

/// An element of a sequence, or the sequence itself; `None` an empty slot.
fn json_stored(out: &mut Vec<u8>, term: Option<&Term>) {
    match term {
        None => out.extend_from_slice(b"{\"type\":\"undef\"}"),
        Some(Term::Sequence(elements)) => {
            out.extend_from_slice(b"{\"type\":\"seq\",\"value\":[");
            for (i, e) in elements.iter().enumerate() {
                if i > 0 {
                    out.push(b',');
                }
                json_stored(out, e.as_ref());
            }
            out.extend_from_slice(b"]}");
        }
        Some(t) => match spelled(t) {
            Ok(ox) => json_term(out, &ox),
            Err(_) => json_term(out, &ox::Literal::new_simple_literal(t.to_string()).into()),
        },
    }
}

// -- XML -------------------------------------------------------------------

fn xml_term<W: Write>(w: &mut Writer<W>, term: &ox::Term) -> std::io::Result<()> {
    if let Some(seq) = sequence_of(term) {
        return xml_stored(w, Some(&seq));
    }
    match term {
        ox::Term::NamedNode(n) => {
            w.write_event(Event::Start(BytesStart::new("uri")))?;
            w.write_event(Event::Text(BytesText::new(n.as_str())))?;
            w.write_event(Event::End(BytesEnd::new("uri")))
        }
        ox::Term::BlankNode(b) => {
            w.write_event(Event::Start(BytesStart::new("bnode")))?;
            w.write_event(Event::Text(BytesText::new(b.as_str())))?;
            w.write_event(Event::End(BytesEnd::new("bnode")))
        }
        ox::Term::Literal(l) => {
            let mut start = BytesStart::new("literal");
            if let Some(language) = l.language() {
                start.push_attribute(("xml:lang", language));
                if let Some(direction) = l.direction() {
                    let direction = direction.to_string();
                    start.push_attribute(("its:dir", direction.as_str()));
                    start.push_attribute(("xmlns:its", "http://www.w3.org/2005/11/its"));
                    start.push_attribute(("its:version", "2.0"));
                }
            } else if l.datatype() != xsd::STRING {
                start.push_attribute(("datatype", l.datatype().as_str()));
            }
            w.write_event(Event::Start(start))?;
            w.write_event(Event::Text(BytesText::from_escaped(escape_including_bound_whitespaces(l.value()))))?;
            w.write_event(Event::End(BytesEnd::new("literal")))
        }
        ox::Term::Triple(t) => {
            w.write_event(Event::Start(BytesStart::new("triple")))?;
            for (name, part) in
                [("subject", t.subject.clone().into()), ("predicate", t.predicate.clone().into()), ("object", t.object.clone())]
            {
                w.write_event(Event::Start(BytesStart::new(name)))?;
                xml_term(w, &part)?;
                w.write_event(Event::End(BytesEnd::new(name)))?;
            }
            w.write_event(Event::End(BytesEnd::new("triple")))
        }
    }
}

fn xml_stored<W: Write>(w: &mut Writer<W>, term: Option<&Term>) -> std::io::Result<()> {
    match term {
        None => w.write_event(Event::Empty(BytesStart::new("unbound"))),
        Some(Term::Sequence(elements)) => {
            w.write_event(Event::Start(BytesStart::new("seq")))?;
            for e in elements {
                xml_stored(w, e.as_ref())?;
            }
            w.write_event(Event::End(BytesEnd::new("seq")))
        }
        Some(t) => match spelled(t) {
            Ok(ox) => xml_term(w, &ox),
            Err(_) => xml_term(w, &ox::Literal::new_simple_literal(t.to_string()).into()),
        },
    }
}

/// A literal's text, its leading and trailing white space as character references so that it survives.
fn escape_including_bound_whitespaces(value: &str) -> std::borrow::Cow<'_, str> {
    let bound = |c: char| matches!(c, '\t' | '\n' | '\r' | ' ');
    let trimmed = value.trim_matches(bound);
    let escaped = quick_xml::escape::escape(trimmed);
    if trimmed.len() == value.len() {
        return escaped;
    }
    let reference = |c: char| match c {
        '\t' => "&#9;",
        '\n' => "&#10;",
        '\r' => "&#13;",
        _ => "&#32;",
    };
    let start = value.len() - value.trim_start_matches(bound).len();
    let mut out: String = value[..start].chars().map(reference).collect();
    out.push_str(&escaped);
    out.extend(value[start + trimmed.len()..].chars().map(reference));
    out.into()
}

// -- CSV and TSV -----------------------------------------------------------

fn csv_term(out: &mut String, term: &ox::Term) {
    if let Some(seq) = sequence_of(term) {
        let mut cell = String::new();
        csv_stored(&mut cell, Some(&seq));
        return csv_escaped(out, &cell);
    }
    match term {
        ox::Term::NamedNode(n) => csv_escaped(out, n.as_str()),
        ox::Term::BlankNode(b) => {
            out.push_str("_:");
            out.push_str(b.as_str());
        }
        ox::Term::Literal(l) => csv_escaped(out, l.value()),
        // Its spelling in TSV, in one field.
        ox::Term::Triple(_) => {
            let mut cell = String::new();
            tsv_term(&mut cell, term);
            csv_escaped(out, &cell);
        }
    }
}

/// A sequence in a CSV cell: IRIs bare, literals' lexical forms quoted, with
/// Turtle's escapes, a triple term as in a cell of its own.
fn csv_stored(out: &mut String, term: Option<&Term>) {
    match term {
        None => out.push_str("undef"),
        Some(Term::Sequence(elements)) => {
            out.push('(');
            for (i, e) in elements.iter().enumerate() {
                if i > 0 {
                    out.push(' ');
                }
                csv_stored(out, e.as_ref());
            }
            out.push(')');
        }
        Some(Term::Iri(i)) => out.push_str(i),
        Some(Term::Blank(b)) => {
            out.push_str("_:");
            out.push_str(b);
        }
        Some(Term::Literal(l)) => tsv_quoted(out, l.lexical()),
        Some(Term::Triple(_)) => tsv_stored(out, term),
    }
}

/// `s` as a field, as Jena's `csvSafe` makes it: quoted where it would be
/// read as more than one, and where it is empty, as an unbound variable's is.
fn csv_escaped(out: &mut String, s: &str) {
    if s.is_empty() || s.bytes().any(|c| matches!(c, b'"' | b',' | b'\n' | b'\r')) {
        out.push('"');
        out.push_str(&s.replace('"', "\"\""));
        out.push('"');
    } else {
        out.push_str(s);
    }
}

fn tsv_term(out: &mut String, term: &ox::Term) {
    if let Some(seq) = sequence_of(term) {
        return tsv_stored(out, Some(&seq));
    }
    match term {
        ox::Term::NamedNode(n) => {
            out.push('<');
            out.push_str(n.as_str());
            out.push('>');
        }
        ox::Term::BlankNode(b) => {
            out.push_str("_:");
            out.push_str(b.as_str());
        }
        ox::Term::Literal(l) => {
            let value = l.value();
            if let Some(language) = l.language() {
                tsv_quoted(out, value);
                out.push('@');
                out.push_str(language);
                if let Some(direction) = l.direction() {
                    out.push_str("--");
                    out.push_str(&direction.to_string());
                }
            } else {
                let datatype = l.datatype();
                if (datatype == xsd::BOOLEAN && matches!(value, "true" | "false"))
                    || (datatype == xsd::INTEGER && is_turtle_integer(value))
                    || (datatype == xsd::DECIMAL && is_turtle_decimal(value))
                    || (datatype == xsd::DOUBLE && is_turtle_double(value))
                {
                    out.push_str(value);
                } else if datatype == xsd::STRING {
                    tsv_quoted(out, value);
                } else {
                    tsv_quoted(out, value);
                    out.push_str("^^<");
                    out.push_str(datatype.as_str());
                    out.push('>');
                }
            }
        }
        ox::Term::Triple(t) => {
            out.push_str("<<( ");
            tsv_term(out, &t.subject.clone().into());
            out.push(' ');
            tsv_term(out, &t.predicate.clone().into());
            out.push(' ');
            tsv_term(out, &t.object);
            out.push_str(" )>>");
        }
    }
}

/// A sequence in TSV, as the reference's Turtle formatter has it
/// (`NodeFormatterBase.formatNodeSeq`): a space inside each parenthesis, none
/// in an empty one, its elements as in cells of their own.
fn tsv_stored(out: &mut String, term: Option<&Term>) {
    match term {
        None => out.push_str("undef"),
        Some(Term::Sequence(elements)) if elements.is_empty() => out.push_str("()"),
        Some(Term::Sequence(elements)) => {
            out.push_str("( ");
            for e in elements {
                tsv_stored(out, e.as_ref());
                out.push(' ');
            }
            out.push(')');
        }
        Some(t) => match spelled(t) {
            Ok(ox) => tsv_term(out, &ox),
            Err(_) => out.push_str(&t.to_string()),
        },
    }
}

fn tsv_quoted(out: &mut String, s: &str) {
    out.push('"');
    for c in s.chars() {
        match c {
            '\t' => out.push_str("\\t"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\u{c}' => out.push_str("\\f"),
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            c => out.push(c),
        }
    }
    out.push('"');
}

fn unsigned(value: &str) -> &[u8] {
    value.strip_prefix(['+', '-']).unwrap_or(value).as_bytes()
}

/// `[+-]? [0-9]+`
fn is_turtle_integer(value: &str) -> bool {
    let v = unsigned(value);
    !v.is_empty() && v.iter().all(u8::is_ascii_digit)
}

/// `[+-]? [0-9]* '.' [0-9]+`
fn is_turtle_decimal(value: &str) -> bool {
    let v = unsigned(value);
    let digits = v.iter().take_while(|c| c.is_ascii_digit()).count();
    let Some(rest) = v[digits..].strip_prefix(b".") else { return false };
    !rest.is_empty() && rest.iter().all(u8::is_ascii_digit)
}

/// `[+-]? ([0-9]+ '.' [0-9]* EXPONENT | '.' [0-9]+ EXPONENT | [0-9]+ EXPONENT)`
fn is_turtle_double(value: &str) -> bool {
    let mut v = unsigned(value);
    let before = v.iter().take_while(|c| c.is_ascii_digit()).count();
    v = &v[before..];
    let mut after = 0;
    if let Some(rest) = v.strip_prefix(b".") {
        after = rest.iter().take_while(|c| c.is_ascii_digit()).count();
        v = &rest[after..];
    }
    let Some(rest) = v.strip_prefix(b"e").or_else(|| v.strip_prefix(b"E")) else { return false };
    let rest = rest.strip_prefix(b"+").or_else(|| rest.strip_prefix(b"-")).unwrap_or(rest);
    (before > 0 || after > 0) && !rest.is_empty() && rest.iter().all(u8::is_ascii_digit)
}

#[cfg(test)]
mod tests {
    use super::*;
    use json_event_parser::{JsonEvent, WriterJsonSerializer};

    /// The answer as `json_event_parser`'s serializer writes the events
    /// `sparesults` gives it: what [`write_solutions`] must write.
    fn events_answer(variables: &[ox::Variable], rows: &[Vec<(ox::Variable, ox::Term)>]) -> Vec<u8> {
        let mut events = vec![
            JsonEvent::StartObject,
            JsonEvent::ObjectKey("head".into()),
            JsonEvent::StartObject,
            JsonEvent::ObjectKey("vars".into()),
            JsonEvent::StartArray,
        ];
        events.extend(variables.iter().map(|v| JsonEvent::String(v.as_str().to_owned().into())));
        events.extend([
            JsonEvent::EndArray,
            JsonEvent::EndObject,
            JsonEvent::ObjectKey("results".into()),
            JsonEvent::StartObject,
            JsonEvent::ObjectKey("bindings".into()),
            JsonEvent::StartArray,
        ]);
        for row in rows {
            events.push(JsonEvent::StartObject);
            for (v, t) in row {
                events.push(JsonEvent::ObjectKey(v.as_str().to_owned().into()));
                events_term(&mut events, t);
            }
            events.push(JsonEvent::EndObject);
        }
        events.extend([JsonEvent::EndArray, JsonEvent::EndObject, JsonEvent::EndObject]);
        let mut w = WriterJsonSerializer::new(Vec::new());
        for e in events {
            w.serialize_event(e).unwrap();
        }
        w.finish().unwrap()
    }

    /// The cells of the reference's endpoint, byte for byte (2026-12-23).
    #[test]
    fn a_sequence_in_tsv_is_turtle_s() {
        let xsd = |lexical: &str, local: &str| {
            let datatype = ox::NamedNode::new_unchecked(format!("http://www.w3.org/2001/XMLSchema#{local}"));
            Some(Term::from_oxrdf(&ox::Literal::new_typed_literal(lexical, datatype).into()))
        };
        let string = |s: &str| Some(Term::from_oxrdf(&ox::Literal::new_simple_literal(s).into()));
        let one = || Some(Term::Sequence(vec![xsd("1", "integer")]));
        let written = |term: &Term| {
            let mut out = String::new();
            tsv_term(&mut out, &spelled(term).unwrap());
            out
        };
        let tagged = Some(Term::from_oxrdf(&ox::Literal::new_language_tagged_literal_unchecked("a", "en").into()));
        for (elements, cell) in [
            (vec![], "()"),
            (vec![xsd("1", "integer"), None, xsd("3", "integer")], "( 1 undef 3 )"),
            (vec![xsd("1.5", "decimal"), xsd("2e0", "double"), xsd("true", "boolean")], "( 1.5 2e0 true )"),
            (vec![string("a\t\"b"), tagged, Some(Term::iri("http://e/x")), one()], r#"( "a\t\"b" "a"@en <http://e/x> ( 1 ) )"#),
            (
                vec![xsd("01", "integer"), xsd("+1.0", "decimal"), xsd("1", "double"), xsd("1", "boolean")],
                r#"( 01 +1.0 "1"^^<http://www.w3.org/2001/XMLSchema#double> "1"^^<http://www.w3.org/2001/XMLSchema#boolean> )"#,
            ),
        ] {
            assert_eq!(written(&Term::Sequence(elements)), cell);
        }
        let holding = Term::triple(Term::iri("http://e/a"), Term::iri("http://e/p"), one().unwrap());
        assert_eq!(written(&holding), "<<( <http://e/a> <http://e/p> ( 1 ) )>>");
    }

    /// The reference's cells.
    #[test]
    fn a_sequence_is_one_field_of_csv() {
        let literal = |s: &str| Term::from_oxrdf(&ox::Literal::new_simple_literal(s).into());
        let triple = Term::triple(Term::iri("http://e/a"), Term::iri("http://e/p"), Term::from_oxrdf(&ox::Literal::from(1).into()));
        let cell = |elements: Vec<Option<Term>>| {
            let mut out = String::new();
            csv_term(&mut out, &spelled(&Term::Sequence(elements)).unwrap());
            out
        };
        assert_eq!(cell(vec![Some(literal("a\t\"b")), None]), r#""(""a\t\""b"" undef)""#);
        assert_eq!(cell(vec![Some(literal("line\nbreak")), Some(literal("back\\slash"))]), r#""(""line\nbreak"" ""back\\slash"")""#);
        assert_eq!(cell(vec![Some(triple), Some(literal("a,b"))]), r#""(<<( <http://e/a> <http://e/p> 1 )>> ""a,b"")""#);
    }

    fn events_term(out: &mut Vec<JsonEvent<'static>>, term: &ox::Term) {
        if let Some(seq) = sequence_of(term) {
            return events_stored(out, Some(&seq));
        }
        let mut object = |kind: &str, value: String| {
            out.push(JsonEvent::StartObject);
            out.push(JsonEvent::ObjectKey("type".into()));
            out.push(JsonEvent::String(kind.to_owned().into()));
            out.push(JsonEvent::ObjectKey("value".into()));
            out.push(JsonEvent::String(value.into()));
        };
        match term {
            ox::Term::NamedNode(n) => {
                object("uri", n.as_str().to_owned());
                out.push(JsonEvent::EndObject);
            }
            ox::Term::BlankNode(b) => {
                object("bnode", b.as_str().to_owned());
                out.push(JsonEvent::EndObject);
            }
            ox::Term::Literal(l) => {
                object("literal", l.value().to_owned());
                if let Some(language) = l.language() {
                    out.push(JsonEvent::ObjectKey("xml:lang".into()));
                    out.push(JsonEvent::String(language.to_owned().into()));
                    if let Some(direction) = l.direction() {
                        out.push(JsonEvent::ObjectKey("its:dir".into()));
                        out.push(JsonEvent::String(direction.to_string().into()));
                    }
                } else if l.datatype() != xsd::STRING {
                    out.push(JsonEvent::ObjectKey("datatype".into()));
                    out.push(JsonEvent::String(l.datatype().as_str().to_owned().into()));
                }
                out.push(JsonEvent::EndObject);
            }
            ox::Term::Triple(t) => {
                out.push(JsonEvent::StartObject);
                out.push(JsonEvent::ObjectKey("type".into()));
                out.push(JsonEvent::String("triple".into()));
                out.push(JsonEvent::ObjectKey("value".into()));
                out.push(JsonEvent::StartObject);
                out.push(JsonEvent::ObjectKey("subject".into()));
                events_term(out, &t.subject.clone().into());
                out.push(JsonEvent::ObjectKey("predicate".into()));
                events_term(out, &t.predicate.clone().into());
                out.push(JsonEvent::ObjectKey("object".into()));
                events_term(out, &t.object);
                out.push(JsonEvent::EndObject);
                out.push(JsonEvent::EndObject);
            }
        }
    }

    /// An element of a sequence, or the sequence itself; `None` an empty slot.
    fn events_stored(out: &mut Vec<JsonEvent<'static>>, term: Option<&Term>) {
        match term {
            None => {
                out.push(JsonEvent::StartObject);
                out.push(JsonEvent::ObjectKey("type".into()));
                out.push(JsonEvent::String("undef".into()));
                out.push(JsonEvent::EndObject);
            }
            Some(Term::Sequence(elements)) => {
                out.push(JsonEvent::StartObject);
                out.push(JsonEvent::ObjectKey("type".into()));
                out.push(JsonEvent::String("seq".into()));
                out.push(JsonEvent::ObjectKey("value".into()));
                out.push(JsonEvent::StartArray);
                for e in elements {
                    events_stored(out, e.as_ref());
                }
                out.push(JsonEvent::EndArray);
                out.push(JsonEvent::EndObject);
            }
            Some(t) => match spelled(t) {
                Ok(ox) => events_term(out, &ox),
                Err(_) => events_term(out, &ox::Literal::new_simple_literal(t.to_string()).into()),
            },
        }
    }

    /// The same bytes as the serializer's, row for row: escapes of every
    /// control character, quotes and backslashes, text past ASCII, each kind
    /// of term, an empty row and an answer with no row or no variable.
    #[test]
    fn json_as_the_serializer_writes_it() {
        let v = |n: &str| ox::Variable::new_unchecked(n);
        let all: String = (0u8..0x80).map(char::from).chain("é€😀\u{2028}".chars()).collect();
        let iri = ox::NamedNode::new_unchecked("http://ex/a\"b\\c");
        let terms: Vec<ox::Term> = vec![
            iri.clone().into(),
            ox::BlankNode::new_unchecked("b0").into(),
            ox::Literal::new_simple_literal(all.clone()).into(),
            ox::Literal::new_simple_literal("").into(),
            ox::Literal::new_language_tagged_literal_unchecked("t\u{1}x", "en-us").into(),
            ox::Literal::new_typed_literal("1.5", xsd::DECIMAL).into(),
            ox::Literal::new_typed_literal("x", ox::NamedNode::new_unchecked("http://ex/t\"")).into(),
            ox::Triple::new(iri.clone(), iri.clone(), ox::Literal::new_simple_literal("o\n")).into(),
        ];
        let vars = vec![v("a"), v("b\u{7f}"), v("c")];
        let rows: Vec<Vec<(ox::Variable, ox::Term)>> = vec![
            terms.iter().take(3).zip(&vars).map(|(t, v)| (v.clone(), t.clone())).collect(),
            vec![],
            terms.iter().skip(3).map(|t| (v("a"), t.clone())).collect(),
            vec![(v("c"), terms[2].clone()), (v("a"), terms[7].clone())],
        ];
        for (variables, rows) in [(&vars[..], &rows[..]), (&vars[..], &[][..]), (&[][..], &rows[1..2])] {
            let mut ours = Solutions::Json { out: Vec::new(), row: Vec::new(), rows: 0 };
            ours.start(variables).unwrap();
            for row in rows {
                let values: Vec<(&ox::Variable, &ox::Term)> = row.iter().map(|(v, t)| (v, t)).collect();
                ours.solution(variables, &values).unwrap();
            }
            let Solutions::Json { mut out, .. } = ours else { unreachable!() };
            out.extend_from_slice(b"]}}");
            assert_eq!(String::from_utf8(out).unwrap(), String::from_utf8(events_answer(variables, rows)).unwrap());
        }
    }

    #[test]
    fn turtle_number_forms() {
        assert!(is_turtle_integer("-12") && !is_turtle_integer("1.0") && !is_turtle_integer(""));
        assert!(is_turtle_decimal("1.5") && is_turtle_decimal(".5") && !is_turtle_decimal("1.") && !is_turtle_decimal("1"));
        assert!(
            is_turtle_double("1e5")
                && is_turtle_double("1.0E-3")
                && is_turtle_double(".5e1")
                && !is_turtle_double("1.5")
                && !is_turtle_double("e5")
        );
    }

    #[test]
    fn bound_white_space_is_kept() {
        assert_eq!(escape_including_bound_whitespaces(" a<b\n"), "&#32;a&lt;b&#10;");
        assert_eq!(escape_including_bound_whitespaces("a b"), "a b");
    }
}
