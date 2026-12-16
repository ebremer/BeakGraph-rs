//! Stores written by libhdf5, not Falcon (`testdata/libhdf5`, made by its
//! `make.py` with h5py from the reference's stores): its oldest layout -
//! superblock 0, object headers 1, symbol-table groups - and its newest -
//! superblock 3, object headers 2, link messages and dense link storage - and
//! attributes of every integer width and both byte orders, and strings. The
//! store each holds is the reference's, so it reads as the reference's does.

use std::path::{Path, PathBuf};

use beakgraph::BeakGraph;
use beakgraph::container::{Attr, Store};
use beakgraph::export::write_lines;
use beakgraph::verify::verify;

fn testdata(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../testdata").join(name)
}

fn nquads(store: &Path) -> String {
    let bg = BeakGraph::open(store).unwrap_or_else(|e| panic!("{}: {e}", store.display()));
    let mut out = Vec::new();
    // Both fixtures hold document-relative IRIs: resolved against where they would be served.
    write_lines(&bg, &mut out, true, Some("http://example.org/base/doc")).unwrap();
    String::from_utf8(out).unwrap()
}

#[test]
fn libhdf5_s_layouts_hold_the_reference_s_store() {
    for (stem, original) in [("appendixA", "appendix_a/appendixA.h5"), ("rich", "rich/rich.h5")] {
        let want = nquads(&testdata(original));
        for variant in ["earliest", "latest", "odd"] {
            let store = testdata(&format!("libhdf5/{stem}-{variant}.h5"));
            assert_eq!(nquads(&store), want, "{}", store.display());
            let verdict = verify(&store, true);
            assert!(verdict.ok(), "{}: {:?}", store.display(), verdict.problems);
        }
    }
}

#[test]
fn attributes_of_any_width_and_strings_are_read() {
    let store = Store::open(&testdata("libhdf5/rich-odd.h5")).unwrap();
    let attrs = store.store_group().unwrap().attrs();
    // A one-byte unsigned version and a big-endian two-byte count.
    assert!(matches!(attrs.get("formatVersion"), Some(Attr::Int(7))), "{attrs:?}");
    assert!(matches!(attrs.get("numQuads"), Some(Attr::Int(n)) if *n > 0), "{attrs:?}");
    assert!(matches!(attrs.get("note"), Some(Attr::Str(s)) if s == "written by libhdf5"), "{attrs:?}");
    assert!(matches!(attrs.get("vnote"), Some(Attr::Str(s)) if s == "a variable-length string"), "{attrs:?}");
}
