//! RDF-array sequences on their ids (SPEC §7.6b, §7.6d): a concrete sequence
//! located by its elements' ids, the sequences that begin with a prefix, and
//! the element index (`-seqindex`), each held to what a scan of every
//! sequence's terms gives.

use std::path::{Path, PathBuf};

use beakgraph::convert::convert_with;
use beakgraph::dict::IdSpace;
use beakgraph::verify::verify;
use beakgraph::{BeakGraph, Term};
use beakgraph_tests::with_sequences;

fn testdata(path: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../testdata").join(path)
}

fn scratch(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join("beakgraph-tests").join(format!("sequences-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    dir.join(name)
}

/// Sources holding sequences: the rich fixture, and every rdf-array suite
/// document the reference stores.
fn sources() -> Vec<PathBuf> {
    let mut sources = vec![testdata("rich/rich.trig")];
    for dir in ["suites/array-turtle", "suites/array-trig", "suites/array-nt", "suites/array-nq"] {
        let mut files: Vec<PathBuf> = std::fs::read_dir(testdata(dir))
            .unwrap()
            .map(|e| e.unwrap().path())
            .filter(|p| p.extension().is_some_and(|e| e != "txt") && !p.file_name().unwrap().to_string_lossy().starts_with("manifest"))
            .collect();
        files.sort();
        sources.extend(files);
    }
    sources
}

/// A store built here from `source`, with the element index or without, in a
/// file of the `test`'s own: they run at once. `None` when the source is one
/// the reference refuses.
fn build(test: &str, source: &Path, index: bool, n: usize) -> Option<BeakGraph> {
    let dest = scratch(&format!("{test}-{n}-{index}.h5"));
    convert_with(&[source], None, &dest, None, &{
        let mut o = with_sequences();
        o.sequence_index = index;
        o
    })
    .ok()?;
    Some(BeakGraph::open(&dest).unwrap())
}

#[test]
fn a_sequence_is_found_by_its_elements_ids() {
    let mut checked = 0;
    for (n, source) in sources().iter().enumerate() {
        let Some(bg) = build("found", source, false, n) else { continue };
        let d = bg.dictionary();
        let first = d.first_sequence_id();
        let all: Vec<(u64, Vec<u64>, Term)> =
            (first..=d.num_objects()).map(|id| (id, d.sequence_ids(id).unwrap().unwrap(), d.object(id).unwrap())).collect();
        for (id, ids, term) in &all {
            let Term::Sequence(elements) = term else { panic!("{}: object {id} is in the suffix and no sequence", source.display()) };
            assert_eq!(elements.len(), ids.len());
            assert_eq!(d.locate(IdSpace::Object, term).unwrap(), Some(*id), "{}: {term}", source.display());
            assert_eq!(d.locate_sequence_ids(ids).unwrap(), Some(*id));
            // A sequence one element longer, or with a slot added, is no stored one unless it is stored.
            for extra in [vec![None], vec![Some(Term::iri("http://example.org/not-in-the-store"))]] {
                let longer = Term::Sequence(elements.iter().cloned().chain(extra).collect());
                let stored = all.iter().find(|(_, _, t)| *t == longer).map(|(i, _, _)| *i);
                assert_eq!(d.locate(IdSpace::Object, &longer).unwrap(), stored, "{}: {longer}", source.display());
            }
            // One element shorter: found only if it is stored too, never as the longer one.
            if let Some((_, init)) = elements.split_last() {
                let shorter = Term::Sequence(init.to_vec());
                let stored = all.iter().find(|(_, _, t)| *t == shorter).map(|(i, _, _)| *i);
                assert_eq!(d.locate(IdSpace::Object, &shorter).unwrap(), stored, "{}: {shorter}", source.display());
            }
            // The sequences that begin with each prefix of this one's ids.
            for cut in 0..=ids.len() {
                let prefix = &ids[..cut];
                let expected: Vec<u64> = all.iter().filter(|(_, i, _)| i.starts_with(prefix)).map(|(i, _, _)| *i).collect();
                let range = d.sequences_with_prefix(prefix).unwrap();
                assert_eq!(range.collect::<Vec<_>>(), expected, "{}: prefix {prefix:?}", source.display());
            }
            checked += 1;
        }
    }
    assert!(checked > 40, "only {checked} sequences were checked");
}

#[test]
fn the_element_index_is_the_transpose_of_the_sequences() {
    let mut indexed = 0;
    for (n, source) in sources().iter().enumerate() {
        let Some(with) = build("transpose", source, true, n) else { continue };
        let without = build("transpose", source, false, n).unwrap();
        let d = with.dictionary();
        assert!(!without.dictionary().has_sequence_index());
        let all: Vec<Vec<u64>> = (d.first_sequence_id()..=d.num_objects()).map(|id| d.sequence_ids(id).unwrap().unwrap()).collect();
        let any_element = all.iter().any(|ids| !ids.is_empty());
        // No index without an element to index: no sequence, or only ().
        assert_eq!(d.has_sequence_index(), any_element, "{}", source.display());
        if !any_element {
            continue;
        }
        let mut elements: Vec<u64> = all.iter().flatten().copied().collect();
        elements.sort_unstable();
        elements.dedup();
        for e in elements.iter().copied().chain([d.num_objects() + 1]) {
            let expected: Vec<u64> = all.iter().enumerate().filter(|(_, ids)| ids.contains(&e)).map(|(k, _)| k as u64).collect();
            assert_eq!(d.sequences_holding(e).unwrap(), Some(expected), "{}: element {e}", source.display());
        }
        // The same dataset as without the index.
        let quads = |bg: &BeakGraph| bg.quads_matching(None, None, None, None).unwrap().collect::<beakgraph::Result<Vec<_>>>().unwrap();
        assert_eq!(quads(&with), quads(&without));
        let verdict = verify(&scratch(&format!("transpose-{n}-true.h5")), true);
        assert!(verdict.ok(), "{}: {:?}", source.display(), verdict.problems);
        indexed += 1;
    }
    assert!(indexed > 20, "only {indexed} stores were indexed");
}

#[test]
fn the_element_index_by_hand() {
    // Sequences (1 2 1) (2) () (1 undef): ordinals 0..4, elements by id; a slot is 0.
    let starts = [0, 3, 4, 4, 6];
    let elements = [7, 8, 7, 8, 7, 0];
    let [ids, first, ordinals] = beakgraph::writer::sequence_index(&starts, &elements);
    assert_eq!(ids, [0, 7, 8]);
    assert_eq!(first, [0, 1, 3, 5]);
    assert_eq!(ordinals, [3, 0, 3, 0, 1]);
}
