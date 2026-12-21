//! The native arrays of `/.BG/arrays` (SPEC §7.6c) against the reference's
//! own writers: `testdata/arrays/<case>/<raw|compressed>` holds what its
//! `SequenceArrays`, `RecordArrays` and container writers (on Falcon 0.3.0)
//! wrote for each case's sequences (`testdata/arrays/oracle`). Raw arrays are
//! the reference's byte for byte, in HDF5, Zarr and a Zarr archive; compressed
//! ones hold its values (the deflate and zstd encoders are not the same).
//! Stores built with `-arrays` verify, export what a build without writes,
//! and hold the reference's arrays.

use std::path::{Path, PathBuf};

use beakgraph::BeakGraph;
use beakgraph::arrays::{ArrayOptions, SequenceArrays, TimeUnit};
use beakgraph::container::{Group, Store};
use beakgraph::convert::convert_with;
use beakgraph::export::write_lines;
use beakgraph::term::{Term, XSD};
use beakgraph_tests::with_sequences;

fn testdata() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../testdata/arrays")
}

/// A case: its sequences' source, `-arrays-min-rows`, `-arrays-min`, the time unit, and its layouts.
struct Case {
    name: &'static str,
    min_rows: u64,
    min_leaves: u64,
    unit: TimeUnit,
    raw: bool,
}

const CASES: [Case; 3] = [
    Case { name: "sequences", min_rows: 3, min_leaves: 2, unit: TimeUnit::Us, raw: true },
    Case { name: "records", min_rows: 1, min_leaves: 2, unit: TimeUnit::Us, raw: true },
    // Several chunks, shards and inner chunks, empty ones among them: compressed only, its raw arrays being megabytes.
    Case { name: "bulk", min_rows: 2, min_leaves: 2, unit: TimeUnit::Ms, raw: false },
];

impl Case {
    fn options(&self, compress: bool) -> ArrayOptions {
        {
            let mut o = ArrayOptions::default();
            o.min_rows = self.min_rows;
            o.min_leaves = self.min_leaves;
            o.compress = compress;
            o.time_unit = self.unit;
            o.only = false;
            o
        }
    }

    fn layouts(&self) -> Vec<bool> {
        if self.raw { vec![false, true] } else { vec![true] }
    }

    /// The source document, in `dir` when it is generated.
    fn source(&self, dir: &Path) -> PathBuf {
        if self.name != "bulk" {
            return testdata().join(format!("{}.ttl", self.name));
        }
        let path = dir.join("bulk.ttl");
        std::fs::write(&path, bulk()).unwrap();
        path
    }

    fn fixture(&self, compress: bool) -> PathBuf {
        testdata().join(self.name).join(if compress { "compressed" } else { "raw" })
    }
}

/// The bulk case: 300 rows of 1024 integers (three HDF5 chunks, two Zarr
/// shards, the last inner chunk empty), pairs of doubles of five lengths,
/// booleans with slots, records of strings, dateTimes and language strings,
/// and lists of strings with slots.
fn bulk() -> String {
    let mut t = String::from("@prefix : <http://ex.org/> .\n@prefix xsd: <http://www.w3.org/2001/XMLSchema#> .\n");
    for i in 0..300 {
        let v: Vec<String> = (0..1024).map(|j| ((i * 7 + j) % 50).to_string()).collect();
        t.push_str(&format!(":t{i} :vec ( {} ) .\n", v.join(" ")));
    }
    for i in 0..200 {
        let pairs: Vec<String> = (0..1 + i % 5).map(|j| format!("( {}.5E0 -{}.0E0 )", i, j)).collect();
        t.push_str(&format!(":p{i} :path ( {} ) .\n", pairs.join(" ")));
    }
    for i in 0..100 {
        t.push_str(&format!(":b{i} :flags ( {} undef {} ) .\n", i % 2 == 0, i % 3 == 0));
    }
    let langs = ["en", "fr", "de", "en-GB"];
    for i in 0..400 {
        let ms = if i % 3 == 0 { String::new() } else { format!(".{:03}", (i * 37) % 1000).trim_end_matches('0').to_owned() };
        let ms = if ms == "." { String::new() } else { ms };
        t.push_str(&format!(
            ":r{i} :row ( \"name-{i} {}\" \"2024-{:02}-{:02}T{:02}:30:00{ms}Z\"^^xsd:dateTime \"label {i}\"@{} ) .\n",
            "x".repeat(i % 40),
            1 + i % 12,
            1 + i % 28,
            i % 24,
            langs[i % 4]
        ));
    }
    for i in 0..50 {
        t.push_str(&format!(":s{i} :words ( \"w{i}\" undef \"z{}\" ) .\n", i * i));
    }
    t
}

fn temp(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("beakgraph-arrays-{}-{name}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn build(source: &Path, dest: &Path, arrays: Option<ArrayOptions>) {
    let options = {
        let mut o = with_sequences();
        o.arrays = arrays;
        o
    };
    convert_with(&[source], None, dest, None, &options).unwrap_or_else(|e| panic!("building {}: {e}", dest.display()));
}

/// A term as the oracle's input spells it: `( … )`, `undef`, `<iri>`,
/// `"lexical"` with `^^<datatype>` or `@tag`, and `?` for any other term.
fn spell(t: Option<&Term>) -> String {
    match t {
        None => "undef".into(),
        Some(Term::Sequence(e)) => format!("( {} )", e.iter().map(|x| spell(x.as_ref())).collect::<Vec<_>>().join(" ")),
        Some(Term::Iri(i)) => format!("<{i}>"),
        Some(Term::Literal(l)) if l.direction().is_none() => {
            let mut s = String::from("\"");
            for c in l.lexical().chars() {
                match c {
                    '\\' => s.push_str("\\\\"),
                    '"' => s.push_str("\\\""),
                    '\n' => s.push_str("\\n"),
                    '\r' => s.push_str("\\r"),
                    '\t' => s.push_str("\\t"),
                    c if (c as u32) < 0x20 => s.push_str(&format!("\\u{:04X}", c as u32)),
                    c => s.push(c),
                }
            }
            s.push('"');
            match l.language() {
                Some(tag) => s.push_str(&format!("@{tag}")),
                None if l.datatype() == format!("{XSD}string") => {}
                None => s.push_str(&format!("^^<{}>", l.datatype())),
            }
            s
        }
        Some(_) => "?".into(),
    }
}

/// The oracle's input for a store: its sequence rows in id order, each with
/// `t` when it is a quad's object.
fn oracle_input(bg: &BeakGraph) -> String {
    let d = bg.dictionary();
    let objects: std::collections::HashSet<u64> = bg.object_ids().map(Result::unwrap).collect();
    let mut out = String::new();
    for id in d.first_sequence_id()..=d.num_objects() {
        let flags = if objects.contains(&id) { "t" } else { "" };
        out.push_str(&format!("{id}\t{flags}\t{}\n", spell(Some(&d.object(id).unwrap()))));
    }
    out
}

fn files(root: &Path) -> Vec<(String, Vec<u8>)> {
    fn walk(root: &Path, dir: &Path, out: &mut Vec<(String, Vec<u8>)>) {
        for e in std::fs::read_dir(dir).unwrap() {
            let p = e.unwrap().path();
            if p.is_dir() {
                walk(root, &p, out);
            } else {
                let key = p.strip_prefix(root).unwrap().to_string_lossy().replace('\\', "/");
                out.push((key, std::fs::read(&p).unwrap()));
            }
        }
    }
    let mut out = Vec::new();
    walk(root, root, &mut out);
    out.sort();
    out
}

fn arrays_group(store: &Store) -> &Group {
    store.store_group().unwrap().group("arrays").expect("a /.BG/arrays group")
}

/// Two `/.BG/arrays` trees hold the same groups, attributes, typed arrays
/// and values (dimension names where both keep them).
fn same_values(what: &str, a: &Group, b: &Group) {
    let names = |g: &Group| g.groups().map(|(n, _)| n.to_owned()).collect::<Vec<_>>();
    assert_eq!(names(a), names(b), "{what}: classes");
    for (name, ga) in a.groups() {
        let gb = b.group(name).unwrap();
        assert_eq!(ga.attrs(), gb.attrs(), "{what}/{name}: attributes");
        let arrays = |g: &Group| g.arrays().map(|(n, _)| n.to_owned()).collect::<Vec<_>>();
        assert_eq!(arrays(ga), arrays(gb), "{what}/{name}: arrays");
        for (an, x) in ga.arrays() {
            let y = gb.array(an).unwrap();
            assert_eq!(x.attrs(), y.attrs(), "{what}/{name}/{an}: attributes");
            let (tx, ty) = (x.typed().unwrap(), y.typed().unwrap());
            assert_eq!((tx.element_type(), tx.shape()), (ty.element_type(), ty.shape()), "{what}/{name}/{an}: type and shape");
            if let (Some(dx), Some(dy)) = (tx.dimension_names(), ty.dimension_names()) {
                assert_eq!(dx, dy, "{what}/{name}/{an}: dimension names");
            }
            let (vx, vy) = (tx.values().unwrap(), ty.values().unwrap());
            // Floats bit for bit: -0.0 is not 0.0, NaN is NaN.
            assert_eq!(format!("{vx:?}"), format!("{vy:?}"), "{what}/{name}/{an}: values");
        }
    }
}

#[test]
fn the_arrays_are_the_references() {
    for case in &CASES {
        let dir = temp(case.name);
        let plain = dir.join("plain.h5");
        build(&case.source(&dir), &plain, None);
        let bg = BeakGraph::open(&plain).unwrap();
        for compress in case.layouts() {
            let fixture = case.fixture(compress);
            let what = format!("{} {}", case.name, if compress { "compressed" } else { "raw" });
            let arrays = SequenceArrays::of_store(&bg, &case.options(compress)).unwrap();
            let classes: Vec<u64> =
                std::fs::read_to_string(fixture.join("classes.txt")).unwrap().lines().map(|l| l.parse().unwrap()).collect();
            assert_eq!(arrays.classes(), classes.as_slice(), "{what}: sequenceArrays");
            for name in ["arrays.h5", "arrays.zarr", "arrays.zarr.zip"] {
                let ours = dir.join(format!("{}-{name}", compress));
                arrays.write_alone(&ours, compress).unwrap();
                let theirs = fixture.join(name);
                if !compress {
                    if ours.is_dir() {
                        assert_eq!(files(&ours), files(&theirs), "{what}: {name}, file by file");
                    } else {
                        assert!(std::fs::read(&ours).unwrap() == std::fs::read(&theirs).unwrap(), "{what}: {name}, byte for byte");
                    }
                }
                same_values(
                    &format!("{what} {name}"),
                    arrays_group(&Store::open(&theirs).unwrap()),
                    arrays_group(&Store::open(&ours).unwrap()),
                );
            }
        }
        let _ = std::fs::remove_dir_all(&dir);
    }
}

#[test]
fn stores_with_arrays_verify_and_hold_the_same_statements() {
    for case in &CASES {
        let dir = temp(&format!("{}-stores", case.name));
        let source = case.source(&dir);
        let plain = dir.join("plain.h5");
        build(&source, &plain, None);
        let mut expected = Vec::new();
        write_lines(&BeakGraph::open(&plain).unwrap(), &mut expected, true, Some("http://example.org/")).unwrap();
        for compress in case.layouts() {
            for container in ["h5", "zarr"] {
                let store = dir.join(format!("{compress}.{container}"));
                build(&source, &store, Some(case.options(compress)));
                let verdict = beakgraph::verify::verify(&store, true);
                assert!(verdict.ok(), "{} {container}: {:?}", case.name, verdict.problems);
                let mut got = Vec::new();
                write_lines(&BeakGraph::open(&store).unwrap(), &mut got, true, Some("http://example.org/")).unwrap();
                assert!(got == expected, "{} {container}: the statements of a build without -arrays", case.name);
                let oracle = Store::open(&case.fixture(compress).join("arrays.h5")).unwrap();
                same_values(&format!("{} {container}", case.name), arrays_group(&oracle), arrays_group(&Store::open(&store).unwrap()));
            }
        }
        let _ = std::fs::remove_dir_all(&dir);
    }
}

/// Rewrites the fixtures from the oracle (`testdata/arrays/oracle/make.py`),
/// built at `BEAKGRAPH_ARRAYS_ORACLE`: `cargo test --test arrays -- --ignored`.
#[test]
#[ignore = "needs the oracle: BEAKGRAPH_ARRAYS_ORACLE=<dir testdata/arrays/oracle/make.py built>"]
fn regenerate_oracle_fixtures() {
    let oracle = PathBuf::from(std::env::var("BEAKGRAPH_ARRAYS_ORACLE").expect("BEAKGRAPH_ARRAYS_ORACLE"));
    let classpath = std::fs::read_to_string(oracle.join("classpath.txt")).unwrap();
    for case in &CASES {
        let dir = temp(&format!("{}-oracle", case.name));
        let plain = dir.join("plain.h5");
        build(&case.source(&dir), &plain, None);
        let input = dir.join("input.txt");
        std::fs::write(&input, oracle_input(&BeakGraph::open(&plain).unwrap())).unwrap();
        for compress in case.layouts() {
            let fixture = case.fixture(compress);
            let _ = std::fs::remove_dir_all(&fixture);
            let unit = match case.unit {
                TimeUnit::S => "s",
                TimeUnit::Ms => "ms",
                TimeUnit::Us => "us",
                TimeUnit::Ns => "ns",
                _ => unreachable!("a unit the reference does not write"),
            };
            let status = std::process::Command::new("java")
                .args(["-cp", classpath.trim(), "com.ebremer.beakgraph.hdf5.writers.Oracle"])
                .arg(&input)
                .arg(&fixture)
                .args([case.min_rows.to_string(), case.min_leaves.to_string(), (compress as u8).to_string(), unit.into(), "0".into()])
                .status()
                .unwrap();
            assert!(status.success(), "the oracle failed on {}", case.name);
        }
        let _ = std::fs::remove_dir_all(&dir);
    }
}

/// `-zstd-level`: the compressed arrays of a Zarr store and its dictionaries'
/// long strings are other frames at another level, their shards say so, and
/// the store holds the same values and statements.
#[test]
fn the_zstd_level_changes_frames_not_values() {
    let case = &CASES[2];
    let dir = temp("zstd-level");
    let source = case.source(&dir);
    let mut stores = Vec::new();
    for level in [None, Some(1), Some(19)] {
        let store = dir.join(format!("{level:?}.zarr"));
        let mut options = with_sequences();
        options.arrays = Some(case.options(true));
        options.zstd_level = level;
        convert_with(&[&source], None, &store, None, &options).unwrap_or_else(|e| panic!("level {level:?}: {e}"));
        let verdict = beakgraph::verify::verify(&store, true);
        assert!(verdict.ok(), "level {level:?}: {:?}", verdict.problems);
        // Falcon spells zstd's default level 0.
        let said = format!(r#""name":"zstd","configuration":{{"level":{},"checksum":false}}"#, level.unwrap_or(0));
        let root = std::fs::read_to_string(store.join("zarr.json")).unwrap();
        assert!(root.contains(&said), "level {level:?}: the shards say {said}");
        let mut statements = Vec::new();
        write_lines(&BeakGraph::open(&store).unwrap(), &mut statements, true, Some("http://example.org/")).unwrap();
        stores.push((store, statements));
    }
    let (default, statements) = &stores[0];
    let default = Store::open(default).unwrap();
    for (store, other) in &stores[1..] {
        assert!(other == statements, "{}: the statements of the default level", store.display());
        same_values(&store.display().to_string(), arrays_group(&default), arrays_group(&Store::open(store).unwrap()));
    }
    let mut bad = with_sequences();
    bad.zstd_level = Some(23);
    assert!(convert_with(&[&source], None, &dir.join("bad.zarr"), None, &bad).is_err());
    let _ = std::fs::remove_dir_all(&dir);
}
