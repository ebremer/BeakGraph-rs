//! The viewer's pyramid of a geometry part and the grid tiles each level
//! falls in (the reference's `PolygonScaler.toPolygons` and
//! `SpatialAugmenter.addSpatialScales`): the part on the integer grid, each
//! level the last halved and put on the grid again, while it stays a valid
//! polygon of area 4 or more, at most 20 levels; each of the first 15 levels
//! written as WKT, in the spatial graph and in each 512-unit tile it meets.
//!
//! A level that is not valid is where the pyramid ends here. The reference
//! repairs it instead (JTS's `buffer(0)`, its largest part kept, and a
//! polygonizer past that); a level like that is the one place the two
//! differ. Validity is what these polygons need of JTS's `IsValidOp`: rings
//! that do not touch themselves, and holes inside their shell, apart from
//! each other and from it but at single points.

use std::cmp::Ordering;

use super::geometry::{Envelope, intersects, orientation, segments_meet};
use super::wkt::{Coord, Geometry};

/// The most levels a pyramid has (`maxIterations`).
const MAX_LEVELS: usize = 20;
/// The levels that are written (`asWKT0` to `asWKT14`).
pub const WRITTEN_LEVELS: usize = 15;
/// The side of a grid tile (`Params.GRIDTILESIZE`).
pub const TILE: f64 = 512.0;
/// The most tiles a level may name (`MAX_GRID_TILES`); past that it names none.
pub const MAX_TILES: u64 = 65_536;

/// A polygon: its shell, then its holes, each ring closed.
pub type Polygon = Vec<Vec<Coord>>;

/// `Math.round` as Java rounds a double: to the nearest, a half upward.
pub(crate) fn java_round(x: f64) -> f64 {
    if x.is_nan() {
        return 0.0;
    }
    if x.is_infinite() {
        return if x > 0.0 { i64::MAX as f64 } else { i64::MIN as f64 };
    }
    let f = x.floor();
    let r = if x - f >= 0.5 { f + 1.0 } else { f };
    // A long: past its range, its bounds.
    r.clamp(i64::MIN as f64, i64::MAX as f64)
}

/// `IntSnapFilter`: every coordinate rounded.
fn snapped(p: &Polygon) -> Polygon {
    p.iter().map(|r| r.iter().map(|&(x, y)| (java_round(x), java_round(y))).collect()).collect()
}

/// `cleanRing`: repeated points dropped, then middle points on a line with
/// their neighbours (without wrapping round the ring's start), closed again;
/// `None` when fewer than four points are left.
fn clean_ring(coords: &[Coord]) -> Option<Vec<Coord>> {
    let mut cleaned: Vec<Coord> = Vec::with_capacity(coords.len());
    for &c in coords {
        if cleaned.last().is_none_or(|l: &Coord| l.0 != c.0 || l.1 != c.1) {
            cleaned.push(c);
        }
    }
    let mut i = 0;
    while i + 2 < cleaned.len() {
        if orientation(cleaned[i], cleaned[i + 1], cleaned[i + 2]) == Ordering::Equal {
            cleaned.remove(i + 1);
        } else {
            i += 1;
        }
    }
    if let (Some(&f), Some(&l)) = (cleaned.first(), cleaned.last()) {
        if f.0 != l.0 || f.1 != l.1 {
            cleaned.push(f);
        }
    }
    (cleaned.len() >= 4).then_some(cleaned)
}

/// `removeDuplicateAndCollinearVertices`: the shell cleaned (else none), the
/// holes that clean kept.
fn cleaned(p: &Polygon) -> Option<Polygon> {
    let mut out = vec![clean_ring(&p[0])?];
    out.extend(p[1..].iter().filter_map(|h| clean_ring(h)));
    Some(out)
}

fn points(p: &Polygon) -> usize {
    p.iter().map(Vec::len).sum()
}

/// Twice a ring's signed area.
fn ring_area2(r: &[Coord]) -> f64 {
    r.windows(2).map(|w| w[0].0 * w[1].1 - w[1].0 * w[0].1).sum()
}

/// `getArea`: the shell's, less the holes'.
fn area(p: &Polygon) -> f64 {
    (ring_area2(&p[0]).abs() - p[1..].iter().map(|h| ring_area2(h).abs()).sum::<f64>()) / 2.0
}

/// Whether a ring touches or crosses itself anywhere but where neighbouring
/// segments share their point (segments swept by their least x).
fn self_meets(r: &[Coord]) -> bool {
    let n = r.len() - 1;
    let mut segs: Vec<(f64, f64, usize)> = (0..n).map(|i| (r[i].0.min(r[i + 1].0), r[i].0.max(r[i + 1].0), i)).collect();
    segs.sort_by(|a, b| a.0.total_cmp(&b.0));
    for (k, &(_, hi, i)) in segs.iter().enumerate() {
        for &(lo2, _, j) in &segs[k + 1..] {
            if lo2 > hi {
                break;
            }
            let (i, j) = (i.min(j), i.max(j));
            let adjacent = j == i + 1 || (i == 0 && j == n - 1);
            if adjacent {
                // Neighbours share one point; more is a fold back.
                let (a, b, c) = if j == i + 1 { (r[i], r[i + 1], r[j + 1]) } else { (r[j], r[0], r[1]) };
                if orientation(a, b, c) == Ordering::Equal {
                    return true;
                }
                continue;
            }
            if segments_meet(r[i], r[i + 1], r[j], r[j + 1]) {
                return true;
            }
        }
    }
    false
}

/// Whether two rings cross, or meet along more than a point.
fn rings_cross(a: &[Coord], b: &[Coord]) -> bool {
    let mut touches = 0;
    for w in a.windows(2) {
        for v in b.windows(2) {
            if segments_meet(w[0], w[1], v[0], v[1]) {
                let shared = [w[0], w[1]].iter().any(|p| [v[0], v[1]].contains(p));
                let proper = orientation(w[0], w[1], v[0]) != orientation(w[0], w[1], v[1])
                    && orientation(v[0], v[1], w[0]) != orientation(v[0], v[1], w[1])
                    && [
                        orientation(w[0], w[1], v[0]),
                        orientation(w[0], w[1], v[1]),
                        orientation(v[0], v[1], w[0]),
                        orientation(v[0], v[1], w[1]),
                    ]
                    .iter()
                    .all(|&o| o != Ordering::Equal);
                if proper || !shared {
                    return true;
                }
                touches += 1;
                if touches > 2 {
                    return true;
                }
            }
        }
    }
    false
}

/// Whether a point lies inside a ring (not on it): even-odd.
fn inside(p: Coord, r: &[Coord]) -> bool {
    let mut odd = false;
    for w in r.windows(2) {
        let (a, b) = (w[0], w[1]);
        let up = a.1 <= p.1 && p.1 < b.1 && orientation(a, b, p) == Ordering::Greater;
        let down = b.1 <= p.1 && p.1 < a.1 && orientation(a, b, p) == Ordering::Less;
        if up || down {
            odd = !odd;
        }
    }
    odd
}

/// Whether the polygon is valid as these pyramids need it.
fn valid(p: &Polygon) -> bool {
    if p.iter().flatten().any(|c| !c.0.is_finite() || !c.1.is_finite()) || p[0].len() < 4 {
        return false;
    }
    if p.iter().any(|r| ring_area2(r) == 0.0 || self_meets(r)) {
        return false;
    }
    for (i, h) in p[1..].iter().enumerate() {
        // A hole inside its shell: a point of it inside, the rings not crossing.
        let point = h.iter().copied().find(|&c| !p[0].contains(&c)).unwrap_or(h[0]);
        if !inside(point, &p[0]) || rings_cross(h, &p[0]) {
            return false;
        }
        for g in &p[i + 2..] {
            if rings_cross(h, g) || inside(h[0], g) || inside(g[0], h) {
                return false;
            }
        }
    }
    true
}

/// `snapAndSimplify`, for a polygon that stays valid; `None` past that.
fn snap_and_simplify(p: &Polygon) -> Option<Polygon> {
    let p = cleaned(&snapped(p))?;
    (points(&p) >= 4 && valid(&p)).then_some(p)
}

/// The pyramid of a part (`toPolygons(Polygon)`): `None` when the part does
/// not snap to a valid polygon.
pub fn pyramid(part: &Polygon) -> Option<Vec<Polygon>> {
    if part.is_empty() || part[0].is_empty() {
        return None;
    }
    let mut current = snap_and_simplify(part)?;
    let mut levels = Vec::new();
    for _ in 0..MAX_LEVELS {
        levels.push(current.clone());
        let halved: Polygon = current.iter().map(|r| r.iter().map(|&(x, y)| (x * 0.5, y * 0.5)).collect()).collect();
        match snap_and_simplify(&halved) {
            Some(next) if area(&next) >= 4.0 => current = next,
            _ => break,
        }
    }
    Some(levels)
}

/// A number as JTS's `WKTWriter` writes it (`OrdinateFormat`: no exponent,
/// no trailing zeros); a level's coordinates are whole.
fn number(v: f64) -> String {
    if v == v.trunc() && v.abs() < 9.0e15 {
        format!("{}", v as i64)
    } else {
        let s = format!("{v}");
        s.trim_end_matches('0').trim_end_matches('.').to_owned()
    }
}

/// A polygon as JTS's `WKTWriter` writes it.
pub fn polygon_wkt(p: &Polygon) -> String {
    let rings: Vec<String> = p
        .iter()
        .map(|r| format!("({})", r.iter().map(|&(x, y)| format!("{} {}", number(x), number(y))).collect::<Vec<_>>().join(", ")))
        .collect();
    format!("POLYGON ({})", rings.join(", "))
}

/// The tiles a level's polygon meets (`generateGridURNs`): their (x, y);
/// `None` when its box spans more than [`MAX_TILES`].
pub fn tiles(p: &Polygon) -> Option<Vec<(i64, i64)>> {
    let env = Envelope::of(&p[0])?;
    let (x0, x1) = ((env.min_x / TILE).floor() as i64, (env.max_x / TILE).floor() as i64);
    let (y0, y1) = ((env.min_y / TILE).floor() as i64, (env.max_y / TILE).floor() as i64);
    let (nx, ny) = (x1.saturating_sub(x0).saturating_add(1), y1.saturating_sub(y0).saturating_add(1));
    if nx <= 0 || ny <= 0 || (nx as u64).saturating_mul(ny as u64) > MAX_TILES {
        return None;
    }
    let shape = Geometry::Polygon(p.clone());
    let mut out = Vec::new();
    for x in x0..=x1 {
        for y in y0..=y1 {
            let (a, b) = (x as f64 * TILE, y as f64 * TILE);
            let tile = Geometry::Polygon(vec![vec![(a, b), (a, b + TILE), (a + TILE, b + TILE), (a + TILE, b), (a, b)]]);
            if intersects(&shape, &tile) {
                out.push((x, y));
            }
        }
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_square_halves_until_it_is_small() {
        let square: Polygon = vec![vec![(100.0, 100.0), (400.0, 100.0), (400.0, 400.0), (100.0, 400.0), (100.0, 100.0)]];
        let levels = pyramid(&square).unwrap();
        assert_eq!(polygon_wkt(&levels[0]), "POLYGON ((100 100, 400 100, 400 400, 100 400, 100 100))");
        assert_eq!(polygon_wkt(&levels[3]), "POLYGON ((13 13, 50 13, 50 50, 13 50, 13 13))");
        assert!(levels.iter().all(|l| area(l) >= 4.0));
        assert_eq!(java_round(2.5), 3.0);
        assert_eq!(java_round(-2.5), -2.0);
        assert_eq!(java_round(0.499_999_999_999_999_94), 0.0);
        assert_eq!(tiles(&levels[0]).unwrap(), vec![(0, 0)]);
    }

    #[test]
    fn what_is_not_valid_is_found() {
        let bowtie: Polygon = vec![vec![(0.0, 0.0), (10.0, 10.0), (10.0, 0.0), (0.0, 10.0), (0.0, 0.0)]];
        assert!(!valid(&bowtie));
        let holed: Polygon = vec![
            vec![(0.0, 0.0), (10.0, 0.0), (10.0, 10.0), (0.0, 10.0), (0.0, 0.0)],
            vec![(2.0, 2.0), (8.0, 2.0), (8.0, 8.0), (2.0, 8.0), (2.0, 2.0)],
        ];
        assert!(valid(&holed));
        let outside: Polygon = vec![holed[0].clone(), vec![(20.0, 20.0), (30.0, 20.0), (30.0, 30.0), (20.0, 20.0)]];
        assert!(!valid(&outside));
    }
}
