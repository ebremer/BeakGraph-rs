//! `-export JSON-LD`, byte for byte the reference's: `testdata/export/jsonld`
//! holds stores BeakGraph 0.20.0 built from the sources in `src/`, and the
//! JSON-LD its `-export JSON-LD` wrote of each (`base/`: with `-base
//! http://base.example/`). Each store is exported here and compared, and so
//! is the store built here from the same source.

use std::path::{Path, PathBuf};

use beakgraph::BeakGraph;
use beakgraph::convert::convert;
use beakgraph::export::write_jsonld;

fn testdata(path: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../testdata").join(path)
}

fn scratch(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join("beakgraph-tests").join(format!("jsonld-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    dir.join(name)
}

fn export(store: &Path, base: Option<&str>) -> String {
    let bg = BeakGraph::open(store).unwrap();
    let mut out = Vec::new();
    write_jsonld(&bg, &mut out, base).unwrap();
    String::from_utf8(out).unwrap()
}

fn expected(name: &str) -> String {
    std::fs::read_to_string(testdata(&format!("export/jsonld/{name}"))).unwrap()
}

/// Each store, what its export must be, and the source it was built from.
const CASES: [(&str, &str, Option<&str>); 13] = [
    ("export/jsonld/basic.h5", "basic.jsonld", Some("basic.nq")),
    ("export/jsonld/big.h5", "big.jsonld", Some("big.nq")),
    ("export/jsonld/graphs.h5", "graphs.jsonld", Some("graphs.nq")),
    ("export/jsonld/json.h5", "json.jsonld", Some("json.nq")),
    ("export/jsonld/lists.h5", "lists.jsonld", Some("lists.nq")),
    ("export/jsonld/relative.h5", "relative.jsonld", Some("relative.ttl")),
    ("export/jsonld/onlynamed.h5", "onlynamed.jsonld", Some("onlynamed.trig")),
    ("export/jsonld/rel2.h5", "rel2.jsonld", Some("rel2.ttl")),
    ("export/jsonld/sentinel.h5", "sentinel.jsonld", Some("sentinel.trig")),
    ("export/jsonld/single.h5", "single.jsonld", Some("single.nq")),
    ("export/jsonld/typepos.h5", "typepos.jsonld", Some("typepos.nq")),
    ("export/named.h5", "named.jsonld", None),
    ("export/empty.h5", "empty.jsonld", None),
];

#[test]
fn the_reference_stores_export_as_the_reference_exports_them() {
    for (store, json, _) in CASES {
        assert_eq!(export(&testdata(store), None), expected(json), "{store}");
    }
}

#[test]
fn stores_built_here_export_the_same() {
    for (_, json, source) in CASES {
        let Some(source) = source else { continue };
        let src = testdata(&format!("export/jsonld/src/{source}"));
        let dest = scratch(&format!("{source}.h5"));
        convert(&[src.as_path()], None, &dest, None).unwrap();
        assert_eq!(export(&dest, None), expected(json), "{source}");
    }
}

#[test]
fn a_base_resolves_relative_iris_and_merges_what_they_name() {
    let base = Some("http://base.example/");
    assert_eq!(export(&testdata("export/jsonld/base/collide.h5"), base), expected("base/collide.jsonld"));
    assert_eq!(export(&testdata("export/jsonld/rel2.h5"), base), expected("base/rel2.jsonld"));
}

/// A list whose first element is the empty list: Titanium removes the list
/// node and then asks it for its id; the reference's export fails, and so does ours.
#[test]
fn a_list_holding_the_empty_list_fails_as_the_reference_fails() {
    let bg = BeakGraph::open(testdata("export/jsonld/emptyinlist.h5")).unwrap();
    let e = write_jsonld(&bg, Vec::new(), None).unwrap_err().to_string();
    assert!(e.contains("Exception while writing JSON-LD 1.1"), "{e}");
}

#[test]
fn triple_terms_are_refused() {
    let bg = BeakGraph::open(testdata("export/quads.h5")).unwrap();
    let e = write_jsonld(&bg, Vec::new(), None).unwrap_err().to_string();
    assert!(e.contains("JSON-LD cannot represent RDF 1.2 triple terms"), "{e}");
}
