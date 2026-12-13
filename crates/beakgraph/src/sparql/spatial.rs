//! `geof:sfIntersects` seeded from the spatial index, as the reference's
//! `PatternMatchBG` and `SpatialIndexIterator` seed it.
//!
//! Where a filter has a conjunct `geof:sfIntersects(?w, "<wkt>"^^geo:wktLiteral)`
//! and the basic graph pattern under it has a triple `?s ?p ?w`, a triple
//! `?s <urn:x-beakgraph:spatial#n> <urn:x-beakgraph:fast>` is added beside it,
//! which the dataset answers with the subjects whose stored cells overlap the
//! region's cover at some scale - a superset of those whose geometry meets
//! the region, since two boxes that overlap share a cell at every scale. The
//! filter stays, and decides; the triple only spares it every other
//! geometry. Only in a store with the index, and not under `GRAPH`.

use oxrdf::{Literal, NamedNode, Variable};
use spargebra::Query;
use spargebra::algebra::{Expression, Function, GraphPattern};
use spargebra::term::{NamedNodePattern, TermPattern, TriplePattern};

use crate::index::Bound;
use crate::spatial::{self, HILBERT_CELL, MAX_INDEX_SCALE, SF_INTERSECTS, SPATIAL_GRAPH, WKT_LITERAL};
use crate::{BeakGraph, Result, Term};

/// The reserved predicate of a seeded pattern: `NS` and the region's index.
pub(super) const NS: &str = "urn:x-beakgraph:spatial#";

/// The most a region's cover is cut into before it is one range (`MAX_QUERY_RANGES`).
const MAX_QUERY_RANGES: usize = 256;
/// The largest box perimeter covered cell by cell (`PERIMETER_BUDGET`).
const PERIMETER_BUDGET: u64 = 1 << 14;

/// Whether the store has the index the seeding reads (`isAvailable`).
pub(super) fn available(bg: &BeakGraph) -> bool {
    let d = bg.dictionary();
    let has = |space, iri: String| d.locate(space, &Term::iri(iri)).ok().flatten().is_some();
    has(crate::dict::IdSpace::Entity, SPATIAL_GRAPH.to_owned())
        && (0..=MAX_INDEX_SCALE).any(|s| has(crate::dict::IdSpace::Predicate, format!("{HILBERT_CELL}{s}")))
}

/// Adds the seeded patterns to `query`; the regions, by index.
pub(super) fn query(query: &mut Query) -> Vec<String> {
    let mut regions = Vec::new();
    match query {
        Query::Select { pattern, .. } | Query::Construct { pattern, .. } | Query::Describe { pattern, .. } | Query::Ask { pattern, .. } => {
            pattern_seeded(pattern, &mut regions)
        }
    }
    regions
}

/// `geof:sfIntersects(?w, "<wkt>"^^geo:wktLiteral)` among the conjuncts of `e`.
fn conjuncts<'e>(e: &'e Expression, out: &mut Vec<(&'e Variable, &'e Literal)>) {
    match e {
        Expression::And(a, b) => {
            conjuncts(a, out);
            conjuncts(b, out);
        }
        Expression::FunctionCall(Function::Custom(f), args) if f.as_str() == SF_INTERSECTS => {
            if let [Expression::Variable(w), Expression::Literal(l)] = args.as_slice() {
                if l.datatype().as_str() == WKT_LITERAL {
                    out.push((w, l));
                }
            }
        }
        _ => {}
    }
}

fn pattern_seeded(p: &mut GraphPattern, regions: &mut Vec<String>) {
    match p {
        GraphPattern::Filter { expr, inner } => {
            let mut found = Vec::new();
            conjuncts(expr, &mut found);
            if let GraphPattern::Bgp { patterns } = &mut **inner {
                for (w, region) in found {
                    let subject = patterns.iter().find_map(|t| match (&t.subject, &t.object) {
                        (s @ (TermPattern::Variable(_) | TermPattern::BlankNode(_)), TermPattern::Variable(o)) if o == w => Some(s.clone()),
                        _ => None,
                    });
                    if let Some(subject) = subject {
                        let n = regions.len();
                        regions.push(region.value().to_owned());
                        patterns.push(TriplePattern {
                            subject,
                            predicate: NamedNodePattern::NamedNode(NamedNode::new_unchecked(format!("{NS}{n}"))),
                            object: TermPattern::NamedNode(NamedNode::new_unchecked(super::fast::FAST_UNIT)),
                        });
                    }
                }
            }
            pattern_seeded(inner, regions);
        }
        // Not under GRAPH: a seeded pattern answers in the default graph.
        GraphPattern::Graph { .. } => {}
        GraphPattern::Join { left, right }
        | GraphPattern::LeftJoin { left, right, .. }
        | GraphPattern::Union { left, right }
        | GraphPattern::Minus { left, right }
        | GraphPattern::Lateral { left, right } => {
            pattern_seeded(left, regions);
            pattern_seeded(right, regions);
        }
        GraphPattern::Extend { inner, .. }
        | GraphPattern::OrderBy { inner, .. }
        | GraphPattern::Project { inner, .. }
        | GraphPattern::Distinct { inner }
        | GraphPattern::Reduced { inner }
        | GraphPattern::Slice { inner, .. }
        | GraphPattern::Group { inner, .. }
        | GraphPattern::Service { inner, .. } => pattern_seeded(inner, regions),
        _ => {}
    }
}

/// The Hilbert ranges covering the cell box `lo`..`hi`, merged and capped
/// (`SpatialIndexIterator.coverRanges`): a box past the perimeter budget is
/// covered on the curve of its 2^k blocks, each block range scaled back.
pub(super) fn cover_ranges(lo: [u64; 2], hi: [u64; 2]) -> Vec<(u64, u64)> {
    let (mut l, mut h, mut k) = (lo, hi, 0u32);
    while 2 * ((h[0] - l[0] + 1) + (h[1] - l[1] + 1)) > PERIMETER_BUDGET {
        k += 1;
        l = [l[0] >> 1, l[1] >> 1];
        h = [h[0] >> 1, h[1] >> 1];
    }
    let mut ranges: Vec<(u64, u64)> = spatial::hilbert::Curve::new(31 - k)
        .query(l, h)
        .into_iter()
        .map(|(a, b)| if k == 0 { (a, b) } else { (a << (2 * k), ((b + 1) << (2 * k)) - 1) })
        .collect();
    ranges.sort_by_key(|r| r.0);
    let mut merged: Vec<(u64, u64)> = Vec::new();
    for r in ranges {
        match merged.last_mut() {
            Some(last) if r.0 <= last.1 + 1 => last.1 = last.1.max(r.1),
            _ => merged.push(r),
        }
    }
    if merged.len() > MAX_QUERY_RANGES {
        merged = vec![(merged[0].0, merged[merged.len() - 1].1)];
    }
    merged
}

/// The entity ids of the subjects whose stored cells overlap the cover of
/// `region` at some scale (`collectCandidates`), each once, in the order found.
pub(super) fn candidates(bg: &BeakGraph, region: &str) -> Result<Vec<u64>> {
    let d = bg.dictionary();
    let Some(graph) = d.locate(crate::dict::IdSpace::Entity, &Term::iri(SPATIAL_GRAPH))? else { return Ok(Vec::new()) };
    let Some(g) = spatial::wkt::read(spatial::strip_crs(region)).filter(|g| !g.is_empty()) else { return Ok(Vec::new()) };
    let Some(env) = spatial::geometry::envelope(&g) else { return Ok(Vec::new()) };
    let (min, max) = ([spatial::snap(env.min_x), spatial::snap(env.min_y)], [spatial::snap(env.max_x), spatial::snap(env.max_y)]);
    let mut found = indexmap::IndexSet::new();
    for s in 0..=MAX_INDEX_SCALE {
        let Some(pid) = d.locate(crate::dict::IdSpace::Predicate, &Term::iri(format!("{HILBERT_CELL}{s}")))? else { continue };
        for (low, high) in cover_ranges([min[0] >> s, min[1] >> s], [max[0] >> s, max[1] >> s]) {
            let number = |v: u64| crate::order::number::Number::Int(v.into());
            let ids = d.numbers_within(Some(&number(low)), Some(&number(high)))?;
            if ids.is_empty() {
                continue;
            }
            for q in bg.quad_ids_within(graph, None, Some(pid), Bound::Within(ids.start, ids.end - 1)) {
                found.insert(q?.subject);
            }
        }
    }
    Ok(found.into_iter().collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_cover_holds_the_box_s_cells() {
        let c = spatial::hilbert::Curve::new(31);
        let ranges = cover_ranges([3, 4], [10, 7]);
        for x in 3..=10 {
            for y in 4..=7 {
                let i = c.index(x, y);
                assert!(ranges.iter().any(|&(l, h)| l <= i && i <= h), "({x}, {y})");
            }
        }
        // A box past the budget is covered by blocks: a superset, in few ranges.
        let wide = cover_ranges([0, 0], [100_000, 3]);
        assert!(wide.len() <= MAX_QUERY_RANGES);
        assert!(wide.iter().any(|&(l, h)| l <= c.index(99_999, 2) && c.index(99_999, 2) <= h));
    }
}
