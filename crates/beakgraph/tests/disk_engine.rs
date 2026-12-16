//! The engine that sorts on disk (`-method 1/4/5`) writes the store the
//! in-memory engine writes, byte for byte, whatever its budget: every run
//! spilled after a few records, merged two at a time in many passes.

use std::path::{Path, PathBuf};

use beakgraph::arrays::ArrayOptions;
use beakgraph::container::Container;
use beakgraph::convert::{BuildOptions, convert_with};
use beakgraph::void::VoidMode;
use beakgraph::writer::DiskOptions;

fn testdata(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../testdata").join(name)
}

fn scratch(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join("beakgraph-tests").join(format!("disk-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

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

/// The budgets tried for a source of about `quads` quads: generous, and so
/// small that every sorter spills some 40 runs (by count, then by bytes)
/// and merges them two or three at a time, in passes.
fn budgets(workdir: &Path, quads: usize) -> Vec<DiskOptions> {
    let records = (quads / 10).max(3);
    let tiny = |bytes: usize, fan_in: usize| {
        let mut o = DiskOptions::default();
        o.workdir = Some(workdir.to_owned());
        o.spill_bytes = bytes;
        o.term_batch = records;
        o.id_batch = records;
        o.fan_in = fan_in;
        o
    };
    vec![
        {
            let mut o = DiskOptions::default();
            o.workdir = Some(workdir.to_owned());
            o
        },
        tiny(usize::MAX, 2),
        tiny(records * 40, 3),
    ]
}

fn same_as_in_memory(name: &str, sources: &[PathBuf], root: Option<&Path>, quads: usize, options: BuildOptions) {
    let dir = scratch(name);
    let refs: Vec<&Path> = sources.iter().map(PathBuf::as_path).collect();
    let work = dir.join("work");
    std::fs::create_dir_all(&work).unwrap();
    for container in [Container::Hdf5, Container::Zarr] {
        let memory = dir.join(format!("memory{}", container.suffix()));
        convert_with(&refs, root, &memory, Some(container), &options).unwrap_or_else(|e| panic!("{name}: {e}"));
        let expected = bytes_of(&memory);
        for (i, disk) in budgets(&work, quads).into_iter().enumerate() {
            let built = dir.join(format!("disk{i}{}", container.suffix()));
            let opts = {
                let mut o = options.clone();
                o.disk = Some(disk.clone());
                o.threads = if i == 1 { 1 } else { 0 };
                o
            };
            convert_with(&refs, root, &built, Some(container), &opts).unwrap_or_else(|e| panic!("{name}, {disk:?}: {e}"));
            assert!(bytes_of(&built) == expected, "{name}: the disk engine's store differs with {disk:?} ({container:?})");
            assert_eq!(std::fs::read_dir(&work).unwrap().count(), 0, "{name}: the workspace is removed");
        }
    }
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn every_fixture_is_the_in_memory_store() {
    same_as_in_memory("gen", &[testdata("gen/gen.src.nq.gz")], None, 40_000, BuildOptions::default());
    // Triple terms, sequences, numbers stored by value, relative IRIs, base directions.
    same_as_in_memory("rich", &[testdata("rich/rich.trig")], None, 400, BuildOptions::default());
    same_as_in_memory("rich-seqindex", &[testdata("rich/rich.trig")], None, 400, {
        let mut o = BuildOptions::default();
        o.sequence_index = true;
        o
    });
    same_as_in_memory("stress", &[testdata("stress/stress.nt.gz")], None, 5_780, BuildOptions::default());
    same_as_in_memory("appendix", &[testdata("appendix_a/appendixA.trig")], None, 40, BuildOptions::default());
    same_as_in_memory("void", &[testdata("appendix_a/appendixA.trig")], None, 40, {
        let mut o = BuildOptions::default();
        o.void = Some(VoidMode::Exact);
        o
    });
}

#[test]
fn sequences_and_an_empty_store_are_the_in_memory_ones() {
    // The rdf-array suite's documents, merged: sequences of every shape, nested, with empty slots.
    let mut sources: Vec<PathBuf> = ["suites/array-turtle", "suites/array-trig", "suites/array-nt", "suites/array-nq"]
        .iter()
        .flat_map(|d| std::fs::read_dir(testdata(d)).unwrap().map(|e| e.unwrap().path()))
        .filter(|p| !p.to_string_lossy().contains("manifest"))
        .collect();
    sources.sort();
    let probe = scratch("probe");
    sources.retain(|p| convert_with(&[p.as_path()], None, &probe.join("p.h5"), Some(Container::Hdf5), &BuildOptions::default()).is_ok());
    assert!(sources.len() > 20, "the suite's documents are there: {}", sources.len());
    same_as_in_memory("arrays", &sources, Some(&testdata("")), 400, {
        let mut o = BuildOptions::default();
        o.sequence_index = true;
        o
    });
    let empty = scratch("empty-source").join("empty.nt");
    std::fs::write(&empty, "").unwrap();
    same_as_in_memory("empty", &[empty], None, 1, BuildOptions::default());
}

#[test]
fn native_arrays_are_the_in_memory_ones() {
    // `-arrays` (v7) and `-arrays-only` (v8, SPEC §7.6e): numeric tensors and ragged arrays, records,
    // nested sequences, slots, a sequence held back by one stored with its elements, leaves that
    // other quads use too (a class that shares values) and leaves no other quad uses.
    let sources = [testdata("arrays/sequences.ttl"), testdata("arrays/records.ttl"), testdata("rich/rich.trig")];
    let shared = scratch("arrays-src").join("shared.ttl");
    std::fs::write(
        &shared,
        "@prefix : <http://ex.org/> .\n\
         :a :v ( 1 2 3 ) . :b :v ( 4 5 6 ) . :c :v ( 7 8 9 ) . :d :n 5 .\n\
         :e :m ( ( 1 2 ) ( 3 4 ) ) . :f :m ( ( 5 6 ) ( 7 8 ) ) . :g :w ( ( 1 2 ) \"x\" ) .\n\
         :h :f ( 1.5e0 2.5e0 ) . :i :f ( 3.5e0 undef ) .\n",
    )
    .unwrap();
    let mut all: Vec<PathBuf> = sources.to_vec();
    all.push(shared);
    for (tag, only, compress, seqindex) in
        [("arrays", false, false, false), ("arrays-only", true, false, true), ("arrays-only-compressed", true, true, false)]
    {
        let arrays = {
            let mut o = ArrayOptions::default();
            o.min_rows = 2;
            o.min_leaves = 2;
            o.compress = compress;
            o.only = only;
            o
        };
        let options = {
            let mut o = BuildOptions::default();
            o.arrays = Some(arrays);
            o.sequence_index = seqindex;
            o
        };
        for source in &all {
            let name = format!("{tag}-{}", source.file_stem().unwrap().to_string_lossy());
            same_as_in_memory(&name, std::slice::from_ref(source), None, 400, options.clone());
        }
        same_as_in_memory(&format!("{tag}-all"), &all, None, 400, options);
    }
}

#[test]
fn what_cannot_be_stored_is_refused_alike() {
    let dir = scratch("refused");
    // Two literals of xsd:time that the format's order cannot place (the reference's defect).
    let source = dir.join("times.nt");
    std::fs::write(
        &source,
        "<http://ex/s> <http://ex/p> \"12:00:00Z\"^^<http://www.w3.org/2001/XMLSchema#time> .\n\
         <http://ex/s> <http://ex/p> \"12:00:00\"^^<http://www.w3.org/2001/XMLSchema#time> .\n\
         <http://ex/s> <http://ex/p> \"13:00:00+14:00\"^^<http://www.w3.org/2001/XMLSchema#time> .\n",
    )
    .unwrap();
    let memory = convert_with(&[source.as_path()], None, &dir.join("m.h5"), None, &BuildOptions::default());
    let disk = convert_with(&[source.as_path()], None, &dir.join("d.h5"), None, &{
        let mut o = BuildOptions::default();
        o.disk = Some({
            let mut o = DiskOptions::default();
            o.workdir = Some(dir.clone());
            o
        });
        o
    });
    assert_eq!(memory.is_ok(), disk.is_ok(), "{memory:?} / {disk:?}");
    let _ = std::fs::remove_dir_all(&dir);
}
