//! What the command line does with files that are there already: a store, a
//! source, an answer of before is not lost to a slip or to a run that fails.

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

const TRIPLES: &str = "<http://e/a> <http://e/p> \"1\" .\n<http://e/b> <http://e/p> \"2\" .\n";
const SELECT: &str = "SELECT ?o { ?s <http://e/p> ?o } ORDER BY ?o";

/// A directory for one test, emptied first.
fn scratch(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join("beakgraph-tests").join(format!("cli-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// Runs the tool in `dir`: its exit code, and what it said.
fn run(dir: &Path, args: &[&str]) -> (i32, String) {
    let Output { status, stdout, stderr } = Command::new(env!("CARGO_BIN_EXE_beakgraph")).args(args).current_dir(dir).output().unwrap();
    let said = format!("{}{}", String::from_utf8_lossy(&stdout), String::from_utf8_lossy(&stderr));
    (status.code().unwrap_or_else(|| panic!("{args:?} was ended by a signal: {said}")), said)
}

fn read(path: PathBuf) -> String {
    std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()))
}

fn names(dir: &Path) -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir(dir).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).collect();
    names.sort();
    names
}

/// A directory with `a.nt` and the store of it, `a.h5`.
fn store(name: &str) -> PathBuf {
    let dir = scratch(name);
    std::fs::write(dir.join("a.nt"), TRIPLES).unwrap();
    assert_eq!(run(&dir, &["-src", "a.nt", "-dest", "a.h5"]).0, 0);
    dir
}

#[test]
fn a_query_does_not_write_over_the_store_it_reads() {
    let dir = store("query-store");
    assert_eq!(run(&dir, &["-src", "a.nt", "-dest", "a.zarr"]).0, 0);
    let before = std::fs::read(dir.join("a.h5")).unwrap();
    for (src, dest) in [("a.h5", "a.h5"), ("a.h5", "./a.h5"), ("a.zarr", "a.zarr"), ("a.zarr", "a.zarr/zarr.json")] {
        let (code, said) = run(&dir, &["-src", src, "-query", SELECT, "-dest", dest]);
        assert_eq!(code, 1, "{src} {dest}: {said}");
        assert!(said.contains("is the store the query reads"), "{said}");
    }
    assert!(before == std::fs::read(dir.join("a.h5")).unwrap());
    for stored in ["a.h5", "a.zarr"] {
        assert_eq!(run(&dir, &["-verify", stored, "-deep"]).0, 0, "{stored}");
    }
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink("a.h5", dir.join("link")).unwrap();
        assert_eq!(run(&dir, &["-src", "a.h5", "-query", SELECT, "-dest", "link"]).0, 1);
        assert!(before == std::fs::read(dir.join("a.h5")).unwrap());
    }
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn an_answer_takes_the_place_of_the_one_before_when_it_is_whole() {
    let dir = store("query-dest");
    let query = |query: &str| run(&dir, &["-src", "a.h5", "-query", query, "-dest", "out.tsv"]);
    assert_eq!(query(SELECT).0, 0);
    assert_eq!(read(dir.join("out.tsv")), "?o\n\"1\"\n\"2\"\n");
    // One that fails, before its first row or after many: what was there stays, and nothing beside it.
    let product = "SELECT * { ?s ?p ?o . ?a ?b ?c . ?d ?e ?f . ?g ?h ?i . ?j ?k ?l . ?m ?n ?q . ?r ?t ?u . ?v ?w ?x . ?y ?z ?A . \
                   ?B ?C ?D . ?E ?F ?G . ?H ?I ?J . ?K ?L ?M . ?N ?O ?P . ?Q ?R ?S . ?T ?U ?V . ?W ?X ?Y . ?Z ?aa ?ab . \
                   ?ac ?ad ?ae . ?af ?ag ?ah . ?ai ?aj ?ak . ?al ?am ?an . ?ao ?ap ?aq . ?ar ?as ?at . ?au ?av ?aw . ?ax ?ay ?az . \
                   ?ba ?bb ?bc . ?bd ?be ?bf . ?bg ?bh ?bi . ?bj ?bk ?bl . ?bm ?bn ?bo . ?bp ?bq ?br . ?bs ?bt ?bu . ?bv ?bw ?bx }";
    let failed = run(&dir, &["-src", "a.h5", "-query", product, "-dest", "out.tsv", "-timeout", "1"]);
    assert_eq!(failed.0, 2, "{}", failed.1);
    assert_eq!(query("SELECT nonsense").0, 2);
    assert_eq!(read(dir.join("out.tsv")), "?o\n\"1\"\n\"2\"\n");
    assert_eq!(names(&dir), ["a.h5", "a.nt", "out.tsv"]);
    // One that does not is there in its place.
    assert_eq!(query("SELECT ?s { ?s ?p \"2\" }").0, 0);
    assert_eq!(read(dir.join("out.tsv")), "?s\n<http://e/b>\n");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = |path: &str| std::fs::metadata(dir.join(path)).unwrap().permissions().mode() & 0o777;
        // Through a link to its file, whose permissions stay; a device is written as it is.
        std::fs::set_permissions(dir.join("out.tsv"), std::fs::Permissions::from_mode(0o600)).unwrap();
        let kept = mode("out.tsv");
        std::os::unix::fs::symlink("out.tsv", dir.join("link")).unwrap();
        assert_eq!(run(&dir, &["-src", "a.h5", "-query", SELECT, "-dest", "link"]).0, 0);
        assert!(std::fs::symlink_metadata(dir.join("link")).unwrap().is_symlink());
        assert_eq!((read(dir.join("out.tsv")).as_str(), mode("out.tsv")), ("?o\n\"1\"\n\"2\"\n", kept));
        assert_eq!(run(&dir, &["-src", "a.h5", "-query", SELECT, "-dest", "/dev/null"]).0, 0);
        assert!(!std::fs::metadata("/dev/null").unwrap().is_file());
    }
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn a_store_that_is_there_is_rebuilt_with_force_only() {
    let dir = store("force");
    std::fs::write(dir.join("b.nt"), "<http://e/c> <http://e/p> \"3\" .\n").unwrap();
    let before = std::fs::read(dir.join("a.h5")).unwrap();
    // One file, as a directory of them: passed over, and no failure.
    let (code, said) = run(&dir, &["-src", "b.nt", "-dest", "a.h5"]);
    assert!(code == 0 && said.contains("Skipped (existing): a.h5 (use -force to rebuild it)"), "{code}: {said}");
    assert!(before == std::fs::read(dir.join("a.h5")).unwrap());
    let (code, said) = run(&dir, &["-src", "b.nt", "-dest", "a.h5", "-force"]);
    assert!(code == 0 && said.contains("Converted: 1"), "{code}: {said}");
    assert_eq!(run(&dir, &["-src", "a.h5", "-query", SELECT]).1, "?o\n\"3\"\n");
    // An empty file is no store.
    std::fs::write(dir.join("empty.h5"), "").unwrap();
    assert!(run(&dir, &["-src", "b.nt", "-dest", "empty.h5"]).1.contains("Converted: 1"));
    // A source is not the place for its own store, whatever is said.
    for force in [&[][..], &["-force"]] {
        let (code, said) = run(&dir, &[&["-src", "a.nt", "-dest", "a.nt"], force].concat());
        assert!(code == 2 && said.contains("the destination is the source itself"), "{code}: {said}");
        assert_eq!(read(dir.join("a.nt")), TRIPLES);
    }
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn an_export_does_not_write_over_another() {
    let dir = store("export");
    std::fs::remove_file(dir.join("a.nt")).unwrap();
    std::fs::write(dir.join("b.nt"), "<http://e/c> <http://e/p> \"3\" .\n").unwrap();
    assert_eq!(run(&dir, &["-src", "b.nt", "-dest", "a.zarr"]).0, 0);
    // a.h5 and a.zarr are both to be a.nt: the first is, the second is told as failed.
    let (code, said) = run(&dir, &["-src", ".", "-export", "NT"]);
    assert_eq!(code, 2, "{said}");
    assert_eq!(said.matches("Exported ").count(), 1, "{said}");
    assert!(said.contains("a.nt is already written from another store"), "{said}");
    assert_eq!(read(dir.join("a.nt")).lines().count(), 2, "the first store's");
    // One of before, or a source, is replaced and said to be.
    let (code, said) = run(&dir, &["-src", "a.zarr", "-export", "NT"]);
    assert!(code == 0 && said.contains("Warning: a.nt exists and is replaced"), "{code}: {said}");
    assert_eq!(read(dir.join("a.nt")).lines().count(), 1, "the second store's");
    assert_eq!(names(&dir), ["a.h5", "a.nt", "a.zarr", "b.nt"]);
    std::fs::remove_dir_all(&dir).unwrap();
}

/// The tool's own thread has the stack the queries it takes are held to.
#[test]
fn a_query_nested_deep_is_an_error() {
    let dir = store("deep");
    for (query, code) in [
        (format!("SELECT * {{ ?s ?p ?o {} }}", "OPTIONAL { ?s ?p ?o } ".repeat(1_000)), 0),
        (format!("SELECT * {{ ?s ?p ?o {} }}", "OPTIONAL { ?s ?p ?o } ".repeat(100_000)), 2),
        (format!("SELECT * {{ ?s ?p ?o FILTER{}1{} }}", "(".repeat(100_000), ")".repeat(100_000)), 2),
    ] {
        std::fs::write(dir.join("q.rq"), query).unwrap();
        let (got, said) = run(&dir, &["-src", "a.h5", "-query", "q.rq"]);
        assert_eq!(got, code, "{}", said.chars().take(300).collect::<String>());
        assert!(code == 0 || said.contains("too deep"), "{said}");
    }
    std::fs::remove_dir_all(&dir).unwrap();
}
