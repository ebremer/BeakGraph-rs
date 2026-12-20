//! The round trip, held directly (TODO.md, the gate of Phase 8): the dataset a
//! source states, as the build normalizes it, is the dataset our export of
//! our store of it states - blank nodes matched by canonicalization (oxrdf's),
//! not by label. Both sides are read with the parser's sentinel base, so a
//! relative IRI is compared as the relative reference it is stored as.
#![cfg(feature = "oxrdf")]

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use beakgraph::convert::convert_with;
use beakgraph::export::write_lines;
use beakgraph::ingest::Normalizer;
use beakgraph::term::Direction;
use beakgraph::{BeakGraph, Literal, Quad, Term};
use beakgraph_tests::{reading_sequences, with_sequences};
use oxrdf as ox;
use oxrdf::dataset::CanonicalizationAlgorithm;

fn testdata(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../testdata").join(name)
}

/// The quads of a document, as the build normalizes them, each once.
fn normalized(path: &Path) -> Vec<Quad> {
    let mut normalizer = Normalizer::new();
    normalizer.new_document();
    let mut seen = BTreeSet::new();
    let mut quads = Vec::new();
    beakgraph::rdf::read_file_with(path, &beakgraph::iri::sentinel_base(), &reading_sequences(), |st| {
        let quad = normalizer.quad(st.graph, st.subject, st.predicate, st.object)?;
        if seen.insert(quad.to_string()) {
            quads.push(quad);
        }
        Ok(())
    })
    .unwrap_or_else(|e| panic!("{}: {e}", path.display()));
    quads
}

/// Our terms as oxrdf's, which has no sequences: a sequence is a blank node
/// with `rdf:_1`, `rdf:_2`, ... statements beside it, a slot `urn:x-test:slot`.
#[derive(Default)]
struct ToOx {
    dataset: ox::Dataset,
    sequences: usize,
}

impl ToOx {
    fn quad(&mut self, q: &Quad) {
        let graph = if q.graph.is_default_graph() {
            ox::GraphName::DefaultGraph
        } else {
            match self.term(&q.graph, &ox::GraphName::DefaultGraph) {
                ox::Term::NamedNode(n) => n.into(),
                ox::Term::BlankNode(b) => b.into(),
                other => panic!("a graph name: {other}"),
            }
        };
        let (s, p, o) = (self.subject(&q.subject, &graph), named(&q.predicate), self.term(&q.object, &graph));
        self.dataset.insert(ox::QuadRef::new(&s, &p, &o, &graph));
    }

    fn subject(&mut self, t: &Term, graph: &ox::GraphName) -> ox::NamedOrBlankNode {
        match self.term(t, graph) {
            ox::Term::NamedNode(n) => n.into(),
            ox::Term::BlankNode(b) => b.into(),
            other => panic!("a subject: {other}"),
        }
    }

    fn term(&mut self, t: &Term, graph: &ox::GraphName) -> ox::Term {
        match t {
            Term::Iri(_) => named(t).into(),
            Term::Blank(b) => ox::BlankNode::new_unchecked(b.to_string()).into(),
            Term::Literal(l) => literal(l).into(),
            Term::Triple(tt) => {
                let subject = self.subject(&tt.subject, graph);
                ox::Triple::new(subject, named(&tt.predicate), self.term(&tt.object, graph)).into()
            }
            Term::Sequence(items) => {
                self.sequences += 1;
                let node = ox::BlankNode::new_unchecked(format!("sequence{}", self.sequences));
                for (i, item) in items.iter().enumerate() {
                    let o = match item {
                        Some(t) => self.term(t, graph),
                        None => ox::NamedNode::new_unchecked("urn:x-test:slot").into(),
                    };
                    let p = ox::NamedNode::new_unchecked(format!("http://www.w3.org/1999/02/22-rdf-syntax-ns#_{}", i + 1));
                    self.dataset.insert(ox::QuadRef::new(&node, &p, &o, graph));
                }
                node.into()
            }
            _ => unreachable!("a kind of term this test does not know"),
        }
    }
}

fn named(t: &Term) -> ox::NamedNode {
    ox::NamedNode::new_unchecked(t.as_iri().unwrap_or_else(|| panic!("an IRI: {t}")).to_owned())
}

fn literal(l: &Literal) -> ox::Literal {
    match (l.language(), l.direction()) {
        (Some(tag), Some(d)) => {
            let d = if d == Direction::Ltr { ox::BaseDirection::Ltr } else { ox::BaseDirection::Rtl };
            ox::Literal::new_directional_language_tagged_literal_unchecked(l.lexical(), tag, d)
        }
        (Some(tag), None) => ox::Literal::new_language_tagged_literal_unchecked(l.lexical(), tag),
        _ => ox::Literal::new_typed_literal(l.lexical(), ox::NamedNode::new_unchecked(l.datatype())),
    }
}

fn canonical(quads: &[Quad]) -> ox::Dataset {
    let mut to = ToOx::default();
    for q in quads {
        to.quad(q);
    }
    to.dataset.canonicalize(CanonicalizationAlgorithm::Unstable);
    to.dataset
}

#[test]
fn every_fixture_comes_back_as_its_source_states_it() {
    let work = std::env::temp_dir().join("beakgraph-tests").join(format!("round-trip-{}", std::process::id()));
    std::fs::create_dir_all(&work).unwrap();
    let sources = [
        "appendix_a/appendixA.trig",
        "rich/rich.trig",
        "gen/gen.src.nq.gz",
        "stress/stress.nt.gz",
        "stress/stress_tz.nt.gz",
        "export/src/triples.ttl",
        "export/src/quads.trig",
        "export/src/named.trig",
        "sparql/src.trig",
        "void/void.trig",
        "spatial/geo.trig",
    ];
    for source in sources {
        let source = testdata(source);
        let name = source.file_name().unwrap().to_string_lossy().replace('.', "-");
        let store = work.join(format!("{name}.h5"));
        convert_with(&[source.as_path()], None, &store, None, &with_sequences()).unwrap_or_else(|e| panic!("{}: {e}", source.display()));
        // Our export of our store, against the sentinel base, read back as the source was.
        let exported = work.join(format!("{name}.nq"));
        let bg = BeakGraph::open(&store).unwrap();
        let mut out = Vec::new();
        write_lines(&bg, &mut out, true, Some(&beakgraph::iri::sentinel_base())).unwrap();
        std::fs::write(&exported, out).unwrap();
        let (stated, back) = (normalized(&source), normalized(&exported));
        assert_eq!(stated.len(), back.len(), "{}: as many quads", source.display());
        assert!(canonical(&stated) == canonical(&back), "{}: the same dataset", source.display());
    }
}

#[test]
fn the_comparison_matches_blank_nodes_and_nothing_else() {
    let quad = |s: &str, o: Term| Quad {
        graph: Term::iri(beakgraph::term::DEFAULT_GRAPH),
        subject: Term::blank(s),
        predicate: Term::iri("http://ex/p"),
        object: o,
    };
    let sequence = |b: &str| Term::Sequence(vec![Some(Term::blank(b)), None, Some(Term::Literal(Literal::simple("x")))]);
    let one = [quad("a", Term::blank("b")), quad("b", sequence("a"))];
    let renamed = [quad("y", sequence("x")), quad("x", Term::blank("y"))];
    let changed = [quad("a", Term::blank("b")), quad("b", Term::Sequence(vec![Some(Term::blank("a")), None, None]))];
    let crossed = [quad("a", Term::blank("b")), quad("b", sequence("b"))];
    assert!(canonical(&one) == canonical(&renamed), "blank nodes renamed, in a sequence too");
    assert!(canonical(&one) != canonical(&changed), "an element changed");
    assert!(canonical(&one) != canonical(&crossed), "a blank node in a sequence another one");
}
