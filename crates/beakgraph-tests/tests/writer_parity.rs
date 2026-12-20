//! Milestone "they read ours", and the bar of TODO.md decision D8: a store
//! built here from a source is, dataset for dataset and attribute for
//! attribute, the store the reference built from the same source - the Zarr
//! tree file for file - but for the zstd frames inside string dictionaries,
//! which SPEC §5.4 leaves to the encoder.
//!
//! With `BEAKGRAPH_REF_JAR` set, the reference also verifies each store
//! written here, in each container, and exports it.

use std::collections::BTreeMap;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::Command;

use beakgraph::BeakGraph;
use beakgraph::container::{Array, Group, Store};
use beakgraph::convert::{BuildOptions, convert_with};
use beakgraph::export::write_lines;
use beakgraph_tests::with_sequences;

fn testdata(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../testdata").join(name)
}

fn scratch(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join("beakgraph-tests").join(format!("writer-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// The source at `name`, unpacked into `dir` when it is gzipped (so that the reference can read it by its name too).
fn source(name: &str, dir: &Path) -> PathBuf {
    let path = testdata(name);
    match name.strip_suffix(".gz") {
        None => path,
        Some(plain) => {
            let mut bytes = Vec::new();
            flate2::read::GzDecoder::new(std::fs::File::open(&path).unwrap()).read_to_end(&mut bytes).unwrap();
            let out = dir.join(Path::new(plain).file_name().unwrap());
            std::fs::write(&out, bytes).unwrap();
            out
        }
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
    write_lines(&bg, &mut out, true, Some("http://example.org/base/")).unwrap();
    String::from_utf8(out).unwrap()
}

fn arrays<'a>(group: &'a Group, out: &mut BTreeMap<String, &'a Array>, groups: &mut BTreeMap<String, &'a Group>) {
    groups.insert(group.path().to_owned(), group);
    for (_, a) in group.arrays() {
        out.insert(a.path().to_owned(), a);
    }
    for (_, g) in group.groups() {
        arrays(g, out, groups);
    }
}

/// Compares the store at `ours` with the reference's at `theirs`. Returns how
/// many datasets differ only by their zstd frames.
fn same_store(ours: &Path, theirs: &Path) -> usize {
    let (a, b) = (Store::open(ours).unwrap(), Store::open(theirs).unwrap());
    let (mut ours_arrays, mut ours_groups) = (BTreeMap::new(), BTreeMap::new());
    let (mut their_arrays, mut their_groups) = (BTreeMap::new(), BTreeMap::new());
    arrays(a.store_group().unwrap(), &mut ours_arrays, &mut ours_groups);
    arrays(b.store_group().unwrap(), &mut their_arrays, &mut their_groups);
    assert_eq!(ours_groups.keys().collect::<Vec<_>>(), their_groups.keys().collect::<Vec<_>>(), "groups");
    assert_eq!(ours_arrays.keys().collect::<Vec<_>>(), their_arrays.keys().collect::<Vec<_>>(), "datasets");
    for (path, g) in &their_groups {
        assert_eq!(ours_groups[path].attrs(), g.attrs(), "attributes of group {path}");
    }
    // A string dictionary with compressed fragments holds an encoder's own frames:
    // its buffer, and the offsets into it, are then compared by what they decode to.
    let compressed: Vec<String> = their_arrays
        .iter()
        .filter(|(path, a)| path.ends_with("/compressed") && a.data().unwrap().to_vec().iter().any(|&b| b != 0))
        .map(|(path, _)| path.trim_end_matches("compressed").to_owned())
        .collect();
    let mut by_content = 0;
    for (path, theirs) in &their_arrays {
        let ours = ours_arrays[path];
        assert_eq!(ours.attrs(), theirs.attrs(), "attributes of {path}");
        let frames = compressed.iter().any(|fcd| *path == format!("{fcd}stringbuffer") || *path == format!("{fcd}offsets"));
        if frames {
            by_content += 1;
        } else {
            assert!(ours.data().unwrap().to_vec() == theirs.data().unwrap().to_vec(), "the bytes of {path} differ");
        }
    }
    by_content
}

fn reference(args: &[&str], dir: &Path) -> Option<String> {
    let jar = std::env::var_os("BEAKGRAPH_REF_JAR")?;
    let output = Command::new("java").arg("-jar").arg(jar).args(args).current_dir(dir).output().expect("java runs");
    let text = format!("{}{}", String::from_utf8_lossy(&output.stdout), String::from_utf8_lossy(&output.stderr));
    assert!(output.status.success(), "the reference failed on {args:?}:\n{text}");
    Some(text)
}

/// Builds `src` here and compares the result with `reference_store`.
/// `identical` says the Zarr trees must be the same files, byte for byte.
fn build(name: &str, src: &str, reference_store: &str, identical: bool) {
    build_with(name, src, reference_store, identical, &with_sequences());
}

/// [`build`] with `options`, which the reference's store was built with too.
fn build_with(name: &str, src: &str, reference_store: &str, identical: bool, options: &BuildOptions) {
    let convert = |src: &[&Path], dest: &Path| convert_with(src, None, dest, None, options);
    let dir = scratch(name);
    let src = source(src, &dir);
    let theirs = testdata(reference_store);

    let zarr = dir.join(format!("{name}.zarr"));
    convert(&[&src], &zarr).unwrap_or_else(|e| panic!("{name}: {e}"));
    let by_content = same_store(&zarr, &theirs);
    if identical {
        assert_eq!(by_content, 0, "{name} has no compressed fragment");
        let (ours, reference_files) = (files(&zarr), files(&theirs));
        assert_eq!(ours.keys().collect::<Vec<_>>(), reference_files.keys().collect::<Vec<_>>());
        for (key, bytes) in &reference_files {
            assert!(&ours[key] == bytes, "{name}.zarr/{key} differs from the reference's");
        }
    }
    // The same quads, the same terms, in the same order.
    let expected = nquads(&theirs);
    assert_eq!(nquads(&zarr), expected, "{name}: our export of our store vs our export of the reference's");

    // The other two containers hold the same store.
    for other in [format!("{name}.h5"), format!("{name}.zarr.zip")] {
        let dest = dir.join(&other);
        convert(&[&src], &dest).unwrap();
        assert_eq!(same_store(&dest, &theirs), by_content, "{other}");
        assert_eq!(nquads(&dest), expected, "{other}");
    }

    // And the reference reads all three.
    for store in [format!("{name}.h5"), format!("{name}.zarr"), format!("{name}.zarr.zip")] {
        match reference(&["-verify", &store, "-deep"], &dir) {
            Some(report) => assert!(report.contains("1 OK, 0 FAILED"), "{store}:\n{report}"),
            None => eprintln!("BEAKGRAPH_REF_JAR is not set: the reference did not verify {store}"),
        }
    }
    if reference(&["-src", &format!("{name}.h5"), "-export", "NQ", "-base", "http://example.org/base/"], &dir).is_some() {
        let exported = std::fs::read_to_string(dir.join(format!("{name}.nq"))).unwrap();
        assert_eq!(exported, expected, "{name}: the reference's export of our store");
    }
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn appendix_a() {
    build("appendixA", "write/appendixA.src.nq", "write/appendixA-nq.zarr", true);
}

#[test]
fn stress() {
    // 5,780 literals on the edges of every value space: the dictionary order, to the byte.
    build("stress", "stress/stress.nt.gz", "write/stress.zarr", true);
}

#[test]
fn rich_fixture() {
    // Triple terms, sequences, base directions, relative datatype IRIs, compressed fragments.
    build("rich", "write/rich.src.nq", "write/rich-nq.zarr", false);
}

#[test]
fn rich_fixture_with_the_element_index() {
    // `-seqindex` (SPEC §7.6d): the transpose of the sequences, after `sequenceElements`.
    let options = {
        let mut o = with_sequences();
        o.sequence_index = true;
        o
    };
    build_with("rich-seqindex", "write/rich.src.nq", "write/rich-seqindex.zarr", false, &options);
}

#[test]
fn generated() {
    // 40,000 quads in 12 graphs, blank nodes among them.
    build("gen", "gen/gen.src.nq.gz", "gen/gen.zarr", false);
}

#[test]
fn appendix_a_from_trig() {
    // The specification's worked example, from its TriG source: relative IRIs, a blank
    // node shared between graphs, a graph named by a blank node.
    build("appendixA-trig", "appendix_a/appendixA.trig", "appendix_a/appendixA.zarr", true);
}

#[test]
fn rich_fixture_from_trig() {
    // Collections as sequences, triple terms, a reified triple, numbers in every spelling.
    build("rich-trig", "rich/rich.trig", "rich/rich.zarr", false);
}

#[test]
fn an_empty_source_is_an_empty_store() {
    let dir = scratch("empty");
    let src = dir.join("empty.nt");
    std::fs::write(&src, "# nothing\n").unwrap();
    let zarr = dir.join("empty.zarr");
    convert_with(&[&src], None, &zarr, None, &with_sequences()).unwrap();
    let (ours, theirs) = (files(&zarr), files(&testdata("write/empty.zarr")));
    assert_eq!(ours.keys().collect::<Vec<_>>(), theirs.keys().collect::<Vec<_>>());
    for (key, bytes) in &theirs {
        assert_eq!(String::from_utf8_lossy(&ours[key]), String::from_utf8_lossy(bytes), "empty.zarr/{key}");
    }
    let bg = BeakGraph::open(&zarr).unwrap();
    assert!(bg.is_empty());
    assert_eq!(bg.all_quad_ids().map(Result::unwrap).count(), 0);
    if let Some(report) = reference(&["-verify", "empty.zarr", "-deep"], &dir) {
        assert!(report.contains("1 OK, 0 FAILED"), "{report}");
    }
    std::fs::remove_dir_all(&dir).unwrap();
}
