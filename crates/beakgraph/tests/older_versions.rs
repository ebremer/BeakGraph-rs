//! Stores in the layout of format versions 3 to 5 (SPECIFICATIONS.md §4.1),
//! whose id sequences - the indexes' `S<c>` (§8.1) and the role lists
//! `graphs`, `subjects` and `objects` (§7.8) - are one width for all (§5.1),
//! not yet cut into blocks (§5.1a, version 6). `testdata/v3-v5/make.py` wrote
//! them from the reference's stores, as version 6 changed only that encoding;
//! the reference verifies them, and exports each as it exports the store it
//! was made from.

use std::path::{Path, PathBuf};

use beakgraph::BeakGraph;
use beakgraph::container::{Attr, Store};
use beakgraph::export::write_lines;
use beakgraph::verify::verify;

fn testdata(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../testdata").join(name)
}

fn nquads(store: &Path) -> String {
    let bg = BeakGraph::open(store).unwrap_or_else(|e| panic!("{}: {e}", store.display()));
    let mut out = Vec::new();
    write_lines(&bg, &mut out, true, Some("http://example.org/base/doc")).unwrap();
    String::from_utf8(out).unwrap()
}

fn ids(list: impl Iterator<Item = beakgraph::Result<u64>>) -> Vec<u64> {
    list.collect::<beakgraph::Result<Vec<u64>>>().unwrap()
}

/// Each store of version 3, 4 and 5, with the version-6 or -7 store it was
/// made from: no base direction and no triple term; base directions (v4);
/// triple terms and a graph named by a blank node (v5).
const STORES: [(&str, &str, i64); 3] =
    [("v3-v5/gen-v3.h5", "gen/gen.h5", 3), ("v3-v5/appendixA-v4.h5", "appendix_a/appendixA.h5", 4), ("v3-v5/sq-v5.h5", "sparql/sq.h5", 5)];

#[test]
fn the_fixtures_are_single_width_and_of_their_version() {
    for (older, _, version) in STORES {
        let store = Store::open(&testdata(older)).unwrap();
        let bg = store.store_group().unwrap();
        assert!(matches!(bg.attrs().get("formatVersion"), Some(Attr::Int(v)) if *v == version), "{older}");
        let dictionary = bg.group("dictionary").unwrap();
        for (group, names) in [(dictionary, ["graphs", "subjects", "objects"]), (bg.group("GSPO").unwrap(), ["Ss", "Sp", "So"])] {
            for name in names {
                let array = group.array(name).unwrap_or_else(|| panic!("{older}: {name}"));
                assert!(!array.has_attr("blockEntries") && group.array(&format!("{name}_blocks")).is_none(), "{older}: {name}");
            }
        }
    }
}

#[test]
fn single_width_id_sequences_read_as_blocks_do() {
    for (older, newer, version) in STORES {
        let (older, newer) = (testdata(older), testdata(newer));
        assert_eq!(nquads(&older), nquads(&newer), "{}", older.display());
        let (a, b) = (BeakGraph::open(&older).unwrap(), BeakGraph::open(&newer).unwrap());
        assert_eq!(a.format_version() as i64, version);
        // The role lists, entry for entry.
        assert_eq!(ids(a.graph_ids()), ids(b.graph_ids()), "{}: graphs", older.display());
        assert_eq!(ids(a.subject_ids()), ids(b.subject_ids()), "{}: subjects", older.display());
        assert_eq!(ids(a.object_ids()), ids(b.object_ids()), "{}: objects", older.display());
        assert_eq!(a.distinct_objects(), b.distinct_objects());
        let verdict = verify(&older, true);
        assert!(verdict.ok(), "{}: {:?}", older.display(), verdict.problems);
        assert_eq!(verdict.format_version, Some(version as u32));
    }
}
