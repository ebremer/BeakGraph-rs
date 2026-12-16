//! Milestone "we read theirs": the N-Quads this reader writes from a store
//! the reference built are the bytes of the reference's own `-export NQ` of
//! it - the same statements, the same spelling of every term, the same order -
//! from each of the three containers.

use std::io::Read;
use std::path::PathBuf;

use beakgraph::BeakGraph;
use beakgraph::container::Container;
use beakgraph::export::write_lines;

fn testdata(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../testdata").join(name)
}

fn expected(name: &str) -> String {
    let path = testdata(name);
    let bytes = std::fs::read(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
    if name.ends_with(".gz") {
        let mut text = String::new();
        flate2::read::GzDecoder::new(&bytes[..]).read_to_string(&mut text).unwrap();
        text
    } else {
        String::from_utf8(bytes).unwrap()
    }
}

fn exported(store: &str, base: Option<&str>) -> (BeakGraph, String) {
    let bg = BeakGraph::open(testdata(store)).unwrap_or_else(|e| panic!("{store}: {e}"));
    let mut out = Vec::new();
    write_lines(&bg, &mut out, true, base).unwrap_or_else(|e| panic!("{store}: {e}"));
    (bg, String::from_utf8(out).unwrap())
}

/// Compares line by line first, so that a difference is shown as one statement.
fn assert_same(ours: &str, theirs: &str, what: &str) {
    for (n, (a, b)) in ours.lines().zip(theirs.lines()).enumerate() {
        assert_eq!(a, b, "{what}: line {}", n + 1);
    }
    assert_eq!(ours.lines().count(), theirs.lines().count(), "{what}: line count");
    assert_eq!(ours, theirs, "{what}");
}

#[test]
fn appendix_a() {
    let theirs = expected("appendix_a/appendixA.nq");
    for (store, container) in [
        ("appendix_a/appendixA.h5", Container::Hdf5),
        ("appendix_a/appendixA.zarr", Container::Zarr),
        ("appendix_a/appendixA.zarr.zip", Container::ZarrZip),
    ] {
        let (bg, ours) = exported(store, Some("http://example.org/base/doc"));
        assert_eq!(bg.container(), container);
        assert_eq!(bg.format_version(), 7);
        assert_eq!(bg.num_quads(), 24);
        assert_same(&ours, &theirs, store);
        // SPEC Appendix A: 10 entities, 10 predicates, 18 literals; graphs 1, 3, 5.
        let d = bg.dictionary();
        assert_eq!((d.num_entities(), d.num_predicates(), d.num_literals()), (10, 10, 18));
        assert_eq!(bg.graph_ids().map(Result::unwrap).collect::<Vec<_>>(), [1, 3, 5]);
        assert_eq!(bg.subject_ids().map(Result::unwrap).collect::<Vec<_>>(), [2, 4, 7, 8, 9]);
        assert_eq!(bg.object_ids().map(Result::unwrap).count(), 21);
        assert_eq!(bg.all_quad_ids().map(Result::unwrap).count(), 23);
    }
}

#[test]
fn appendix_a_needs_a_base_for_its_relative_iris() {
    let bg = BeakGraph::open(testdata("appendix_a/appendixA.h5")).unwrap();
    let e = write_lines(&bg, Vec::new(), true, None).unwrap_err().to_string();
    assert!(e.contains("-base"), "{e}");
}

#[test]
fn rich_fixture() {
    // Value-typed numbers and their Java spellings, triple terms, sequences,
    // base directions, compressed fragments, relative IRIs.
    let theirs = expected("rich/rich.nq");
    for store in ["rich/rich.h5", "rich/rich.zarr", "rich/rich.zarr.zip"] {
        let (_, ours) = exported(store, Some("http://example.org/base/dir/doc.trig"));
        assert_same(&ours, &theirs, store);
    }
}

#[test]
fn generated() {
    // 40,000 quads in 12 graphs: several blocks in every id sequence, several
    // superblocks in every bitmap, FCD blocks by the hundred.
    let theirs = expected("gen/gen.nq.gz");
    for store in ["gen/gen.h5", "gen/gen.zarr"] {
        let (bg, ours) = exported(store, None);
        assert_same(&ours, &theirs, store);
        assert_eq!(bg.all_quad_ids().map(Result::unwrap).count(), 40_000);
    }
}
