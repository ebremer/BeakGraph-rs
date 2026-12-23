//! The container writers (SPEC §3, §3a): a store copied dataset by dataset
//! from one container to another is the same store, and the Zarr tree and the
//! ZIP archive written here are the reference's, byte for byte.
//!
//! With `BEAKGRAPH_REF_JAR` set to the reference's jar (and `java` on the
//! path), the reference itself verifies and exports what was written here.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Command;

use beakgraph::BeakGraph;
use beakgraph::container::{Container, Store, copy_store};
use beakgraph::export::write_lines;

fn testdata(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../testdata").join(name)
}

/// A directory for one test's output, emptied first.
fn scratch(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join("beakgraph-tests").join(format!("{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// Every file below `root`, by its path relative to it.
fn files(root: &Path) -> BTreeMap<String, Vec<u8>> {
    fn walk(dir: &Path, root: &Path, out: &mut BTreeMap<String, Vec<u8>>) {
        for entry in std::fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                walk(&path, root, out);
            } else {
                let key = path.strip_prefix(root).unwrap().to_string_lossy().replace('\\', "/");
                out.insert(key, std::fs::read(&path).unwrap());
            }
        }
    }
    let mut out = BTreeMap::new();
    walk(root, root, &mut out);
    out
}

fn nquads(store: &Path, base: Option<&str>) -> String {
    let bg = BeakGraph::open(store).unwrap_or_else(|e| panic!("{}: {e}", store.display()));
    let mut out = Vec::new();
    write_lines(&bg, &mut out, true, base).unwrap();
    String::from_utf8(out).unwrap()
}

/// Runs the reference jar when `BEAKGRAPH_REF_JAR` names it; `None` when it is not set.
fn reference(args: &[&str], dir: &Path) -> Option<String> {
    let jar = std::env::var_os("BEAKGRAPH_REF_JAR")?;
    let output = Command::new("java").arg("-jar").arg(jar).args(args).current_dir(dir).output().expect("java runs");
    let text = format!("{}{}", String::from_utf8_lossy(&output.stdout), String::from_utf8_lossy(&output.stderr));
    assert!(output.status.success(), "the reference failed on {args:?}:\n{text}");
    Some(text)
}

fn round(fixture: &str, stem: &str, base: Option<&str>) {
    let dir = scratch(stem);
    let h5 = testdata(&format!("{fixture}/{stem}.h5"));
    let reference_zarr = testdata(&format!("{fixture}/{stem}.zarr"));
    let expected = nquads(&h5, base);

    // HDF5 -> Zarr: the reference's tree, file for file.
    let zarr = dir.join(format!("{stem}.zarr"));
    copy_store(&Store::open(&h5).unwrap(), &zarr, None).unwrap();
    let (ours, theirs) = (files(&zarr), files(&reference_zarr));
    assert_eq!(ours.keys().collect::<Vec<_>>(), theirs.keys().collect::<Vec<_>>(), "the files of {stem}.zarr");
    for (key, bytes) in &theirs {
        if key.ends_with("zarr.json") {
            assert_eq!(String::from_utf8_lossy(&ours[key]), String::from_utf8_lossy(bytes), "{stem}.zarr/{key}");
        } else {
            assert_eq!(&ours[key], bytes, "{stem}.zarr/{key}");
        }
    }
    assert_eq!(nquads(&zarr, base), expected);

    // Zarr -> ZIP: the reference's archive, byte for byte.
    let zip = dir.join(format!("{stem}.zarr.zip"));
    copy_store(&Store::open(&zarr).unwrap(), &zip, None).unwrap();
    let reference_zip = testdata(&format!("{fixture}/{stem}.zarr.zip"));
    if reference_zip.exists() {
        assert!(std::fs::read(&zip).unwrap() == std::fs::read(&reference_zip).unwrap(), "{stem}.zarr.zip differs from the reference's");
    }
    assert_eq!(Store::open(&zip).unwrap().container(), Container::ZarrZip);
    assert_eq!(nquads(&zip, base), expected);

    // ZIP -> HDF5, and back to Zarr: nothing lost on the way.
    let back = dir.join(format!("{stem}.h5"));
    copy_store(&Store::open(&zip).unwrap(), &back, None).unwrap();
    assert_eq!(Store::open(&back).unwrap().container(), Container::Hdf5);
    assert_eq!(nquads(&back, base), expected);
    let again = dir.join("again.zarr");
    copy_store(&Store::open(&back).unwrap(), &again, None).unwrap();
    assert_eq!(files(&again), theirs, "HDF5 -> Zarr after a round through every container");

    // No build leaves anything beside its destination.
    let left: Vec<String> = std::fs::read_dir(&dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .filter(|n| n.contains(".tmp"))
        .collect();
    assert!(left.is_empty(), "left behind: {left:?}");

    // The reference reads each of the three.
    for name in [format!("{stem}.h5"), format!("{stem}.zarr"), format!("{stem}.zarr.zip")] {
        match reference(&["-verify", &name, "-deep"], &dir) {
            Some(report) => assert!(report.contains("1 OK, 0 FAILED"), "{name}:\n{report}"),
            None => eprintln!("BEAKGRAPH_REF_JAR is not set: the reference did not verify {name}"),
        }
    }
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn appendix_a() {
    round("appendix_a", "appendixA", Some("http://example.org/base/doc"));
}

#[test]
fn rich_fixture() {
    round("rich", "rich", Some("http://example.org/base/dir/doc.trig"));
}

#[test]
fn generated() {
    round("gen", "gen", None);
}

#[test]
fn a_build_that_is_dropped_leaves_the_destination_as_it_was() {
    let dir = scratch("dropped");
    for name in ["s.h5", "s.zarr", "s.zarr.zip"] {
        let dest = dir.join(name);
        copy_store(&Store::open(&testdata("appendix_a/appendixA.h5")).unwrap(), &dest, None).unwrap();
        let before = nquads(&dest, Some("http://b/"));
        {
            let mut w = beakgraph::container::StoreWriter::create(&dest).unwrap();
            w.group(".BG").unwrap();
            w.array(".BG/junk", &[1, 2, 3]).unwrap();
            // dropped without a commit
        }
        assert_eq!(nquads(&dest, Some("http://b/")), before, "{name}");
    }
    let names: Vec<String> = std::fs::read_dir(&dir).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).collect();
    assert_eq!(names.len(), 3, "{names:?}");
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn a_zarr_build_replaces_only_a_zarr_store_or_an_empty_directory() {
    let dir = scratch("refused");
    let precious = dir.join("photos.zarr");
    std::fs::create_dir_all(&precious).unwrap();
    std::fs::write(precious.join("holiday.jpg"), b"not a store").unwrap();
    let e = beakgraph::container::StoreWriter::create(&precious).err().expect("refused").to_string();
    assert!(e.contains("not a Zarr store"), "{e}");
    assert!(precious.join("holiday.jpg").exists());
    let empty = dir.join("empty.zarr");
    std::fs::create_dir_all(&empty).unwrap();
    assert!(beakgraph::container::StoreWriter::create(&empty).is_ok());
    std::fs::remove_dir_all(&dir).unwrap();
}

/// A store that is whole and cannot be moved to its destination is kept where
/// it was built, as the error says: hours of work, for want of a rename.
#[test]
fn a_finished_store_that_cannot_be_moved_is_kept() {
    let dir = scratch("kept");
    let bytes: Vec<u8> = (0..=255).collect();
    for name in ["s.h5", "s.zarr", "s.zarr.zip"] {
        let dest = dir.join(name);
        let mut w = beakgraph::container::StoreWriter::create(&dest).unwrap();
        w.group(".BG").unwrap();
        w.array(".BG/kept", &bytes).unwrap();
        // What comes to be at the destination meanwhile: a file for a directory, a directory for a file.
        if name.ends_with(".zarr") {
            std::fs::write(&dest, b"in the way").unwrap();
        } else {
            std::fs::create_dir_all(dest.join("in the way")).unwrap();
        }
        let error = w.commit().err().unwrap_or_else(|| panic!("{name} was moved over what stood in its way")).to_string();
        let tmp = dir.join(format!("{name}.tmp"));
        assert!(error.contains(&format!("it is kept as {}", tmp.display())), "{error}");
        // Whole: under a name that says what it is, it is read.
        let kept = dir.join(format!("kept-{name}"));
        std::fs::rename(&tmp, &kept).unwrap();
        let store = Store::open(&kept).unwrap_or_else(|e| panic!("{name}: {e}"));
        let array = store.store_group().unwrap().arrays().find(|(n, _)| *n == "kept").unwrap().1.data().unwrap();
        assert_eq!(&*array.bytes(0..array.len()).unwrap(), &bytes[..], "{name}");
        assert!(dest.exists());
    }
    std::fs::remove_dir_all(&dir).unwrap();
}
