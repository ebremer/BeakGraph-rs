//! The term order (SPEC §6) against the reference's own dictionaries: ids are
//! ranks, so the terms of every section of a store the reference built, read
//! in id order, must be strictly ascending under the order implemented here.

use std::cmp::Ordering;
use std::path::PathBuf;

use beakgraph::dict::IdSpace;
use beakgraph::order::TermOrder;
use beakgraph::{BeakGraph, Term};

fn open(name: &str) -> BeakGraph {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../testdata").join(name);
    BeakGraph::open(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()))
}

fn ascending(bg: &BeakGraph, space: IdSpace, ids: std::ops::RangeInclusive<u64>, what: &str) -> usize {
    let compare = |a: &Term, b: &Term| TermOrder::Fields.compare(a, b);
    let mut previous: Option<Term> = None;
    let mut checked = 0;
    for id in ids {
        let term = bg.dictionary().term(space, id).unwrap_or_else(|e| panic!("{what} {id}: {e}"));
        if let Some(p) = &previous {
            assert_eq!(compare(p, &term), Ordering::Less, "{what}: id {} = {p} must sort before id {id} = {term}", id - 1);
            assert_eq!(compare(&term, p), Ordering::Greater, "{what}: id {id} = {term} must sort after id {} = {p}", id - 1);
        }
        previous = Some(term);
        checked += 1;
    }
    checked
}

fn check(name: &str) -> usize {
    let bg = open(name);
    let d = bg.dictionary();
    ascending(&bg, IdSpace::Entity, 1..=d.num_entities(), &format!("{name} entities"))
        + ascending(&bg, IdSpace::Predicate, 1..=d.num_predicates(), &format!("{name} predicates"))
        // The object space is the entities and then the literals section: sorted as one (SPEC §7.1).
        + ascending(&bg, IdSpace::Object, 1..=d.num_objects(), &format!("{name} objects"))
}

#[test]
fn appendix_a() {
    assert_eq!(check("appendix_a/appendixA.h5"), 10 + 10 + 28);
}

#[test]
fn rich_fixture() {
    // Every value space, the temporal traps, value-equal numbers across
    // datatypes, triple terms and sequences.
    assert!(check("rich/rich.h5") > 200);
}

#[test]
fn generated() {
    assert!(check("gen/gen.h5") > 30_000);
}

#[test]
fn stress() {
    // Some 5,800 literals on the edges of every value space (testdata/stress/gen_stress.py),
    // in the order the reference sorted them.
    assert!(check("stress/stress.h5") > 5_000);
}

#[test]
fn stress_one_timezone() {
    // xsd:time and the g* kinds that wrap around a day, a month or a year, all
    // in one timezone that is not UTC: the JDK compares their fields as they stand.
    assert!(check("stress/stress_tz.h5") > 300);
}
