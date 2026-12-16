//! The three containers hold the same store (SPEC §3, §3a): the tree read
//! from the reference's HDF5 file equals the one read from its Zarr directory
//! and from its Zarr archive, group for group, byte for byte.

use std::path::PathBuf;

use beakgraph::container::{Attr, Container, Group, Store};

fn fixture(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../testdata").join(name)
}

/// One node: its path, its attributes, and an array's bytes.
type Node = (String, Vec<(String, Attr)>, Option<Vec<u8>>);

/// Every node of a tree, flattened: (path, attributes, bytes of an array).
fn flatten(group: &Group, out: &mut Vec<Node>) {
    let attrs = |a: &beakgraph::container::Attrs| a.iter().map(|(k, v)| (k.clone(), v.clone())).collect::<Vec<_>>();
    out.push((group.path().to_owned(), attrs(group.attrs()), None));
    for (_, array) in group.arrays() {
        let bytes = array.data().unwrap_or_else(|e| panic!("{}: {e}", array.path())).to_vec();
        out.push((array.path().to_owned(), attrs(array.attrs()), Some(bytes)));
    }
    for (_, child) in group.groups() {
        flatten(child, out);
    }
}

fn tree(name: &str, container: Container) -> Vec<Node> {
    let store = Store::open(&fixture(name)).unwrap_or_else(|e| panic!("{name}: {e}"));
    assert_eq!(store.container(), container, "{name}");
    let mut out = Vec::new();
    flatten(store.store_group().unwrap(), &mut out);
    out.sort_by(|a, b| a.0.cmp(&b.0));
    out
}

#[test]
fn appendix_a_is_the_same_store_in_each_container() {
    let h5 = tree("appendix_a/appendixA.h5", Container::Hdf5);
    let zarr = tree("appendix_a/appendixA.zarr", Container::Zarr);
    let zip = tree("appendix_a/appendixA.zarr.zip", Container::ZarrZip);
    assert!(h5.len() > 60, "a store is some 60 arrays and a dozen groups; found {} nodes", h5.len());
    for (other, name) in [(&zarr, "zarr"), (&zip, "zip")] {
        assert_eq!(h5.len(), other.len(), "node count, hdf5 vs {name}");
        for (a, b) in h5.iter().zip(other.iter()) {
            assert_eq!(a.0, b.0, "paths, hdf5 vs {name}");
            assert_eq!(a.1, b.1, "attributes of {}, hdf5 vs {name}", a.0);
            assert_eq!(a.2, b.2, "bytes of {}, hdf5 vs {name}", a.0);
        }
    }
}

#[test]
fn appendix_a_has_the_layout_the_specification_lists() {
    let store = Store::open(&fixture("appendix_a/appendixA.h5")).unwrap();
    let bg = store.store_group().unwrap();
    assert_eq!(bg.int_attr("numQuads").unwrap(), 24);
    assert_eq!(bg.int_attr("formatVersion").unwrap(), 7);
    let dictionary = bg.group("dictionary").unwrap();
    for section in ["entities", "predicates", "literals"] {
        assert!(dictionary.group(section).is_some(), "{section}");
    }
    let iri = dictionary.group("entities").unwrap().group("iri").unwrap();
    assert_eq!(iri.int_attr("blockSize").unwrap(), 16);
    assert_eq!(iri.int_attr("numEntries").unwrap(), 8);
    assert_eq!(iri.int_attr("numBlocks").unwrap(), 1);
    assert_eq!(iri.int_attr("compression_threshold").unwrap(), 64);
    assert_eq!(iri.array("stringbuffer").unwrap().data().unwrap().len(), 62);
    let so = bg.group("GSPO").unwrap().array("So").unwrap();
    assert_eq!(so.int_attr("numEntries").unwrap(), 30);
    assert_eq!(so.int_attr("blockEntries").unwrap(), 1024);
    assert_eq!(so.data().unwrap().len(), 32);
    assert_eq!(bg.group("GPOS").unwrap().arrays().count(), 15);
    let e = bg.int_attr("nope").unwrap_err().to_string();
    assert!(e.contains("Missing attribute 'nope' on '/.BG'"), "{e}");
}

#[test]
fn what_is_not_a_store_is_refused_with_a_reason() {
    let dir = std::env::temp_dir().join(format!("beakgraph-test-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let junk = dir.join("junk.h5");
    std::fs::write(&junk, b"this is not an HDF5 file, and it is long enough to look for a superblock in").unwrap();
    let e = Store::open(&junk).unwrap_err().to_string();
    assert!(e.contains("not an HDF5 file"), "{e}");
    let empty = dir.join("empty.h5");
    std::fs::write(&empty, b"").unwrap();
    assert!(Store::open(&empty).is_err());
    assert!(Store::open(&dir).unwrap_err().to_string().contains("zarr.json"));
    assert!(Store::open(&dir.join("missing.h5")).is_err());
    // A truncated HDF5 file: the metadata is at the end, so it cannot be opened.
    let whole = std::fs::read(fixture("appendix_a/appendixA.h5")).unwrap();
    let cut = dir.join("cut.h5");
    std::fs::write(&cut, &whole[..whole.len() / 2]).unwrap();
    assert!(Store::open(&cut).is_err());
    std::fs::remove_dir_all(&dir).unwrap();
}
