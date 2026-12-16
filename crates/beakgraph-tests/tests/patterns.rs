//! Every access path of SPEC §8.5: a pattern answered from the indexes
//! returns exactly the quads a scan of the whole graph, filtered, returns.

use std::path::PathBuf;

use beakgraph::{BeakGraph, QuadIds};

fn open(name: &str) -> BeakGraph {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../testdata").join(name);
    BeakGraph::open(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()))
}

fn check(bg: &BeakGraph, all: &[QuadIds], g: u64, s: Option<u64>, p: Option<u64>, o: Option<u64>) -> usize {
    let mut expected: Vec<QuadIds> = all
        .iter()
        .filter(|q| {
            q.graph == g && s.is_none_or(|s| q.subject == s) && p.is_none_or(|p| q.predicate == p) && o.is_none_or(|o| q.object == o)
        })
        .copied()
        .collect();
    let mut found: Vec<QuadIds> = bg.quad_ids(g, s, p, o).map(Result::unwrap).collect();
    // GPOS answers in its own order.
    expected.sort();
    found.sort();
    assert_eq!(found, expected, "pattern g={g} s={s:?} p={p:?} o={o:?}");
    // The same rows, counted off the index.
    assert_eq!(bg.count_ids(Some(g), s, p, o).unwrap(), found.len() as u64, "count g={g} s={s:?} p={p:?} o={o:?}");
    found.len()
}

fn every_shape(name: &str, sample_every: usize) {
    let bg = open(name);
    let all: Vec<QuadIds> = bg.all_quad_ids().map(Result::unwrap).collect();
    assert!(!all.is_empty());
    let d = bg.dictionary();
    let mut matched = 0;
    for q in all.iter().step_by(sample_every) {
        for mask in 0..8u32 {
            let s = (mask & 1 != 0).then_some(q.subject);
            let p = (mask & 2 != 0).then_some(q.predicate);
            let o = (mask & 4 != 0).then_some(q.object);
            matched += check(&bg, &all, q.graph, s, p, o);
        }
        // Ids that are in the dictionary but not in this place: mostly misses.
        let other_s = 1 + (q.subject * 7919) % d.num_entities();
        let other_o = 1 + (q.object * 104729) % d.num_objects();
        let other_p = 1 + q.predicate % d.num_predicates();
        check(&bg, &all, q.graph, Some(other_s), Some(q.predicate), None);
        check(&bg, &all, q.graph, Some(q.subject), Some(other_p), Some(q.object));
        check(&bg, &all, q.graph, None, Some(q.predicate), Some(other_o));
        check(&bg, &all, q.graph, None, None, Some(other_o));
        check(&bg, &all, q.graph, Some(other_s), None, Some(q.object));
    }
    assert!(matched > 0);
    // An entity that names no graph owns a dummy run, which matches nothing (SPEC §8.2).
    let graphs: Vec<u64> = bg.graph_ids().map(Result::unwrap).collect();
    for g in (1..=d.num_entities()).filter(|g| !graphs.contains(g)).take(50) {
        assert_eq!(bg.quad_ids(g, None, None, None).map(Result::unwrap).count(), 0, "entity {g} is not a graph");
        assert_eq!(bg.quad_ids(g, None, Some(1), None).map(Result::unwrap).count(), 0);
    }
    // Ids outside every space.
    assert_eq!(bg.quad_ids(0, None, None, None).map(Result::unwrap).count(), 0);
    assert_eq!(bg.quad_ids(d.num_entities() + 1, None, None, None).map(Result::unwrap).count(), 0);
    assert_eq!(bg.quad_ids(graphs[0], Some(d.num_entities() + 5), None, None).map(Result::unwrap).count(), 0);
    assert_eq!(bg.quad_ids(graphs[0], None, Some(d.num_predicates() + 1), None).map(Result::unwrap).count(), 0);
    assert_eq!(bg.quad_ids(graphs[0], None, None, Some(d.num_objects() + 1)).map(Result::unwrap).count(), 0);
    assert_eq!(bg.quad_ids(graphs[0], None, None, Some(0)).map(Result::unwrap).count(), 0);
}

#[test]
fn appendix_a() {
    every_shape("appendix_a/appendixA.h5", 1);
}

#[test]
fn rich_fixture() {
    every_shape("rich/rich.zarr.zip", 1);
}

#[test]
fn generated() {
    every_shape("gen/gen.h5", 97);
}

#[test]
fn appendix_a_gspo_decode() {
    // SPEC A.4: the object run of (G1, S7 = ex:s1, P6 = ex:num) is 18..=24, ascending.
    let bg = open("appendix_a/appendixA.zarr");
    let objects: Vec<u64> = bg.quad_ids(1, Some(7), Some(6), None).map(Result::unwrap).map(|q| q.object).collect();
    assert_eq!(objects, [18, 19, 20, 21, 22, 23, 24]);
    let subjects: Vec<u64> = bg.quad_ids(1, None, None, None).map(Result::unwrap).map(|q| q.subject).collect();
    assert!(subjects.is_sorted());
    assert_eq!(bg.quad_ids(3, None, None, None).map(Result::unwrap).map(|q| q.subject).collect::<Vec<_>>(), [9]);
    assert_eq!(bg.quad_ids(5, None, None, None).map(Result::unwrap).map(|q| q.subject).collect::<Vec<_>>(), [8, 8]);
    assert_eq!(bg.dictionary().entity(1).unwrap().to_string(), "<urn:x-arq:DefaultGraph>");
    assert_eq!(bg.dictionary().entity(4).unwrap().to_string(), "<>");
    assert_eq!(bg.dictionary().entity(10).unwrap().to_string(), "<sib.png>");
    assert_eq!(bg.dictionary().object(22).unwrap().to_string(), "\"42\"^^<http://www.w3.org/2001/XMLSchema#int>");
    assert!(bg.dictionary().entity(11).is_err());
    assert!(bg.dictionary().object(29).is_err());
    assert!(bg.dictionary().object(0).is_err());
}
