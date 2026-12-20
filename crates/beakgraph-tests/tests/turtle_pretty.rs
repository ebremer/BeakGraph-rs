//! Graphs written as Jena's pretty Turtle writer writes them: each
//! `testdata/turtle-pretty/NN.nt` (its prefixes in `# prefix p: <iri>` lines)
//! against `NN.ttl`, the text of `RDFDataMgr.write(out, model, RDFFormat.TURTLE_PRETTY)`
//! for a default model the file's triples were put in, in order, their blank
//! node labels as given (see that directory's README).

use beakgraph::Term;
use beakgraph::rdf::Syntax;
use std::path::{Path, PathBuf};

fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../testdata/turtle-pretty")
}

#[test]
fn turtle_is_written_as_jenas_pretty_writer_writes_it() {
    let mut names: Vec<PathBuf> =
        std::fs::read_dir(root()).unwrap().map(|e| e.unwrap().path()).filter(|p| p.extension().is_some_and(|e| e == "nt")).collect();
    names.sort();
    assert!(names.len() >= 8, "the probes are there");
    let mut failed = Vec::new();
    for nt in &names {
        let text = std::fs::read_to_string(nt).unwrap();
        let prefixes: Vec<(String, String)> = text
            .lines()
            .filter_map(|l| l.strip_prefix("# prefix "))
            .map(|rest| {
                let (name, iri) = rest.split_once(": <").unwrap();
                (name.to_owned(), iri.trim_end_matches('>').to_owned())
            })
            .collect();
        let mut triples: Vec<(Term, Term, Term)> = Vec::new();
        beakgraph::rdf::read_bytes(Syntax::NTriples, text.as_bytes(), "http://ex.org/", nt, &beakgraph_tests::reading_sequences(), |st| {
            triples.push((st.subject, st.predicate, st.object));
            Ok(())
        })
        .unwrap();
        let mut out = Vec::new();
        beakgraph::export::write_turtle_pretty(&mut out, &prefixes, &triples).unwrap();
        let expected = std::fs::read_to_string(nt.with_extension("ttl")).unwrap().replace("\r\n", "\n");
        let ours = String::from_utf8(out).unwrap();
        if ours != expected {
            failed.push(format!("{}:\n--- reference\n{expected}--- ours\n{ours}", nt.display()));
        }
    }
    assert!(failed.is_empty(), "{} of {} differ:\n{}", failed.len(), names.len(), failed.join("\n"));
}
