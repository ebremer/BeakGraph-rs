//! `-verify -deep` finds what the reference's finds in a damaged store: here
//! the reference's own `rich.zarr`, copied and changed in one attribute - a
//! Zarr store is files, so the damage is exact.

use std::path::{Path, PathBuf};

use beakgraph::verify::verify;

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

/// `rich.zarr`, with one attribute of one array set to `value`.
fn damaged(name: &str, array: &str, attribute: &str, value: i64) -> PathBuf {
    let fixture = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../testdata/rich/rich.zarr");
    let store = std::env::temp_dir().join("beakgraph-tests").join(format!("verify-{name}-{}", std::process::id())).join("rich.zarr");
    let _ = std::fs::remove_dir_all(&store);
    copy(&fixture, &store);
    // The array's own metadata, and its copy in the root's consolidated metadata, which is what is read.
    let key = format!(".BG/dictionary/literals/{array}");
    let edit = |file: PathBuf, at: &dyn Fn(&mut serde_json::Value) -> &mut serde_json::Value| {
        let mut json: serde_json::Value = serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
        at(&mut json)["attributes"][attribute] = value.into();
        std::fs::write(&file, serde_json::to_vec(&json).unwrap()).unwrap();
    };
    edit(store.join(&key).join("zarr.json"), &|j| j);
    edit(store.join("zarr.json"), &|j| &mut j["consolidated_metadata"]["metadata"][key.as_str()]);
    store
}

#[test]
fn the_fixture_itself_passes() {
    let fixture = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../testdata/rich/rich.zarr");
    let verdict = verify(&fixture, true);
    assert!(verdict.ok(), "{:?}", verdict.problems);
}

#[test]
fn a_band_its_count_does_not_match_is_refused_at_open() {
    // Five triple terms recorded as four: the band would start a row late, past the first.
    // The reference refuses such a store when it opens it (`checkTripleTermBand`), and so does this reader.
    let verdict = verify(&damaged("band", "tripleTerms", "numEntries", 12), false);
    assert!(
        verdict.problems.iter().any(|p| p.contains("does not match the TRIPLE_TERM band of the datatypes column")),
        "{:?}",
        verdict.problems
    );
    // And slots past the elements, by the sequence suffix's check.
    let verdict = verify(&damaged("suffix", "sequenceElements", "numSlots", 99), false);
    assert!(verdict.problems.iter().any(|p| p.contains("do not match the SEQUENCE suffix")), "{:?}", verdict.problems);
}

#[test]
fn slots_the_store_does_not_hold_are_found() {
    let verdict = verify(&damaged("slots", "sequenceElements", "numSlots", 3), true);
    assert!(verdict.problems.iter().any(|p| p.contains("holds 0 slots but numSlots records 3")), "{:?}", verdict.problems);
    // Not deep: the bands and the sequences are the deep checks'.
    assert!(verify(&damaged("slots-shallow", "sequenceElements", "numSlots", 3), false).ok());
}
