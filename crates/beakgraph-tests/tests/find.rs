//! Finding quads by their terms, counting them off the index, and the base a
//! store is served from: a pattern of terms returns exactly what a filter
//! over every quad returns, and is counted exactly; with a base, the store
//! gives out what the reference's `-export -base` gives out, and every term
//! it gives out finds its quad again.

use std::path::PathBuf;

use beakgraph::term::{DEFAULT_GRAPH, DEFAULT_GRAPH_NODE};
use beakgraph::{BeakGraph, Literal, Quad, Term};

fn open(name: &str) -> BeakGraph {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../testdata").join(name);
    BeakGraph::open(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()))
}

fn all_quads(bg: &BeakGraph) -> Vec<Quad> {
    bg.quads_matching(None, None, None, None).unwrap().collect::<beakgraph::Result<_>>().unwrap()
}

fn matching(bg: &BeakGraph, g: Option<&Term>, s: Option<&Term>, p: Option<&Term>, o: Option<&Term>) -> Vec<Quad> {
    bg.quads_matching(g, s, p, o).unwrap().collect::<beakgraph::Result<_>>().unwrap()
}

/// Every one of the 16 shapes of a pattern, bound to the terms of sampled
/// quads: the quads found are those a filter keeps, and the count is theirs.
fn every_shape(bg: &BeakGraph, sample_every: usize) {
    let all = all_quads(bg);
    assert!(!all.is_empty());
    assert_eq!(bg.count(None, None, None, None).unwrap(), all.len() as u64);
    let key = |q: &Quad| q.to_string();
    for q in all.iter().step_by(sample_every) {
        for mask in 0..16u32 {
            let g = (mask & 1 != 0).then_some(&q.graph);
            let s = (mask & 2 != 0).then_some(&q.subject);
            let p = (mask & 4 != 0).then_some(&q.predicate);
            let o = (mask & 8 != 0).then_some(&q.object);
            let mut expected: Vec<&Quad> = all
                .iter()
                .filter(|x| {
                    g.is_none_or(|g| &x.graph == g)
                        && s.is_none_or(|s| &x.subject == s)
                        && p.is_none_or(|p| &x.predicate == p)
                        && o.is_none_or(|o| &x.object == o)
                })
                .collect();
            let mut found = matching(bg, g, s, p, o);
            // GPOS answers in its own order.
            expected.sort_by_cached_key(|q| key(q));
            found.sort_by_cached_key(key);
            assert_eq!(found.iter().collect::<Vec<_>>(), expected, "pattern {mask:04b} of {q}");
            assert_eq!(bg.count(g, s, p, o).unwrap(), expected.len() as u64, "count {mask:04b} of {q}");
        }
    }
}

#[test]
fn every_pattern_shape() {
    every_shape(&open("appendix_a/appendixA.h5"), 1);
    every_shape(&open("rich/rich.zarr"), 1);
    every_shape(&open("export/quads.h5"), 1);
    every_shape(&open("gen/gen.h5"), 4001);
}

#[test]
fn terms_the_store_does_not_hold() {
    let bg = open("export/quads.h5");
    let absent = Term::iri("http://ex/absent");
    for pattern in [
        [Some(&absent), None, None, None],
        [None, Some(&absent), None, None],
        [None, None, Some(&absent), None],
        [None, None, None, Some(&absent)],
    ] {
        let [g, s, p, o] = pattern;
        assert_eq!(matching(&bg, g, s, p, o).len(), 0);
        assert_eq!(bg.count(g, s, p, o).unwrap(), 0);
    }
    // In the store, but not in this position: a literal as a subject, an object IRI as a predicate.
    let literal: Term = Literal::simple("plain").into();
    assert_eq!(bg.count(None, Some(&literal), None, None).unwrap(), 0);
    assert_eq!(bg.count(None, None, Some(&Term::iri("http://ex/o1")), None).unwrap(), 0);
    // A subject that is no graph.
    assert_eq!(bg.count(Some(&Term::iri("http://ex/s1")), None, None, None).unwrap(), 0);
    // A number is looked up as written: the store holds "1"^^xsd:integer, not "01".
    let one = |lexical: &str| Term::from(Literal::typed(lexical, "http://www.w3.org/2001/XMLSchema#integer"));
    assert_eq!(bg.count(None, None, None, Some(&one("1"))).unwrap(), 1);
    assert_eq!(bg.count(None, None, None, Some(&one("01"))).unwrap(), 0);
}

#[test]
fn the_default_graph_by_either_sentinel() {
    let bg = open("export/quads.h5");
    let by_name = matching(&bg, Some(&Term::iri(DEFAULT_GRAPH)), None, None, None);
    assert_eq!(by_name.len(), 6);
    assert!(by_name.iter().all(|q| q.graph.is_default_graph()));
    assert_eq!(matching(&bg, Some(&Term::iri(DEFAULT_GRAPH_NODE)), None, None, None), by_name);
}

#[test]
fn counts_read_off_the_index() {
    for name in ["gen/gen.h5", "export/quads.h5", "rich/rich.h5"] {
        let bg = open(name);
        for g in bg.graph_ids().map(Result::unwrap) {
            let quads: Vec<_> = bg.quad_ids(g, None, None, None).map(Result::unwrap).collect();
            let mut subjects: Vec<u64> = quads.iter().map(|q| q.subject).collect();
            subjects.dedup();
            assert_eq!(bg.distinct_subjects(g).unwrap(), subjects.len() as u64, "{name} graph {g}");
            let mut by_predicate = std::collections::BTreeMap::new();
            for q in &quads {
                *by_predicate.entry(q.predicate).or_insert(0u64) += 1;
            }
            assert_eq!(bg.distinct_predicates(g).unwrap(), by_predicate.len() as u64, "{name} graph {g}");
            assert_eq!(bg.quads_by_predicate(g).map(Result::unwrap).collect::<Vec<_>>(), by_predicate.into_iter().collect::<Vec<_>>());
            assert_eq!(bg.count_ids(Some(g), None, None, None).unwrap(), quads.len() as u64);
        }
        // An entity that names no graph, and no id at all.
        let graphs: Vec<u64> = bg.graph_ids().map(Result::unwrap).collect();
        if let Some(g) = (1..=bg.dictionary().num_entities()).find(|g| !graphs.contains(g)) {
            assert_eq!(
                (bg.distinct_subjects(g).unwrap(), bg.distinct_predicates(g).unwrap(), bg.count_ids(Some(g), None, None, None).unwrap()),
                (0, 0, 0)
            );
            assert_eq!(bg.quads_by_predicate(g).map(Result::unwrap).count(), 0);
        }
        assert_eq!(bg.count_ids(Some(0), None, None, None).unwrap(), 0);
    }
}

#[test]
fn a_base_resolves_what_goes_out() {
    // What the reference's -export NQ -base gives out, the store gives out
    // with that base: the same quads in the same order, every relative IRI
    // resolved - terms, datatypes, inside triple terms and sequences.
    let base = "http://example.org/base/dir/doc.trig";
    let bg = open("rich/rich.h5").with_base(base).unwrap();
    assert_eq!(bg.base(), Some(base));
    let lines: Vec<String> = all_quads(&bg)
        .iter()
        .map(|q| {
            let graph = if q.graph.is_default_graph() { String::new() } else { format!(" {}", q.graph) };
            format!("{} {} {}{graph} .", q.subject, q.predicate, q.object)
        })
        .collect();
    let expected = std::fs::read_to_string(PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../testdata/rich/rich.nq")).unwrap();
    assert_eq!(lines, expected.lines().collect::<Vec<_>>());
    // Without a base, the stored relative forms.
    let plain = open("rich/rich.h5");
    assert!(all_quads(&plain).iter().any(|q| q.subject == Term::iri("")));
    assert!(plain.graphs().all(|g| g.is_ok()));
}

#[test]
fn a_base_finds_what_comes_in() {
    // Every quad the based store gives out finds itself again, each term
    // bound by its absolute form, and only itself.
    for (name, base) in [("rich/rich.h5", "http://example.org/base/dir/doc.trig"), ("export/triples.h5", "http://example.org/base/doc")] {
        let bg = open(name).with_base(base).unwrap();
        for q in all_quads(&bg) {
            let found = matching(&bg, Some(&q.graph), Some(&q.subject), Some(&q.predicate), Some(&q.object));
            assert_eq!(found, std::slice::from_ref(&q), "{name}: {q}");
            assert_eq!(bg.count(Some(&q.graph), Some(&q.subject), Some(&q.predicate), Some(&q.object)).unwrap(), 1);
        }
    }
    let bg = open("export/triples.h5").with_base("http://example.org/base/doc").unwrap();
    let iri = |i: &str| Term::iri(i);
    // The document itself, stored as <>; its fragment; a parent's child; a relative predicate.
    assert_eq!(bg.count(None, Some(&iri("http://example.org/base/doc")), None, None).unwrap(), 3);
    assert_eq!(bg.count(None, None, None, Some(&iri("http://example.org/base/doc#frag"))).unwrap(), 1);
    assert_eq!(bg.count(None, None, None, Some(&iri("http://example.org/up"))).unwrap(), 1);
    assert_eq!(bg.count(None, None, Some(&iri("http://example.org/base/relp")), None).unwrap(), 1);
    // A literal whose datatype is stored relative.
    let typed: Term = Literal::typed("u", "http://example.org/base/relType").into();
    assert_eq!(bg.count(None, None, None, Some(&typed)).unwrap(), 1);
    // The stored relative form is still found as it is.
    assert_eq!(bg.count(None, Some(&iri("")), None, None).unwrap(), 3);
    // An IRI under the base that names nothing stays a miss.
    assert_eq!(bg.count(None, Some(&iri("http://example.org/base/other")), None, None).unwrap(), 0);
    // Another base: the same relative IRIs are other resources.
    let elsewhere = open("export/triples.h5").with_base("http://other.org/x/y").unwrap();
    assert_eq!(elsewhere.count(None, Some(&iri("http://example.org/base/doc")), None, None).unwrap(), 0);
    assert_eq!(elsewhere.count(None, Some(&iri("http://other.org/x/y")), None, None).unwrap(), 3);
}

#[test]
fn a_base_must_be_absolute() {
    let mut bg = open("appendix_a/appendixA.h5");
    assert!(bg.set_base(Some("relative/doc")).is_err());
    assert!(bg.set_base(Some("http://exa mple.org/")).is_err());
    assert_eq!(bg.base(), None);
    bg.set_base(Some("http://example.org/base/doc")).unwrap();
    bg.set_base(None).unwrap();
    assert_eq!(bg.base(), None);
}

#[cfg(feature = "oxrdf")]
#[test]
fn quads_to_oxrdf_and_back() {
    // Every quad but those with a sequence, which oxrdf has no term for; the
    // language tags come back in the case the store keeps, so a quad that
    // went out finds itself again.
    let bg = open("rich/rich.h5").with_base("http://example.org/base/dir/doc.trig").unwrap();
    let mut converted = 0;
    for q in all_quads(&bg) {
        match q.to_oxrdf() {
            Ok(ox) => {
                let back = Quad::from_oxrdf(&ox);
                assert_eq!(back, q, "{ox}");
                assert_eq!(bg.count(Some(&back.graph), Some(&back.subject), Some(&back.predicate), Some(&back.object)).unwrap(), 1);
                converted += 1;
            }
            Err(e) => assert!(matches!(q.object, Term::Sequence(_)), "{q}: {e}"),
        }
    }
    assert_eq!(converted, 141);
    // Without a base, a relative IRI has no oxrdf form.
    let plain = open("rich/rich.h5");
    assert!(all_quads(&plain).iter().any(|q| q.to_oxrdf().is_err() && !matches!(q.object, Term::Sequence(_))));
}

/// The numbers from one value to another are one range of ids, every number
/// of a value within it and none outside, whatever their datatypes.
#[test]
fn numbers_within_a_range_of_values() {
    use beakgraph::dict::IdSpace;
    use beakgraph::index::Bound;
    use beakgraph::order::number::Number;
    use beakgraph::order::{Value, value_of};
    use num_bigint::BigInt;

    for store in ["gen/gen.h5", "rich/rich.h5", "sparql/sq.h5"] {
        let bg = open(store);
        let d = bg.dictionary();
        let number = |id: u64| match d.term(IdSpace::Object, id).unwrap() {
            Term::Literal(l) => match value_of(&l) {
                Value::Number(n) => Some(n),
                _ => None,
            },
            _ => None,
        };
        let all: Vec<(u64, Number)> = (d.num_entities() + 1..=d.num_objects()).filter_map(|id| number(id).map(|n| (id, n))).collect();
        let edges = [
            None,
            Some(Number::NegInf),
            Some(Number::Int(BigInt::from(0))),
            Some(Number::Int(BigInt::from(42))),
            Some(Number::Bin(-0.5)),
            Some(Number::Bin(1.5)),
            Some(Number::Dec { unscaled: BigInt::from(12345), scale: 2 }),
            Some(Number::Bin(1e300)),
            Some(Number::PosInf),
        ];
        for low in &edges {
            for high in &edges {
                let range = d.numbers_within(low.as_ref(), high.as_ref()).unwrap();
                let inside = |n: &Number| {
                    low.as_ref().is_none_or(|l| n.exact_cmp(l) != std::cmp::Ordering::Less)
                        && high.as_ref().is_none_or(|h| n.exact_cmp(h) != std::cmp::Ordering::Greater)
                };
                let want: Vec<u64> = all.iter().filter(|(_, n)| inside(n)).map(|(id, _)| *id).collect();
                let got: Vec<u64> = range.clone().collect();
                assert_eq!(got, want, "{store}: numbers from {low:?} to {high:?}");
            }
        }
        // As a range of objects under a predicate: the rows whose objects are those numbers.
        let ids: Vec<u64> = all.iter().map(|(id, _)| *id).collect();
        if let (Some(&first), Some(&last)) = (ids.first(), ids.last()) {
            for g in bg.graph_ids().map(Result::unwrap) {
                let within: Vec<_> = bg.quad_ids_within(g, None, None, Bound::Within(first, last)).map(Result::unwrap).collect();
                let filtered: Vec<_> = bg.quad_ids(g, None, None, None).map(Result::unwrap).filter(|q| ids.contains(&q.object)).collect();
                let mut a = within.clone();
                let mut b = filtered.clone();
                a.sort();
                b.sort();
                assert_eq!(a, b, "{store}: graph {g}");
            }
        }
    }
}
