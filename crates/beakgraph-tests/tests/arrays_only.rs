//! Format v8 (`-arrays-only`, SPEC §7.6e) against the reference: a store
//! built here that holds its numeric sequences only in `/.BG/arrays` is the
//! store the reference built from the same source with the same flags -
//! `testdata/arrays-only`, its Zarr trees file for file - but for the zstd
//! frames of its string dictionaries and, compressed, of its arrays' shards,
//! which hold the same values. Both stores export the reference's N-Quads.
//!
//! The engine that sorts on disk writes the same stores.
//!
//! With `BEAKGRAPH_REF_JAR` set, the reference also verifies each store
//! written here (`-verify -deep`), in each container, and exports it.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Command;

use beakgraph::BeakGraph;
use beakgraph::arrays::ArrayOptions;
use beakgraph::container::{Array, Group, Store};
use beakgraph::convert::{BuildOptions, convert_with};
use beakgraph::export::write_lines;
use beakgraph::writer::DiskOptions;
use beakgraph_tests::with_sequences;

const BASE: &str = "http://example.org/base/";

fn testdata(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../testdata").join(name)
}

fn scratch(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join("beakgraph-tests").join(format!("arrays-only-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// A fixture: the reference's store, its source and how it was built
/// (`-arrays -arrays-only -arrays-min-rows 3 -seqindex`, and these).
struct Case {
    store: &'static str,
    source: &'static str,
    min_leaves: u64,
    compress: bool,
    /// The reference's N-Quads export of its store.
    export: &'static str,
}

const CASES: [Case; 4] = [
    Case { store: "sequences", source: "arrays/sequences.ttl", min_leaves: 2, compress: false, export: "sequences.nq" },
    Case { store: "records", source: "arrays/records.ttl", min_leaves: 2, compress: false, export: "records.nq" },
    // Triple terms, base directions, relative IRIs, compressed string fragments.
    Case { store: "rich", source: "rich/rich.trig", min_leaves: 2, compress: false, export: "rich.nq" },
    Case { store: "sequences-compressed", source: "arrays/sequences.ttl", min_leaves: 3, compress: true, export: "sequences.nq" },
];

impl Case {
    fn options(&self) -> BuildOptions {
        let arrays = {
            let mut o = ArrayOptions::default();
            o.min_rows = 3;
            o.min_leaves = self.min_leaves;
            o.compress = self.compress;
            o.only = true;
            o
        };
        {
            let mut o = with_sequences();
            o.arrays = Some(arrays);
            o.sequence_index = true;
            o
        }
    }

    fn reference_store(&self) -> PathBuf {
        testdata(&format!("arrays-only/{}.zarr", self.store))
    }

    fn reference_export(&self) -> String {
        std::fs::read_to_string(testdata(&format!("arrays-only/{}", self.export))).unwrap()
    }
}

fn files(root: &Path) -> BTreeMap<String, Vec<u8>> {
    fn walk(dir: &Path, root: &Path, out: &mut BTreeMap<String, Vec<u8>>) {
        for entry in std::fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                walk(&path, root, out);
            } else {
                out.insert(path.strip_prefix(root).unwrap().to_string_lossy().replace('\\', "/"), std::fs::read(&path).unwrap());
            }
        }
    }
    let mut out = BTreeMap::new();
    walk(root, root, &mut out);
    out
}

fn nquads(store: &Path) -> String {
    let bg = BeakGraph::open(store).unwrap_or_else(|e| panic!("{}: {e}", store.display()));
    let mut out = Vec::new();
    write_lines(&bg, &mut out, true, Some(BASE)).unwrap();
    String::from_utf8(out).unwrap()
}

fn walk<'a>(group: &'a Group, arrays: &mut BTreeMap<String, &'a Array>, groups: &mut BTreeMap<String, &'a Group>) {
    groups.insert(group.path().to_owned(), group);
    for (_, a) in group.arrays() {
        arrays.insert(a.path().to_owned(), a);
    }
    for (_, g) in group.groups() {
        walk(g, arrays, groups);
    }
}

/// Holds the store at `ours` to the reference's at `theirs`: the same groups,
/// datasets and attributes; the same bytes, but for the zstd frames of a
/// string dictionary's compressed fragments (and the offsets into them),
/// compared by what they decode to by the exports, and the arrays of
/// `/.BG/arrays`, compared by value (raw, the Zarr tree's comparison file
/// for file holds their bytes too).
fn same_store(what: &str, ours: &Path, theirs: &Path) {
    let (a, b) = (Store::open(ours).unwrap(), Store::open(theirs).unwrap());
    let (mut ours_arrays, mut ours_groups) = (BTreeMap::new(), BTreeMap::new());
    let (mut their_arrays, mut their_groups) = (BTreeMap::new(), BTreeMap::new());
    walk(a.store_group().unwrap(), &mut ours_arrays, &mut ours_groups);
    walk(b.store_group().unwrap(), &mut their_arrays, &mut their_groups);
    assert_eq!(ours_groups.keys().collect::<Vec<_>>(), their_groups.keys().collect::<Vec<_>>(), "{what}: groups");
    assert_eq!(ours_arrays.keys().collect::<Vec<_>>(), their_arrays.keys().collect::<Vec<_>>(), "{what}: datasets");
    for (path, g) in &their_groups {
        assert_eq!(ours_groups[path].attrs(), g.attrs(), "{what}: attributes of group {path}");
    }
    let compressed: Vec<String> = their_arrays
        .iter()
        .filter(|(path, a)| path.ends_with("/compressed") && a.data().unwrap().to_vec().iter().any(|&b| b != 0))
        .map(|(path, _)| path.trim_end_matches("compressed").to_owned())
        .collect();
    for (path, theirs) in &their_arrays {
        let ours = ours_arrays[path];
        assert_eq!(ours.attrs(), theirs.attrs(), "{what}: attributes of {path}");
        if compressed.iter().any(|fcd| *path == format!("{fcd}stringbuffer") || *path == format!("{fcd}offsets")) {
            continue;
        }
        if path.contains(".BG/arrays/") {
            let (x, y) = (ours.typed().unwrap(), theirs.typed().unwrap());
            assert_eq!((x.element_type(), x.shape()), (y.element_type(), y.shape()), "{what}: type and shape of {path}");
            if let (Some(dx), Some(dy)) = (x.dimension_names(), y.dimension_names()) {
                assert_eq!(dx, dy, "{what}: dimension names of {path}");
            }
            // Floats bit for bit: -0.0 is not 0.0.
            let (vx, vy) = (x.values().unwrap(), y.values().unwrap());
            assert_eq!(format!("{vx:?}"), format!("{vy:?}"), "{what}: the values of {path}");
            continue;
        }
        assert!(ours.data().unwrap().to_vec() == theirs.data().unwrap().to_vec(), "{what}: the bytes of {path} differ");
    }
}

fn reference(args: &[&str], dir: &Path) -> Option<String> {
    let jar = std::env::var_os("BEAKGRAPH_REF_JAR")?;
    let output = Command::new("java").arg("-jar").arg(jar).args(args).current_dir(dir).output().expect("java runs");
    let text = format!("{}{}", String::from_utf8_lossy(&output.stdout), String::from_utf8_lossy(&output.stderr));
    assert!(output.status.success(), "the reference failed on {args:?}:\n{text}");
    Some(text)
}

/// The reference's v8 stores are read here as it reads them: their exports are its own.
#[test]
fn the_references_v8_stores_are_read_as_it_reads_them() {
    for case in &CASES {
        let theirs = case.reference_store();
        let bg = BeakGraph::open(&theirs).unwrap();
        assert!(bg.dictionary().arrays_only(), "{}: a v8 store", case.store);
        assert!(!bg.dictionary().held_sequences().unwrap().is_empty(), "{}: sequences held only in the arrays", case.store);
        assert_eq!(nquads(&theirs), case.reference_export(), "{}: our export of the reference's store", case.store);
        let verdict = beakgraph::verify::verify(&theirs, true);
        assert!(verdict.ok(), "{}: {:?}", case.store, verdict.problems);
    }
}

/// Stores built here with `-arrays-only` are the reference's, and it reads them.
#[test]
fn v8_stores_built_here_are_the_references() {
    for case in &CASES {
        let dir = scratch(case.store);
        let src = testdata(case.source);
        let theirs = case.reference_store();
        let expected = case.reference_export();
        for container in ["zarr", "h5", "zarr.zip"] {
            let name = format!("{}.{container}", case.store);
            let ours = dir.join(&name);
            convert_with(&[&src], None, &ours, None, &case.options()).unwrap_or_else(|e| panic!("{name}: {e}"));
            same_store(&name, &ours, &theirs);
            assert_eq!(nquads(&ours), expected, "{name}: our export of our store");
            let verdict = beakgraph::verify::verify(&ours, true);
            assert!(verdict.ok(), "{name}: {:?}", verdict.problems);
            match reference(&["-verify", &name, "-deep"], &dir) {
                Some(report) => assert!(report.contains("(format v8)") && report.contains("1 OK, 0 FAILED"), "{name}:\n{report}"),
                None => eprintln!("BEAKGRAPH_REF_JAR is not set: the reference did not verify {name}"),
            }
        }
        // Raw, the Zarr tree is the reference's file for file, but for the zstd frames
        // of the string dictionaries and the root's consolidated metadata, which repeats their shapes.
        if !case.compress {
            let (ours, reference_files) = (files(&dir.join(format!("{}.zarr", case.store))), files(&theirs));
            assert_eq!(ours.keys().collect::<Vec<_>>(), reference_files.keys().collect::<Vec<_>>(), "{}: files", case.store);
            for (key, bytes) in &reference_files {
                let frames = key.contains("/strings/") || key.contains("/iri/") || key == "zarr.json";
                assert!(frames || &ours[key] == bytes, "{}.zarr/{key} differs from the reference's", case.store);
            }
        }
        // The engine that sorts on disk (`-method 1/4/5`) writes the same store, its arrays decided as the merge meets them.
        let disk = dir.join(format!("{}-disk.zarr", case.store));
        let work = dir.join("work");
        std::fs::create_dir_all(&work).unwrap();
        let options = {
            let mut o = case.options();
            o.disk = Some({
                let mut o = DiskOptions::default();
                o.workdir = Some(work);
                o
            });
            o
        };
        convert_with(&[&src], None, &disk, None, &options).unwrap_or_else(|e| panic!("{}, on disk: {e}", case.store));
        same_store(&format!("{} on disk", case.store), &disk, &theirs);
        assert!(files(&disk) == files(&dir.join(format!("{}.zarr", case.store))), "{}: on disk, the in-memory store", case.store);
        if reference(&["-src", &format!("{}.h5", case.store), "-export", "NQ", "-base", BASE], &dir).is_some() {
            let exported = std::fs::read_to_string(dir.join(format!("{}.nq", case.store))).unwrap();
            assert_eq!(exported, expected, "{}: the reference's export of our store", case.store);
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
