//! Lookups by ids find what a filter of every quad finds, whatever the order
//! they are asked in: a thread's lookups in an index start where its last one
//! went when the id is no smaller (the index's cursor), and ids that rise,
//! fall, repeat, are absent, or move between graphs and runs must find the
//! same rows as a lookup made afresh.

use std::collections::BTreeSet;
use std::path::PathBuf;

use beakgraph::{BeakGraph, QuadIds};

fn testdata(path: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../testdata").join(path)
}

/// A pattern of ids: the graph, then subject, predicate and object, `None` a variable.
type Pattern = (u64, Option<u64>, Option<u64>, Option<u64>);

fn by_filter(all: &[QuadIds], (g, s, p, o): Pattern) -> BTreeSet<QuadIds> {
    all.iter()
        .filter(|q| {
            q.graph == g && s.is_none_or(|s| q.subject == s) && p.is_none_or(|p| q.predicate == p) && o.is_none_or(|o| q.object == o)
        })
        .copied()
        .collect()
}

fn by_lookup(bg: &BeakGraph, (g, s, p, o): Pattern) -> BTreeSet<QuadIds> {
    bg.quad_ids(g, s, p, o).collect::<Result<_, _>>().unwrap()
}

/// A permutation of `0..n` that is neither rising nor falling.
fn scrambled(n: usize) -> Vec<usize> {
    let mut order: Vec<usize> = (0..n).collect();
    let mut x: u64 = 0x2545_f491_4f6c_dd1d;
    for i in (1..n).rev() {
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        order.swap(i, (x % (i as u64 + 1)) as usize);
    }
    order
}

fn check(store: &str) {
    let bg = BeakGraph::open(testdata(store)).unwrap();
    let all: Vec<QuadIds> = bg.all_quad_ids().collect::<Result<_, _>>().unwrap();
    assert!(!all.is_empty(), "{store}");
    // Every shape with something bound, from the quads themselves (every 7th) and ids next to theirs, which may be
    // absent or in another run.
    let shapes: [fn(&QuadIds, u64) -> Pattern; 7] = [
        |q, d| (q.graph, Some(q.subject + d), None, None),
        |q, d| (q.graph, Some(q.subject), Some(q.predicate + d), None),
        |q, d| (q.graph, Some(q.subject), Some(q.predicate), Some(q.object + d)),
        |q, d| (q.graph, None, Some(q.predicate + d), None),
        |q, d| (q.graph, None, Some(q.predicate), Some(q.object + d)),
        |q, d| (q.graph, None, None, Some(q.object + d)),
        |q, d| (q.graph, Some(q.subject + d), None, Some(q.object)),
    ];
    let mut failures = Vec::new();
    for (k, shape) in shapes.iter().enumerate() {
        let mut patterns: Vec<Pattern> = Vec::new();
        for (i, q) in all.iter().enumerate().step_by(7) {
            patterns.push(shape(q, 0));
            if i % 3 == 0 {
                patterns.push(shape(q, 1));
            }
        }
        patterns.sort_unstable();
        let rising = patterns.clone();
        let falling: Vec<Pattern> = patterns.iter().rev().copied().collect();
        let mixed: Vec<Pattern> = scrambled(patterns.len()).into_iter().map(|i| patterns[i]).collect();
        // Each twice in a row, then the rising ones again with a falling one between each two.
        let repeated: Vec<Pattern> = patterns.iter().flat_map(|p| [*p, *p]).collect();
        let zigzag: Vec<Pattern> = rising.iter().zip(falling.iter()).flat_map(|(a, b)| [*a, *b]).collect();
        for (name, order) in [("rising", rising), ("falling", falling), ("mixed", mixed), ("repeated", repeated), ("zigzag", zigzag)] {
            for p in order {
                let (expected, found) = (by_filter(&all, p), by_lookup(&bg, p));
                if expected != found {
                    failures.push(format!("{store}, shape {k}, {name}: {p:?}: {} expected, {} found", expected.len(), found.len()));
                    break;
                }
            }
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

#[test]
fn lookups_in_any_order_find_what_a_filter_finds() {
    check("gen/gen.h5");
    check("rich/rich.h5");
}
