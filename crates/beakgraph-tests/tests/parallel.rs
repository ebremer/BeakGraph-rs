//! A store built on several threads is the store built on one, byte for
//! byte, and a build that fails fails with the same error: what the parallel
//! parse, sorts and encoders promise (`par.rs`, `writer.rs`,
//! `convert::read_documents`).

use std::path::{Path, PathBuf};

use beakgraph::container::Container;
use beakgraph::convert::convert_with;
use beakgraph_tests::with_sequences;

fn testdata(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../testdata").join(name)
}

fn scratch(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join("beakgraph-tests").join(format!("parallel-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// Every file of a store (one for HDF5 and a ZIP archive), by path.
fn bytes_of(store: &Path) -> Vec<(String, Vec<u8>)> {
    if store.is_dir() {
        let mut out = Vec::new();
        let mut stack = vec![store.to_owned()];
        while let Some(dir) = stack.pop() {
            for entry in std::fs::read_dir(&dir).unwrap() {
                let path = entry.unwrap().path();
                if path.is_dir() {
                    stack.push(path);
                } else {
                    out.push((path.strip_prefix(store).unwrap().to_string_lossy().into_owned(), std::fs::read(&path).unwrap()));
                }
            }
        }
        out.sort();
        out
    } else {
        vec![(String::new(), std::fs::read(store).unwrap())]
    }
}

/// Builds `sources` on `threads` threads into `dest`, giving the error's text when it fails.
fn build(sources: &[&Path], root: Option<&Path>, dest: &Path, container: Container, threads: usize) -> Result<(), String> {
    let options = {
        let mut o = with_sequences();
        o.threads = threads;
        o
    };
    convert_with(sources, root, dest, Some(container), &options).map(|_| ()).map_err(|e| e.to_string())
}

fn same_on_every_thread_count(name: &str, sources: &[PathBuf], root: Option<&Path>) {
    let dir = scratch(name);
    let refs: Vec<&Path> = sources.iter().map(PathBuf::as_path).collect();
    for container in [Container::Hdf5, Container::ZarrZip, Container::Zarr] {
        let one = dir.join(format!("one{}", container.suffix()));
        build(&refs, root, &one, container, 1).unwrap_or_else(|e| panic!("{name}: {e}"));
        let expected = bytes_of(&one);
        for threads in [4, 7] {
            let many = dir.join(format!("many{threads}{}", container.suffix()));
            build(&refs, root, &many, container, threads).unwrap();
            assert!(bytes_of(&many) == expected, "{name}: the store built on {threads} threads differs ({container:?})");
        }
    }
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn every_fixture_is_the_same_store_on_any_number_of_threads() {
    // 40,000 quads in 5.5 MB of N-Quads: several pieces of the parallel parse.
    same_on_every_thread_count("gen", &[testdata("gen/gen.src.nq.gz")], None);
    same_on_every_thread_count("rich", &[testdata("rich/rich.trig")], None);
    same_on_every_thread_count("stress", &[testdata("stress/stress.nt.gz")], None);
    same_on_every_thread_count("appendix", &[testdata("appendix_a/appendixA.trig")], None);
}

#[test]
fn a_merge_of_many_documents_is_the_same_store_on_any_number_of_threads() {
    // Documents of every syntax, each with blank nodes of its own, parsed at once.
    let mut sources = vec![
        testdata("appendix_a/appendixA.trig"),
        testdata("rich/rich.trig"),
        testdata("rich/rich.nq"),
        testdata("stress/stress.nt.gz"),
        testdata("gen/gen.src.nq.gz"),
    ];
    let mut suite: Vec<PathBuf> = std::fs::read_dir(testdata("suites/rdf11-nt"))
        .unwrap()
        .map(|e| e.unwrap().path())
        .filter(|p| p.extension().is_some_and(|e| e == "nt") && !p.to_string_lossy().contains("bad"))
        .collect();
    suite.sort();
    // Only those a store can hold: a merge stops at the first that cannot be.
    suite.retain(|p| build(&[p.as_path()], None, &scratch("probe").join("p.h5"), Container::Hdf5, 1).is_ok());
    assert!(suite.len() > 20, "the suite's documents are there");
    sources.extend(suite);
    same_on_every_thread_count("merge", &sources, Some(&testdata("")));
}

#[test]
fn a_build_that_fails_fails_alike_on_any_number_of_threads() {
    let dir = scratch("errors");
    // A bad line deep in a document of several pieces, after good ones.
    let mut text = String::from("\u{feff}");
    for i in 0..60_000 {
        text.push_str(&format!("<http://ex/s{i}> <http://ex/p> \"value {i} with some words to make it long\" .\r\n"));
    }
    text.push_str("<http://ex/s> <http://ex/p> \"unterminated .\n");
    for i in 0..1000 {
        text.push_str(&format!("<http://ex/t{i}> <http://ex/p> <http://ex/o> .\n"));
    }
    let bad_line = dir.join("bad_line.nt");
    std::fs::write(&bad_line, &text).unwrap();
    // Bytes that are not UTF-8, after good lines.
    let mut bytes = text.as_bytes()[..text.find("<http://ex/s>").unwrap()].to_vec();
    bytes.extend_from_slice(b"<http://ex/s> <http://ex/p> \"\xff\xfe\" .\n");
    let not_utf8 = dir.join("not_utf8.nt");
    std::fs::write(&not_utf8, &bytes).unwrap();
    // A subject that is a literal: refused after parsing, in the documents' order.
    let refused = dir.join("refused.nq");
    std::fs::write(&refused, "<http://ex/a> <http://ex/b> <http://ex/c> .\n\"literal\" <http://ex/b> <http://ex/c> .\n").unwrap();
    let good = testdata("rich/rich.trig");
    let cases: Vec<(&str, Vec<&Path>)> = vec![
        ("a bad line", vec![bad_line.as_path()]),
        ("bytes that are not UTF-8", vec![not_utf8.as_path()]),
        ("a refused statement", vec![refused.as_path()]),
        ("a bad document among good ones", vec![good.as_path(), bad_line.as_path(), refused.as_path(), good.as_path()]),
        ("a refused document before a bad one", vec![good.as_path(), refused.as_path(), bad_line.as_path()]),
    ];
    for (what, sources) in cases {
        let one = build(&sources, Some(&dir), &dir.join("one.h5"), Container::Hdf5, 1).expect_err(what);
        for threads in [2, 4, 7] {
            let many = build(&sources, Some(&dir), &dir.join("many.h5"), Container::Hdf5, threads).expect_err(what);
            assert_eq!(many, one, "{what} on {threads} threads");
        }
        if what == "a bad line" {
            assert!(one.contains("line 60001:"), "the line is named: {one}");
        }
    }
    let _ = std::fs::remove_dir_all(&dir);
}
