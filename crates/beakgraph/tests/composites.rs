//! RDF 1.2 base directions and SPARQL-CDT composite literals, end to end
//! (TODO.md, Phase 9): a base direction is part of a literal's identity -
//! stored in `langDirs`, found and matched only with its own direction; a
//! `cdt:List` or `cdt:Map` is stored as written, two spellings of one value
//! two terms, and refused as the reference refuses it: ill-formed, or
//! holding a blank node or a relative IRI.
#![cfg(feature = "sparql")]

use std::path::PathBuf;

use beakgraph::convert::convert;
use beakgraph::dict::IdSpace;
use beakgraph::sparql::{QueryResults, QueryResultsFormat, write_results};
use beakgraph::{BeakGraph, Direction, Literal, Term};

fn scratch(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join("beakgraph-tests").join(format!("composites-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    dir.join(name)
}

fn build(name: &str, source: &str) -> beakgraph::Result<BeakGraph> {
    let src = scratch(&format!("{name}.ttl"));
    std::fs::write(&src, source).unwrap();
    let dest = scratch(&format!("{name}.h5"));
    convert(&[src.as_path()], None, &dest, None)?;
    BeakGraph::open(&dest)
}

fn csv(results: QueryResults<'_>) -> String {
    let mut out = Vec::new();
    write_results(results, QueryResultsFormat::Csv, &mut out).unwrap();
    String::from_utf8(out).unwrap()
}

#[test]
fn a_base_direction_is_part_of_the_term() {
    let bg = build(
        "directions",
        r#"<http://ex/s> <http://ex/p> "x"@en , "x"@en--ltr , "x"@en--rtl , "x"@ar--rtl .
<http://ex/t> <http://ex/p> "x"@en--ltr ."#,
    )
    .unwrap();
    let lang = |d: Option<Direction>, tag: &str| Term::Literal(Literal::lang("x", tag, d));
    for (term, n) in [
        (lang(None, "en"), 1),
        (lang(Some(Direction::Ltr), "en"), 2),
        (lang(Some(Direction::Rtl), "en"), 1),
        (lang(Some(Direction::Rtl), "ar"), 1),
    ] {
        assert_eq!(bg.count(None, None, None, Some(&term)).unwrap(), n, "{term}");
        // One id a term, and the term it extracts to.
        let id = bg.dictionary().locate(IdSpace::Object, &term).unwrap().unwrap();
        assert_eq!(bg.dictionary().term(IdSpace::Object, id).unwrap(), term);
    }
    assert_eq!(bg.count(None, None, None, Some(&lang(Some(Direction::Ltr), "ar"))).unwrap(), 0);
    // SPARQL matches a direction as it is written, and LANGDIR gives it back.
    let rows = csv(bg.query(r#"SELECT ?s WHERE { ?s <http://ex/p> "x"@en--ltr } ORDER BY ?s"#).unwrap());
    assert_eq!(rows, "s\r\nhttp://ex/s\r\nhttp://ex/t\r\n");
    let rows = csv(bg.query(r#"SELECT (COUNT(*) AS ?n) WHERE { ?s ?p ?o FILTER(LANGDIR(?o) = "rtl") }"#).unwrap());
    assert_eq!(rows, "n\r\n2\r\n");
}

#[test]
fn composites_are_stored_as_written() {
    let bg = build(
        "composites",
        r#"<http://ex/s> <http://ex/p> "[1, 2]"^^<http://w3id.org/awslabs/neptune/SPARQL-CDTs/List> ,
    "[1,2]"^^<http://w3id.org/awslabs/neptune/SPARQL-CDTs/List> ,
    "{\"k\" : <http://ex/a>}"^^<http://w3id.org/awslabs/neptune/SPARQL-CDTs/Map> ,
    "[\"<rel>\", \"_:b\", \"c\"^^<reldt>]"^^<http://w3id.org/awslabs/neptune/SPARQL-CDTs/List> ."#,
    )
    .unwrap();
    assert_eq!(bg.count(None, None, None, None).unwrap(), 4);
    let list = |lex: &str| Term::Literal(Literal::typed(lex, "http://w3id.org/awslabs/neptune/SPARQL-CDTs/List"));
    // Two spellings of one value are two terms, ordered by their text.
    let a = bg.dictionary().locate(IdSpace::Object, &list("[1, 2]")).unwrap().unwrap();
    let b = bg.dictionary().locate(IdSpace::Object, &list("[1,2]")).unwrap().unwrap();
    assert!(a < b, "' ' sorts before ','");
}

#[test]
fn composites_the_reference_refuses_are_refused() {
    let cdt = "http://w3id.org/awslabs/neptune/SPARQL-CDTs/";
    for (name, lexical, kind, why) in [
        ("blank", r#"[1, _:b]"#, "List", "blank node"),
        ("relative", r#"[1, <rel>]"#, "List", "relative IRI"),
        ("fragment", r#"[<#x>]"#, "List", "relative IRI"),
        ("map-key", r#"{<rel> : 1}"#, "Map", "relative IRI"),
        ("nested", r#"[[<rel>]]"#, "List", "relative IRI"),
        ("unclosed", r#"[1, 2"#, "List", "not a legal instance"),
        ("prefixed", r#"[ex:a]"#, "List", "not a legal instance"),
        ("list-as-map", r#"[1]"#, "Map", "not a legal instance"),
    ] {
        let lexical = lexical.replace('"', "\\\"");
        let source = format!("<http://ex/s> <http://ex/p> \"{lexical}\"^^<{cdt}{kind}> .");
        let e = build(name, &source).err().unwrap_or_else(|| panic!("{name} was stored")).to_string();
        assert!(e.contains(why), "{name}: {e}");
    }
}
