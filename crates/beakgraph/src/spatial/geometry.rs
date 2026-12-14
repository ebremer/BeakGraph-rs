//! What the spatial index and `geof:sfIntersects` ask of a geometry: its
//! envelope as JTS computes it, the parts the index covers, and whether two
//! geometries share a point - decided exactly, with orientation tests that
//! fall back to exact arithmetic where floating point cannot tell.

use std::cmp::Ordering;

use num_bigint::BigInt;

use super::wkt::{Coord, Geometry};

/// A bounding box: `Envelope`, null when it holds no point.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Envelope {
    /// The least x.
    pub min_x: f64,
    /// The greatest x.
    pub max_x: f64,
    /// The least y.
    pub min_y: f64,
    /// The greatest y.
    pub max_y: f64,
}

impl Envelope {
    /// The box of `points`, as `Envelope.expandToInclude` builds it, a point at a time.
    pub fn of(points: &[Coord]) -> Option<Envelope> {
        let (&first, rest) = points.split_first()?;
        let mut e = Envelope { min_x: first.0, max_x: first.0, min_y: first.1, max_y: first.1 };
        for &(x, y) in rest {
            if x < e.min_x {
                e.min_x = x;
            }
            if x > e.max_x {
                e.max_x = x;
            }
            if y < e.min_y {
                e.min_y = y;
            }
            if y > e.max_y {
                e.max_y = y;
            }
        }
        Some(e)
    }

    /// `expandBy(d)`, which leaves a box null that it turns inside out.
    pub fn expanded(self, d: f64) -> Option<Envelope> {
        let e = Envelope { min_x: self.min_x - d, max_x: self.max_x + d, min_y: self.min_y - d, max_y: self.max_y + d };
        (!(e.min_x > e.max_x || e.min_y > e.max_y)).then_some(e)
    }

    fn intersects(&self, o: &Envelope) -> bool {
        !(o.min_x > self.max_x || o.max_x < self.min_x || o.min_y > self.max_y || o.max_y < self.min_y)
    }
}

/// The envelope of a geometry (`getEnvelopeInternal`): a polygon's is its shell's.
pub fn envelope(g: &Geometry) -> Option<Envelope> {
    match g {
        Geometry::Point(p) => p.and_then(|p| Envelope::of(&[p])),
        Geometry::Line(points) => Envelope::of(points),
        Geometry::Polygon(rings) => rings.first().and_then(|shell| Envelope::of(shell)),
        Geometry::Collection(parts) => {
            let boxes: Vec<Envelope> = parts.iter().filter_map(envelope).collect();
            let (&first, rest) = boxes.split_first()?;
            Some(rest.iter().fold(first, |a, b| Envelope {
                min_x: if b.min_x < a.min_x { b.min_x } else { a.min_x },
                max_x: if b.max_x > a.max_x { b.max_x } else { a.max_x },
                min_y: if b.min_y < a.min_y { b.min_y } else { a.min_y },
                max_y: if b.max_y > a.max_y { b.max_y } else { a.max_y },
            }))
        }
    }
}

/// The parts the spatial index covers (`ImageTools.spatialParts`): each
/// polygon, at any depth, and each other leaf's box grown by half a unit,
/// as JTS's `toGeometry` makes a polygon of it.
pub fn parts(g: &Geometry, out: &mut Vec<Vec<Vec<Coord>>>) {
    match g {
        Geometry::Polygon(rings) => {
            if rings.first().is_some_and(|shell| !shell.is_empty()) {
                out.push(rings.clone());
            }
        }
        Geometry::Collection(members) => members.iter().for_each(|p| parts(p, out)),
        leaf => {
            if let Some(e) = envelope(leaf).and_then(|e| e.expanded(0.5)) {
                out.push(vec![vec![(e.min_x, e.min_y), (e.min_x, e.max_y), (e.max_x, e.max_y), (e.max_x, e.min_y), (e.min_x, e.min_y)]]);
            }
        }
    }
}

/// The sign of the turn from `a` to `b` to `c`: exact.
pub(crate) fn orientation(a: Coord, b: Coord, c: Coord) -> Ordering {
    let (l, r) = ((b.0 - a.0) * (c.1 - a.1), (b.1 - a.1) * (c.0 - a.0));
    let det = l - r;
    // Shewchuk's first error bound: past it the sign of the float is the sign.
    let bound = 3.330_669_073_875_471_6e-16 * (l.abs() + r.abs());
    if det.is_finite() && (det > bound || -det > bound) {
        return det.partial_cmp(&0.0).expect("finite");
    }
    exact_orientation(a, b, c)
}

/// A finite double as an integer times a power of two.
fn exact(v: f64) -> (BigInt, i32) {
    if v == 0.0 || !v.is_finite() {
        return (BigInt::from(0), 0);
    }
    let bits = v.to_bits();
    let exponent = ((bits >> 52) & 0x7ff) as i32;
    let mantissa = if exponent == 0 { (bits & 0xf_ffff_ffff_ffff) << 1 } else { (bits & 0xf_ffff_ffff_ffff) | 0x10_0000_0000_0000 };
    let m = BigInt::from(mantissa);
    (if v < 0.0 { -m } else { m }, exponent - 1075)
}

fn exact_orientation(a: Coord, b: Coord, c: Coord) -> Ordering {
    let values = [a.0, a.1, b.0, b.1, c.0, c.1].map(exact);
    let low = values.iter().map(|v| v.1).min().expect("six");
    let scaled: Vec<BigInt> = values.iter().map(|(m, e)| m << (e - low) as usize).collect();
    let [ax, ay, bx, by, cx, cy] = [&scaled[0], &scaled[1], &scaled[2], &scaled[3], &scaled[4], &scaled[5]];
    let det = (bx - ax) * (cy - ay) - (by - ay) * (cx - ax);
    match det.sign() {
        num_bigint::Sign::Minus => Ordering::Less,
        num_bigint::Sign::NoSign => Ordering::Equal,
        num_bigint::Sign::Plus => Ordering::Greater,
    }
}

/// Whether `p`, on the line through `a` and `b`, lies between them.
fn within(a: Coord, b: Coord, p: Coord) -> bool {
    p.0 >= a.0.min(b.0) && p.0 <= a.0.max(b.0) && p.1 >= a.1.min(b.1) && p.1 <= a.1.max(b.1)
}

fn on_segment(a: Coord, b: Coord, p: Coord) -> bool {
    orientation(a, b, p) == Ordering::Equal && within(a, b, p)
}

/// Whether the closed segments `p1 p2` and `q1 q2` share a point.
pub(crate) fn segments_meet(p1: Coord, p2: Coord, q1: Coord, q2: Coord) -> bool {
    let (d1, d2) = (orientation(q1, q2, p1), orientation(q1, q2, p2));
    let (d3, d4) = (orientation(p1, p2, q1), orientation(p1, p2, q2));
    let opposite =
        |a: Ordering, b: Ordering| (a == Ordering::Less && b == Ordering::Greater) || (a == Ordering::Greater && b == Ordering::Less);
    if opposite(d1, d2) && opposite(d3, d4) {
        return true;
    }
    (d1 == Ordering::Equal && within(q1, q2, p1))
        || (d2 == Ordering::Equal && within(q1, q2, p2))
        || (d3 == Ordering::Equal && within(p1, p2, q1))
        || (d4 == Ordering::Equal && within(p1, p2, q2))
}

/// Where a point lies with respect to a polygon's rings, by the even-odd
/// rule over all of them: inside, on a ring, or outside.
#[derive(PartialEq)]
enum Place {
    Inside,
    Boundary,
    Outside,
}

fn place(p: Coord, rings: &[Vec<Coord>]) -> Place {
    let mut crossings = 0u32;
    for ring in rings {
        for w in ring.windows(2) {
            let (a, b) = (w[0], w[1]);
            if on_segment(a, b, p) {
                return Place::Boundary;
            }
            // An edge going up with the point on its left, or down with it on its right.
            let up = a.1 <= p.1 && p.1 < b.1 && orientation(a, b, p) == Ordering::Greater;
            let down = b.1 <= p.1 && p.1 < a.1 && orientation(a, b, p) == Ordering::Less;
            if up || down {
                crossings += 1;
            }
        }
    }
    if crossings % 2 == 1 { Place::Inside } else { Place::Outside }
}

/// A geometry's leaves: points, lines, polygons.
enum Leaf<'g> {
    Point(Coord),
    Line(&'g [Coord]),
    Polygon(&'g [Vec<Coord>]),
}

/// Whether a ring encloses no area at all: its points on one line (JTS's
/// `GeometryFixer` drops such a ring, an invalid geometry's collapsed part).
fn collapsed(points: &[Coord]) -> bool {
    let Some(&a) = points.first() else { return true };
    let Some(&b) = points.iter().find(|p| p.0 != a.0 || p.1 != a.1) else { return true };
    points.iter().all(|&c| orientation(a, b, c) == Ordering::Equal)
}

fn leaves<'g>(g: &'g Geometry, out: &mut Vec<Leaf<'g>>) {
    match g {
        Geometry::Point(Some(p)) => out.push(Leaf::Point(*p)),
        // A line of one point repeated is invalid, and the repair drops it.
        Geometry::Line(points) if points.iter().any(|p| p.0 != points[0].0 || p.1 != points[0].1) => out.push(Leaf::Line(points)),
        // A polygon whose shell is collapsed is invalid, and the repair drops it.
        Geometry::Polygon(rings) if !rings.is_empty() && !collapsed(&rings[0]) => out.push(Leaf::Polygon(rings)),
        Geometry::Collection(parts) => parts.iter().for_each(|p| leaves(p, out)),
        _ => {}
    }
}

fn segments(points: &[Coord]) -> impl Iterator<Item = (Coord, Coord)> + '_ {
    points.windows(2).map(|w| (w[0], w[1]))
}

fn ring_segments(rings: &[Vec<Coord>]) -> impl Iterator<Item = (Coord, Coord)> + '_ {
    rings.iter().flat_map(|r| segments(r))
}

fn leaf_envelope(l: &Leaf<'_>) -> Option<Envelope> {
    match l {
        Leaf::Point(p) => Envelope::of(&[*p]),
        Leaf::Line(points) => Envelope::of(points),
        Leaf::Polygon(rings) => Envelope::of(&rings[0]),
    }
}

fn leaves_meet(a: &Leaf<'_>, b: &Leaf<'_>) -> bool {
    if let (Some(x), Some(y)) = (leaf_envelope(a), leaf_envelope(b)) {
        if !x.intersects(&y) {
            return false;
        }
    }
    let lines_meet = |p: &[Coord], q: &[Coord]| segments(p).any(|(a, b)| segments(q).any(|(c, d)| segments_meet(a, b, c, d)));
    match (a, b) {
        (Leaf::Point(p), Leaf::Point(q)) => p.0 == q.0 && p.1 == q.1,
        (Leaf::Point(p), Leaf::Line(l)) | (Leaf::Line(l), Leaf::Point(p)) => segments(l).any(|(a, b)| on_segment(a, b, *p)),
        (Leaf::Point(p), Leaf::Polygon(r)) | (Leaf::Polygon(r), Leaf::Point(p)) => place(*p, r) != Place::Outside,
        (Leaf::Line(p), Leaf::Line(q)) => lines_meet(p, q),
        (Leaf::Line(l), Leaf::Polygon(r)) | (Leaf::Polygon(r), Leaf::Line(l)) => {
            segments(l).any(|(a, b)| ring_segments(r).any(|(c, d)| segments_meet(a, b, c, d))) || place(l[0], r) == Place::Inside
        }
        (Leaf::Polygon(p), Leaf::Polygon(q)) => {
            ring_segments(p).any(|(a, b)| ring_segments(q).any(|(c, d)| segments_meet(a, b, c, d)))
                || place(p[0][0], q) == Place::Inside
                || place(q[0][0], p) == Place::Inside
        }
    }
}

/// Whether `a` and `b` share a point (`Geometry.intersects`, OGC's
/// `sfIntersects`), invalid geometry repaired first as the reference repairs
/// it. A polygon is the area its rings enclose by the even-odd rule, which
/// for a valid polygon is the polygon, and for a ring that crosses itself is
/// the point set JTS's `GeometryFixer` keeps in the usual cases (a bow tie
/// is its two triangles); a polygon whose shell encloses nothing, and a line
/// of one point, are dropped, as the repair drops them.
pub fn intersects(a: &Geometry, b: &Geometry) -> bool {
    let (mut la, mut lb) = (Vec::new(), Vec::new());
    leaves(a, &mut la);
    leaves(b, &mut lb);
    la.iter().any(|x| lb.iter().any(|y| leaves_meet(x, y)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::spatial::wkt::read;

    fn meet(a: &str, b: &str) -> bool {
        intersects(&read(a).unwrap(), &read(b).unwrap())
    }

    #[test]
    fn shared_points_are_found_and_others_are_not() {
        let square = "POLYGON ((0 0, 10 0, 10 10, 0 10, 0 0))";
        assert!(meet(square, "POINT (5 5)"));
        assert!(meet(square, "POINT (10 5)"), "on the boundary");
        assert!(meet(square, "POINT (10 10)"), "a corner");
        assert!(!meet(square, "POINT (10.000000000000002 5)"));
        assert!(meet(square, "POLYGON ((10 10, 20 10, 20 20, 10 20, 10 10))"), "touching at a corner");
        assert!(meet(square, "POLYGON ((2 2, 3 2, 3 3, 2 3, 2 2))"), "inside");
        assert!(meet("POLYGON ((2 2, 3 2, 3 3, 2 3, 2 2))", square), "around");
        assert!(!meet(square, "POLYGON ((11 11, 12 11, 12 12, 11 11))"));
        let holed = "POLYGON ((0 0, 10 0, 10 10, 0 10, 0 0), (2 2, 8 2, 8 8, 2 8, 2 2))";
        assert!(!meet(holed, "POINT (5 5)"), "in the hole");
        assert!(!meet(holed, "POLYGON ((3 3, 4 3, 4 4, 3 4, 3 3))"), "in the hole");
        assert!(meet(holed, "POINT (2 5)"), "on the hole's ring");
        assert!(meet("LINESTRING (-5 5, 15 5)", square), "a line across");
        assert!(meet("LINESTRING (1 1, 2 2)", square), "a line inside");
        assert!(!meet("LINESTRING (11 0, 11 10)", square));
        assert!(meet("LINESTRING (0 0, 10 10)", "LINESTRING (0 10, 10 0)"));
        assert!(meet("LINESTRING (0 0, 10 0)", "LINESTRING (5 0, 15 0)"), "overlapping, collinear");
        assert!(!meet("LINESTRING (0 0, 10 0)", "LINESTRING (11 0, 15 0)"));
        assert!(meet("MULTIPOINT ((50 50), (5 5))", square));
        assert!(meet("GEOMETRYCOLLECTION (POINT (50 50), LINESTRING (10 -1, 10 1))", square));
        assert!(!meet("POINT EMPTY", square));
        // A bow tie: its two triangles, not the hole between their tips.
        let bowtie = "POLYGON ((0 0, 10 10, 10 0, 0 10, 0 0))";
        assert!(meet(bowtie, "POINT (2 5)"));
        assert!(!meet(bowtie, "POINT (5 9)"));
        // Collapsed: dropped by the repair, so they meet nothing.
        assert!(!meet("POLYGON ((0 0, 1 0, 0 0))", square));
        assert!(!meet("LINESTRING (5 5, 5 5)", square));
    }

    #[test]
    fn near_degenerate_turns_are_exact() {
        // Points on a line that floating point rounds off it.
        let (a, b) = ((0.1, 0.1), (0.3, 0.3));
        assert_eq!(orientation(a, b, (0.2, 0.2)), exact_orientation(a, b, (0.2, 0.2)));
        let (t, u) = (2f64.powi(-1000), 2f64.powi(-999));
        assert_eq!(orientation((0.0, 0.0), (t, t), (u, u)), Ordering::Equal, "products that underflow to zero");
        assert_eq!(
            orientation((0.0, 0.0), (t, t), (u, u + 2f64.powi(-1051))),
            Ordering::Greater,
            "one unit in the last place off the line"
        );
        assert_eq!(orientation((0.0, 0.0), (1.0, 0.0), (0.5, 1e-320)), Ordering::Greater);
    }
}
