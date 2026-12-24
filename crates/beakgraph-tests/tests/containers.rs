//! The three containers hold the same store (SPEC §3, §3a): the tree read
//! from the reference's HDF5 file equals the one read from its Zarr directory
//! and from its Zarr archive, group for group, byte for byte.

use std::path::{Path, PathBuf};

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

fn copy(from: &Path, to: &Path) {
    std::fs::create_dir_all(to).unwrap();
    for entry in std::fs::read_dir(from).unwrap() {
        let entry = entry.unwrap();
        let target = to.join(entry.file_name());
        if entry.file_type().unwrap().is_dir() {
            copy(&entry.path(), &target);
        } else {
            std::fs::copy(entry.path(), target).unwrap();
        }
    }
}

/// The store in `store` with its array `key` said to be of `len` bytes in
/// chunks of `chunk`: in its own metadata, and in the root's copy of it.
fn declare(store: &Path, key: &str, len: u64, chunk: u64) {
    let edit = |file: PathBuf, at: &dyn Fn(&mut serde_json::Value) -> &mut serde_json::Value| {
        let mut json: serde_json::Value = serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
        at(&mut json)["shape"] = serde_json::json!([len]);
        at(&mut json)["chunk_grid"]["configuration"]["chunk_shape"] = serde_json::json!([chunk]);
        std::fs::write(&file, serde_json::to_vec(&json).unwrap()).unwrap();
    };
    edit(store.join(key).join("zarr.json"), &|j| j);
    edit(store.join("zarr.json"), &|j| &mut j["consolidated_metadata"]["metadata"][key]);
}

/// What the metadata of a Zarr array says of its size is believed as far as
/// its chunks are there: one said to be of any length is an error, soon, and
/// one with its zeros left out is read (SPEC §3a, items 3 and 4).
#[test]
fn a_zarr_array_is_no_longer_than_its_store_can_have_it() {
    let dir = std::env::temp_dir().join("beakgraph-tests").join(format!("zarr-lengths-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let store = dir.join("rich.zarr");
    copy(&fixture("rich/rich.zarr"), &store);
    let key = ".BG/GSPO/So";
    let chunks = store.join(key).join("c");
    let bytes = std::fs::read(chunks.join("0")).unwrap();
    let len = bytes.len() as u64;
    let read = || {
        let store = Store::open(&store).map_err(|e| e.to_string())?;
        let array = store.store_group().unwrap().group("GSPO").unwrap().array("So").unwrap();
        array.data().map(|d| d.to_vec()).map_err(|e| e.to_string())
    };
    // In chunks of 4 bytes, one of them zeros and not stored: the reader has them all.
    let mut cut = bytes.clone();
    cut[4..8].fill(0);
    cut.resize(bytes.len().next_multiple_of(4), 0);
    for (i, chunk) in cut.chunks(4).enumerate().filter(|(i, _)| *i != 1) {
        std::fs::write(chunks.join(i.to_string()), chunk).unwrap();
    }
    let _ = std::fs::remove_file(chunks.join("1"));
    declare(&store, key, len, 4);
    assert_eq!(read().unwrap(), &cut[..bytes.len()]);
    // The last chunk not stored, and longer than what the array has of it.
    std::fs::write(chunks.join("0"), &bytes[..4]).unwrap();
    declare(&store, key, 5, 4);
    assert_eq!(read().unwrap(), [&bytes[..4], &[0]].concat());

    // Lengths no store has, in chunks that are not there.
    let most = u64::MAX;
    for (len, chunk, why) in [
        (1 << 62, 1, "chunks"),
        (most, 1, "chunks"),
        (1 << 40, 4, "most of which are not stored"),
        (1 << 62, 1 << 62, "holds 4 bytes where the array declares chunks of"),
        (most, 1 << 63, "holds 4 bytes where the array declares chunks of"),
    ] {
        declare(&store, key, len, chunk);
        let e = read().unwrap_err();
        assert!(e.contains(why), "{len} in chunks of {chunk}: {e}");
    }
    std::fs::remove_dir_all(&chunks).unwrap();
    for (len, chunk, why) in [
        (1 << 62, 1 << 62, "is not stored, and its"),
        (most, 1 << 63, "is not stored, and its"),
        (100 << 30, 1 << 30, "are not stored, more than the"),
    ] {
        declare(&store, key, len, chunk);
        let e = read().unwrap_err();
        assert!(e.contains(why), "{len} in chunks of {chunk}: {e}");
    }
    declare(&store, key, len, 1 << 62);
    assert_eq!(read().unwrap(), vec![0; bytes.len()]);
    std::fs::remove_dir_all(&dir).unwrap();
}
