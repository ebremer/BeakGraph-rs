//! The spatial index (SPEC §10.2, `-spatial`) and `geof:sfIntersects`.
//!
//! For each statement whose object is a `geo:wktLiteral`, a build writes
//! into the graph `urn:x-beakgraph:Spatial`, for the statement's subject,
//! the Hilbert cells that cover each part of the geometry: each part's
//! bounding box (a point's or a line's grown by half a unit), floored onto
//! the grid of `2^s` units and clamped into `[0, 2^31)`, at the smallest
//! scale `s` where the box spans at most 16 cells, each cell's index on the
//! curve of 31 bits a dimension as `hal:hilbertCell{s} "<index>"^^xsd:long`:
//! the reference's `SpatialAugmenter.addSpatialIndexCells`, cell for cell.
//! A geometry JTS cannot read gets none. For the reference's slide viewer
//! each part's pyramid is written too, and the grid tiles each level falls
//! in (`pyramid`).
//!
//! `geof:sfIntersects` answers whether two geometries share a point, in one
//! plane: a `<crs>` prefix is read off and compared, never transformed, as
//! the reference's `turbo.Intersects` does.

pub mod features;
pub mod geometry;
pub mod hilbert;
pub mod pyramid;
pub mod wkt;

use crate::term::{Literal, Quad, Term, XSD};

/// The datatype of a WKT literal.
pub const WKT_LITERAL: &str = "http://www.opengis.net/ont/geosparql#wktLiteral";
/// `geof:sfIntersects`.
pub const SF_INTERSECTS: &str = "http://www.opengis.net/def/function/geosparql/sfIntersects";
/// The graph the index is written in.
pub const SPATIAL_GRAPH: &str = "urn:x-beakgraph:Spatial";
/// The predicates of the cells, `hal:hilbertCell0` to `hal:hilbertCell30`.
pub const HILBERT_CELL: &str = "https://halcyon.is/ns/hilbertCell";
/// The most cells a part's cover spans: the scale grows until it is no more.
pub const MAX_INDEX_CELLS: u64 = 16;
/// The coarsest scale.
pub const MAX_INDEX_SCALE: u32 = 30;
/// The greatest coordinate the curve holds.
pub const MAX_COORD: i64 = (1 << 31) - 1;

/// The curve the cells are indices on: 31 bits a dimension.
pub fn curve() -> hilbert::Curve {
    hilbert::Curve::new(31)
}

/// The text without a leading `<crs-uri>` (`ImageTools.stripCrs`).
pub fn strip_crs(wkt: &str) -> &str {
    let t = wkt.trim();
    if t.starts_with('<') {
        if let Some(end) = t.find('>') {
            return t[end + 1..].trim();
        }
    }
    t
}

/// A coordinate floored and clamped into the curve's domain, as both the
/// writer and the query snap them (`HilbertSpace.clampToDomain((long) Math.floor(v))`).
pub fn snap(v: f64) -> u64 {
    (v.floor() as i64).clamp(0, MAX_COORD) as u64
}

/// The cells of a box at scale `s`: how many there are.
fn cell_count(min: [u64; 2], max: [u64; 2], s: u32) -> u64 {
    ((max[0] >> s) - (min[0] >> s) + 1).saturating_mul((max[1] >> s) - (min[1] >> s) + 1)
}

/// A WKT literal's parts (see [`geometry::parts`]); none for an empty
/// geometry or one JTS cannot read.
fn parts_of(lexical: &str) -> Vec<pyramid::Polygon> {
    let mut parts = Vec::new();
    if let Some(g) = wkt::read(strip_crs(lexical)).filter(|g| !g.is_empty()) {
        geometry::parts(&g, &mut parts);
    }
    parts
}

/// The cells covering a WKT literal's parts: per part, its scale and the
/// distinct cells (unsorted); empty for an empty geometry or one JTS cannot read.
pub fn cells(lexical: &str) -> Vec<(u32, Vec<u64>)> {
    cells_of(&parts_of(lexical))
}

fn cells_of(parts: &[pyramid::Polygon]) -> Vec<(u32, Vec<u64>)> {
    let c = curve();
    parts
        .iter()
        .filter_map(|p| geometry::Envelope::of(&p[0]))
        .map(|e| {
            let (min, max) = ([snap(e.min_x), snap(e.min_y)], [snap(e.max_x), snap(e.max_y)]);
            let mut s = 0;
            while s < MAX_INDEX_SCALE && cell_count(min, max, s) > MAX_INDEX_CELLS {
                s += 1;
            }
            let mut cells = Vec::new();
            for x in (min[0] >> s)..=(max[0] >> s) {
                for y in (min[1] >> s)..=(max[1] >> s) {
                    cells.push(c.index(x, y));
                }
            }
            cells.sort_unstable();
            cells.dedup();
            (s, cells)
        })
        .collect()
}

/// The quads a build derives from `quad` for the index: none unless its
/// object is a WKT literal.
pub fn index_quads(quad: &Quad) -> Vec<Quad> {
    let Term::Literal(l) = &quad.object else { return Vec::new() };
    if l.datatype() != WKT_LITERAL || l.language().is_some() {
        return Vec::new();
    }
    let graph = Term::iri(SPATIAL_GRAPH);
    let parts = parts_of(l.lexical());
    let mut out = Vec::new();
    for (s, cells) in cells_of(&parts) {
        let predicate = Term::iri(format!("{HILBERT_CELL}{s}"));
        for cell in cells {
            out.push(Quad {
                graph: graph.clone(),
                subject: quad.subject.clone(),
                predicate: predicate.clone(),
                object: Term::Literal(Literal::typed(cell.to_string(), format!("{XSD}long"))),
            });
        }
    }
    // The viewer's pyramid of each part, each level in the spatial graph and
    // in each tile it meets (`addSpatialScales`).
    for part in &parts {
        let Some(levels) = pyramid::pyramid(part) else { continue };
        for (s, level) in levels.iter().take(pyramid::WRITTEN_LEVELS).enumerate() {
            let predicate = Term::iri(format!("{AS_WKT}{s}"));
            let text = Term::Literal(Literal::typed(pyramid::polygon_wkt(level), WKT_LITERAL));
            for (x, y) in pyramid::tiles(level).unwrap_or_default() {
                out.push(Quad {
                    graph: Term::iri(format!("urn:x-beakgraph:grid:{s}:{x}:{y}")),
                    subject: quad.subject.clone(),
                    predicate: predicate.clone(),
                    object: text.clone(),
                });
            }
            out.push(Quad { graph: graph.clone(), subject: quad.subject.clone(), predicate, object: text });
        }
    }
    out
}

/// The predicates of a pyramid's levels, `hal:asWKT0` to `hal:asWKT14`.
pub const AS_WKT: &str = "https://halcyon.is/ns/asWKT";

/// A WKT literal's CRS, if it names one, and its geometry.
fn prepared(lexical: &str) -> Option<(Option<&str>, wkt::Geometry)> {
    let t = lexical.trim();
    let (crs, text) = match t.strip_prefix('<').and_then(|rest| rest.find('>').map(|end| (rest, end))) {
        Some((rest, end)) => (Some(rest[..end].trim()), rest[end + 1..].trim()),
        None => (None, t),
    };
    Some((crs, wkt::read(text)?))
}

/// `geof:sfIntersects` of two WKT literals' text: whether they share a
/// point; `None` (an error) when one cannot be read, or both name a CRS and
/// not the same.
///
/// ```
/// use beakgraph::spatial::sf_intersects;
///
/// assert_eq!(sf_intersects("POLYGON ((0 0, 2 0, 2 2, 0 2, 0 0))", "POINT (1 1)"), Some(true));
/// assert_eq!(sf_intersects("POINT (5 5)", "LINESTRING (0 0, 1 1)"), Some(false));
/// assert_eq!(sf_intersects("CIRCLE (0 0, 1)", "POINT (0 0)"), None); // not WKT
/// ```
pub fn sf_intersects(a: &str, b: &str) -> Option<bool> {
    let (crs_a, ga) = prepared(a)?;
    let (crs_b, gb) = prepared(b)?;
    if let (Some(x), Some(y)) = (crs_a, crs_b) {
        if x != y {
            return None;
        }
    }
    Some(geometry::intersects(&gb, &ga))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_part_s_cover_is_the_smallest_scale_of_at_most_sixteen_cells() {
        // A 2 x 2 box at scale 0: 4 cells; a wide one climbs scales.
        let small = cells("POLYGON ((10 10, 11 10, 11 11, 10 11, 10 10))");
        assert_eq!(small.len(), 1);
        assert_eq!(small[0].0, 0);
        assert_eq!(small[0].1.len(), 4);
        let wide = cells("POLYGON ((0 0, 1000 0, 1000 1000, 0 1000, 0 0))");
        assert!(wide[0].0 > 0 && wide[0].1.len() <= 16);
        // A point is a box of one unit about it: one cell, or up to four on a grid line.
        assert_eq!(cells("POINT (5.25 7.75)")[0].1.len(), 4);
        // Negative space clamps onto the axis cells.
        assert!(cells("POINT (-100 -100)")[0].1.contains(&curve().index(0, 0)));
        // Parts each: a multipolygon of two.
        assert_eq!(cells("MULTIPOLYGON (((0 0, 1 0, 1 1, 0 0)), ((100 100, 101 100, 101 101, 100 100)))").len(), 2);
        assert!(cells("POLYGON ((0 0, 1 0, 1 1, 0 1))").is_empty(), "unreadable");
        assert!(cells("<http://www.opengis.net/def/crs/OGC/1.3/CRS84> POINT (1 2)").len() == 1, "a CRS is read off");
    }

    #[test]
    fn crs_mismatch_is_an_error() {
        assert_eq!(sf_intersects("POINT (1 1)", "<urn:a> POINT (1 1)"), Some(true));
        assert_eq!(sf_intersects("<urn:a> POINT (1 1)", "<urn:b> POINT (1 1)"), None);
        assert_eq!(sf_intersects("POINT (1 1)", "nonsense"), None);
    }
}
