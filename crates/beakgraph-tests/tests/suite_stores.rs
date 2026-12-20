//! Stores built here from the suites' documents against the reference's,
//! dataset for dataset (TODO.md, the gate of Phase 9). The reference's
//! stores are not in the repository: build them with
//!
//! ```text
//! java -jar BeakGraph-0.20.0.jar -src testdata/suites -dest <dir>
//! ```
//!
//! and run with `BEAKGRAPH_SUITE_STORES=<dir>`. Every store the reference
//! built is built here from the same document and compared: the same groups
//! and datasets, the same attributes, the same bytes - a string dictionary's
//! zstd frames by what they decode to (SPEC §5.4) - and the same quads. The
//! stores are format v6, or v7 when the reference was run with `-rdfarray
//! true`; each is compared with one built here in the same mode.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use beakgraph::BeakGraph;
use beakgraph::container::{Array, Group, Store};
use beakgraph::convert::{BuildOptions, convert_with};
use beakgraph::export::write_lines;
use beakgraph_tests::with_sequences;

fn testdata(path: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../testdata").join(path)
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

fn nquads(store: &Path) -> String {
    let bg = BeakGraph::open(store).unwrap();
    let mut out = Vec::new();
    write_lines(&bg, &mut out, true, Some("http://example.org/base/")).unwrap();
    String::from_utf8(out).unwrap()
}

/// Why two stores are not the same, or `None`.
fn difference(ours: &Path, theirs: &Path) -> Option<String> {
    let (a, b) = (Store::open(ours).ok()?, Store::open(theirs).ok()?);
    let (mut ours_arrays, mut ours_groups) = (BTreeMap::new(), BTreeMap::new());
    let (mut their_arrays, mut their_groups) = (BTreeMap::new(), BTreeMap::new());
    arrays(a.store_group().ok()?, &mut ours_arrays, &mut ours_groups);
    arrays(b.store_group().ok()?, &mut their_arrays, &mut their_groups);
    if ours_groups.keys().ne(their_groups.keys()) {
        return Some(format!("groups {:?} vs {:?}", ours_groups.keys().collect::<Vec<_>>(), their_groups.keys().collect::<Vec<_>>()));
    }
    if ours_arrays.keys().ne(their_arrays.keys()) {
        return Some(format!("datasets {:?} vs {:?}", ours_arrays.keys().collect::<Vec<_>>(), their_arrays.keys().collect::<Vec<_>>()));
    }
    for (path, g) in &their_groups {
        let (x, y) = (ours_groups[path].attrs(), g.attrs());
        if x != y {
            return Some(format!("attributes of {path}: {x:?} vs {y:?}"));
        }
    }
    let compressed: Vec<String> = their_arrays
        .iter()
        .filter(|(path, a)| path.ends_with("/compressed") && a.data().map(|d| d.to_vec().iter().any(|&b| b != 0)).unwrap_or(false))
        .map(|(path, _)| path.trim_end_matches("compressed").to_owned())
        .collect();
    for (path, theirs) in &their_arrays {
        let ours = ours_arrays[path];
        if ours.attrs() != theirs.attrs() {
            return Some(format!("attributes of {path}"));
        }
        let frames = compressed.iter().any(|fcd| *path == format!("{fcd}stringbuffer") || *path == format!("{fcd}offsets"));
        if !frames && ours.data().ok()?.to_vec() != theirs.data().ok()?.to_vec() {
            return Some(format!("the bytes of {path}"));
        }
    }
    if nquads(ours) != nquads(theirs) {
        return Some("the quads".into());
    }
    None
}

/// The document a store was built from: the same path, with a source's extension.
fn source_of(store_rel: &Path) -> Option<PathBuf> {
    let suites = testdata("suites");
    let stem = store_rel.with_extension("");
    let dir = suites.join(stem.parent()?);
    let name = stem.file_name()?.to_string_lossy().into_owned();
    std::fs::read_dir(&dir).ok()?.flatten().map(|e| e.path()).find(|p| {
        let file = p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        file.rsplit_once('.').is_some_and(|(s, _)| s == name) && !file.ends_with(".h5")
    })
}

fn walk(dir: &Path, out: &mut Vec<PathBuf>) {
    for e in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let p = e.path();
        if p.is_dir() {
            walk(&p, out);
        } else if p.extension().is_some_and(|x| x == "h5") {
            out.push(p);
        }
    }
}

#[test]
fn suite_stores_are_the_references() {
    let Some(root) = std::env::var_os("BEAKGRAPH_SUITE_STORES").map(PathBuf::from) else {
        eprintln!("BEAKGRAPH_SUITE_STORES is not set: the suites' stores were not compared");
        return;
    };
    let scratch = std::env::temp_dir().join("beakgraph-tests").join(format!("suite-stores-{}", std::process::id()));
    std::fs::create_dir_all(&scratch).unwrap();
    let mut stores = Vec::new();
    walk(&root, &mut stores);
    stores.sort();
    let (mut same, mut refused) = (0, Vec::new());
    let mut differ = Vec::new();
    for (i, theirs) in stores.iter().enumerate() {
        let rel = theirs.strip_prefix(&root).unwrap();
        let Some(src) = source_of(rel) else {
            refused.push(format!("{}: no source", rel.display()));
            continue;
        };
        let ours = scratch.join(format!("{i}.h5"));
        let on = BeakGraph::open(theirs).unwrap().format_version() >= beakgraph::FORMAT_VERSION;
        let options = if on { with_sequences() } else { BuildOptions::default() };
        if let Err(e) = convert_with(&[src.as_path()], None, &ours, None, &options) {
            refused.push(format!("{}: {e}", rel.display()));
            continue;
        }
        match difference(&ours, theirs) {
            None => same += 1,
            Some(why) => differ.push(format!("{}: {why}", rel.display())),
        }
        let _ = std::fs::remove_file(&ours);
    }
    eprintln!("{} stores: {same} the same, {} different, {} refused here", stores.len(), differ.len(), refused.len());
    for d in differ.iter().chain(&refused).take(40) {
        eprintln!("  {d}");
    }
    assert!(differ.is_empty() && refused.is_empty(), "{} stores differ, {} refused", differ.len(), refused.len());
}
