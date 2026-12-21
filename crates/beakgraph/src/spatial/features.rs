//! The 2-D shape features of a polygonal geometry (`-features`, SPEC §10 (D)):
//! the reference's `Gen2DFeatures` and `MajorMinor`, in the default graph.
//!
//! What is measured on the polygon is the reference's to the bit: `MeshSurface`
//! (JTS's area), `Perimeter`, the ratios, `Maximum2DDiameter`, and the centroid
//! and half axes of the region's second moments, written as `%.4f` writes them.
//! What is measured on pixels - `PixelSurface`, the PCA axis lengths and
//! `Elongation` - is the reference's raster as Java2D fills it: the polygon
//! moved to the origin (and scaled down to about four million pixels), its
//! vertices as floats, a pixel lit whose top left corner is inside by the
//! even-odd rule, an edge on its left or top taken in. Fitted to Java2D on 400
//! random polygons, 349 came out the same, and 70 pixels of the others' differed
//! (its fixed point); the spec calls those values informational.

use super::wkt::{self, Coord, Geometry};
use crate::term::{Literal, Quad, Term};

/// The namespace of the pyradiomics features.
pub const SHAPE2D: &str = "https://halcyon.is/ns/pyr/shape2d/";
const HAL: &str = "https://halcyon.is/ns/";
const XSD_DOUBLE: &str = "http://www.w3.org/2001/XMLSchema#double";
const DEFAULT_GRAPH: &str = "urn:x-arq:DefaultGraph";
/// `ShapeAnalysis.MAX_RASTER_PIXELS`: a larger polygon is drawn scaled down.
const MAX_RASTER_PIXELS: f64 = 4_000_000.0;
/// Past this a raster is not drawn: the reference's would not fit its heap.
const MAX_DRAWN_PIXELS: u64 = 64_000_000;
/// A raster's coordinates are held in units of 2^-32 of a pixel...
const UNIT: i128 = 1 << 32;
/// ...and within 2^40 pixels of the origin.
const FAR: i128 = 1 << 72;

/// The polygons of a polygonal geometry, each its rings; `None` for any other.
type Polygons = Vec<Vec<Vec<Coord>>>;

/// The feature quads a build derives from `quad` (`addFeatures`): none unless
/// its object is the WKT of a polygon or a multi-polygon.
pub fn feature_quads(quad: &Quad) -> Vec<Quad> {
    let Term::Literal(l) = &quad.object else { return Vec::new() };
    if l.datatype() != super::WKT_LITERAL || l.language().is_some() {
        return Vec::new();
    }
    let Some(polygons) = polygonal(super::strip_crs(l.lexical())) else { return Vec::new() };
    let mut out = Vec::new();
    let mut add = |predicate: String, object: Literal| {
        out.push(Quad {
            graph: Term::iri(DEFAULT_GRAPH),
            subject: quad.subject.clone(),
            predicate: Term::iri(predicate),
            object: Term::Literal(object),
        });
    };
    let mut feature = |name: &str, value: f64| {
        // Only a real number: an infinite ratio of a degenerate polygon is left out.
        if value.is_finite() {
            add(format!("{SHAPE2D}{name}"), Literal::typed(crate::javafmt::xsd_double(value), XSD_DOUBLE));
        }
    };
    if let Some(raster) = Raster::of(&polygons) {
        let area = area(&polygons);
        let perimeter = perimeter(&polygons);
        let sphericity = 2.0 * (std::f64::consts::PI * area).sqrt() / perimeter;
        let (major, minor) = raster.axes();
        feature("MeshSurface", area);
        feature("PixelSurface", raster.lit as f64 / (raster.scale * raster.scale));
        feature("Perimeter", perimeter);
        feature("PerimeterSurfaceRatio", perimeter / area);
        feature("Sphericity", sphericity);
        feature("SphericalDisproportion", 1.0 / sphericity);
        feature("Maximum2DDiameter", diameter(&polygons));
        feature("MajorAxisLength", major / raster.scale);
        feature("MinorAxisLength", minor / raster.scale);
        feature("Elongation", if major > 0.0 { minor / major } else { 0.0 });
    }
    if let Some([cx, cy, ax, ay, bx, by]) = moments(&polygons) {
        let wkt = |text: String| Literal::typed(text, super::WKT_LITERAL);
        let (f, g) = (fixed4, |a: f64, b: f64| format!("{} {}", fixed4(a), fixed4(b)));
        add(format!("{HAL}centroid"), wkt(format!("POINT({} {})", f(cx), f(cy))));
        add(format!("{HAL}majorAxis"), wkt(format!("LINESTRING({}, {})", g(cx - ax, cy - ay), g(cx + ax, cy + ay))));
        add(format!("{HAL}minorAxis"), wkt(format!("LINESTRING({}, {})", g(cx - bx, cy - by), g(cx + bx, cy + by))));
    }
    out
}

/// JTS's `Polygonal`: a polygon or a multi-polygon, not a collection of polygons.
fn polygonal(text: &str) -> Option<Polygons> {
    match wkt::read(text)? {
        Geometry::Polygon(rings) => Some(vec![rings]),
        Geometry::Collection(parts) => {
            let kind = text.trim_start().split(|c: char| !c.is_ascii_alphabetic()).next()?;
            if !kind.to_ascii_uppercase().starts_with("MULTIPOLYGON") {
                return None;
            }
            parts.into_iter().map(|p| if let Geometry::Polygon(rings) = p { Some(rings) } else { None }).collect()
        }
        _ => None,
    }
}

/// `Area.ofRing`: the shoelace sum, from the first point.
fn ring_area(ring: &[Coord]) -> f64 {
    if ring.len() < 3 {
        return 0.0;
    }
    let x0 = ring[0].0;
    let mut sum = 0.0;
    for i in 1..ring.len() - 1 {
        sum += (ring[i].0 - x0) * (ring[i - 1].1 - ring[i + 1].1);
    }
    (sum / 2.0).abs()
}

/// `Geometry.getArea`: each shell's, less its holes'.
fn area(polygons: &Polygons) -> f64 {
    let mut total = 0.0;
    for rings in polygons {
        let mut area = 0.0;
        for (i, ring) in rings.iter().enumerate() {
            if i == 0 {
                area += ring_area(ring);
            } else {
                area -= ring_area(ring);
            }
        }
        total += area;
    }
    total
}

/// `Geometry.getLength`: every ring's, each step `Math.hypot`.
fn perimeter(polygons: &Polygons) -> f64 {
    let mut total = 0.0;
    for rings in polygons {
        let mut len = 0.0;
        for ring in rings {
            let mut ring_len = 0.0;
            for w in ring.windows(2) {
                ring_len += java_hypot(w[1].0 - w[0].0, w[1].1 - w[0].1);
            }
            len += ring_len;
        }
        total += len;
    }
    total
}

/// `getMaximum2DDiameterFeatureValue`: the longest distance between two corners
/// of the convex hull - the longest between any two points, between the hull's.
fn diameter(polygons: &Polygons) -> f64 {
    let mut points: Vec<Coord> = polygons.iter().flatten().flatten().copied().collect();
    points.sort_by(|a, b| a.0.total_cmp(&b.0).then(a.1.total_cmp(&b.1)));
    points.dedup();
    // The monotone chain; points on an edge are kept, which changes no distance.
    let turns_right = |a: Coord, b: Coord, c: Coord| (b.0 - a.0) * (c.1 - a.1) - (b.1 - a.1) * (c.0 - a.0) < 0.0;
    let mut hull: Vec<Coord> = Vec::new();
    for pass in 0..2 {
        let start = hull.len();
        let ordered: Box<dyn Iterator<Item = &Coord>> = if pass == 0 { Box::new(points.iter()) } else { Box::new(points.iter().rev()) };
        for &p in ordered {
            while hull.len() >= start + 2 && turns_right(hull[hull.len() - 2], hull[hull.len() - 1], p) {
                hull.pop();
            }
            hull.push(p);
        }
    }
    let mut max = 0.0;
    for (i, a) in hull.iter().enumerate() {
        for b in &hull[i + 1..] {
            let (dx, dy) = (a.0 - b.0, a.1 - b.1);
            let d = (dx * dx + dy * dy).sqrt();
            if d > max {
                max = d;
            }
        }
    }
    max
}

/// The polygon as Java2D fills it into the reference's `BufferedImage`.
struct Raster {
    width: usize,
    height: usize,
    /// Row by row.
    pixels: Vec<bool>,
    lit: u64,
    scale: f64,
}

impl Raster {
    /// `ShapeAnalysis.getRaster`; `None` where the reference's image could not be made.
    fn of(polygons: &Polygons) -> Option<Raster> {
        // A polygon's envelope is its shell's.
        let shells = polygons.iter().filter_map(|rings| rings.first()).flatten();
        let (mut min, mut max) = ((f64::INFINITY, f64::INFINITY), (f64::NEG_INFINITY, f64::NEG_INFINITY));
        for &(x, y) in shells {
            (min.0, min.1, max.0, max.1) = (min.0.min(x), min.1.min(y), max.0.max(x), max.1.max(y));
        }
        if min.0 > max.0 {
            // The null envelope: no width, at the origin.
            (min, max) = ((0.0, 0.0), (0.0, 0.0));
        }
        let (w, h) = ((max.0 - min.0).max(1.0), (max.1 - min.1).max(1.0));
        let scale = (MAX_RASTER_PIXELS / (w * h)).sqrt().min(1.0);
        let size = |v: f64| super::pyramid::java_round(v * scale).max(1.0);
        let (width, height) = (size(w), size(h));
        if width * height > MAX_DRAWN_PIXELS as f64 || !(width * height).is_finite() {
            return None;
        }
        let (width, height) = (width as usize, height as usize);
        // `AffineTransformation`: x * scale + (-min * scale), or x + (-min) unscaled.
        let moved = |v: f64, min: f64| if scale < 1.0 { v * scale + scale * -min } else { v + -min };
        // Each vertex a float, held exactly in units of 2^-32 (far outside the image, clamped).
        let fixed = |v: f64| ((f64::from(v as f32) * UNIT as f64).round() as i128).clamp(-FAR, FAR);
        let mut edges = Vec::new();
        for ring in polygons.iter().flatten() {
            // `ShapeWriter`: no closing point, no point twice in a row.
            let mut path: Vec<(f64, f64)> = Vec::new();
            for &(x, y) in ring.iter().take(ring.len().saturating_sub(1)) {
                let p = (moved(x, min.0), moved(y, min.1));
                if path.last() != Some(&p) {
                    path.push(p);
                }
            }
            let path: Vec<(i128, i128)> = path.iter().map(|&(x, y)| (fixed(x), fixed(y))).collect();
            for (i, &a) in path.iter().enumerate() {
                let b = path[(i + 1) % path.len()];
                if a.1 != b.1 {
                    edges.push(if a.1 < b.1 { (a, b) } else { (b, a) });
                }
            }
        }
        // Row j samples y = j, column i x = i: an edge from y0 to y1 (y0 <= j < y1) lights
        // from the first column at or right of it, ceil((x0 dy + (j - y0) dx) / dy).
        let ceil_div = |n: i128, d: i128| n.div_euclid(d) + i128::from(n.rem_euclid(d) != 0);
        edges.sort_unstable_by_key(|e| e.0.1);
        let mut pixels = vec![false; width * height];
        let (mut next, mut active, mut crossings) = (0, Vec::new(), Vec::new());
        for j in 0..height as i128 {
            let y = j * UNIT;
            while next < edges.len() && edges[next].0.1 <= y {
                active.push(edges[next]);
                next += 1;
            }
            active.retain(|e: &((i128, i128), (i128, i128))| e.1.1 > y);
            crossings.clear();
            for &((x0, y0), (x1, y1)) in &active {
                let (dx, dy) = (x1 - x0, y1 - y0);
                crossings.push(ceil_div(x0 * dy + (y - y0) * dx, dy * UNIT));
            }
            crossings.sort_unstable();
            let row = &mut pixels[j as usize * width..(j as usize + 1) * width];
            for &[from, to] in crossings.as_chunks::<2>().0 {
                let (from, to) = (from.clamp(0, width as i128) as usize, to.clamp(0, width as i128) as usize);
                row[from..to].fill(true);
            }
        }
        let lit = pixels.iter().filter(|&&p| p).count() as u64;
        Some(Raster { width, height, pixels, lit, scale })
    }

    /// `getMajorAxisLengthFeatureValue` and `getMinorAxisLengthFeatureValue`: four
    /// times the root of each eigenvalue of the lit pixels' covariance, in pixels,
    /// summed column by column as the reference's matrix holds them.
    fn axes(&self) -> (f64, f64) {
        let lit =
            || (0..self.width).flat_map(move |i| (0..self.height).map(move |j| (i, j))).filter(|&(i, j)| self.pixels[j * self.width + i]);
        let n = self.lit as f64;
        if self.lit < 2 {
            return (0.0, 0.0);
        }
        let (mut mean_x, mut mean_y) = (0.0, 0.0);
        for (i, j) in lit() {
            mean_x += i as f64;
            mean_y += j as f64;
        }
        mean_x /= n;
        mean_y /= n;
        let (mut sxx, mut sxy, mut syy) = (0.0, 0.0, 0.0);
        for (i, j) in lit() {
            let (dx, dy) = (i as f64 - mean_x, j as f64 - mean_y);
            sxx += dx * dx;
            sxy += dx * dy;
            syy += dy * dy;
        }
        let (a, b, c) = (sxx / (n - 1.0), sxy / (n - 1.0), syy / (n - 1.0));
        let (trace, disc) = (a + c, java_hypot(a - c, 2.0 * b));
        let (l1, l2) = (java_max0((trace + disc) / 2.0), java_max0((trace - disc) / 2.0));
        let (major, minor) = if l1 > l2 { (l1, l2) } else { (l2, l1) };
        (4.0 * major.sqrt(), 4.0 * minor.sqrt())
    }
}

/// `Math.hypot`: fdlibm's `e_hypot.c` as Java has it (`FdLibm.Hypot`), to the
/// bit, where a platform's `hypot` may differ in the last.
fn java_hypot(x: f64, y: f64) -> f64 {
    let (mut a, mut b) = (x.abs(), y.abs());
    if !a.is_finite() || !b.is_finite() {
        return if a == f64::INFINITY || b == f64::INFINITY { f64::INFINITY } else { a + b };
    }
    if b > a {
        std::mem::swap(&mut a, &mut b);
    }
    let high = |v: f64| (v.to_bits() >> 32) as i32;
    let with_high = |h: i32| f64::from_bits(u64::from(h as u32) << 32);
    let (mut ha, mut hb) = (high(a), high(b));
    if ha - hb > 0x3c0_0000 {
        return a + b; // a / b > 2^60
    }
    let (two_minus_600, two_plus_600) = (f64::from_bits(0x1a7 << 52), f64::from_bits(0x657 << 52));
    let mut k = 0;
    if a > f64::from_bits(0x5f30_0000_ffff_ffff) {
        // a > 2^500: scale both by 2^-600
        (ha, hb, a, b, k) = (ha - 0x2580_0000, hb - 0x2580_0000, a * two_minus_600, b * two_minus_600, k + 600);
    }
    if b < f64::from_bits(0x20b << 52) {
        // b < 2^-500
        if b < f64::MIN_POSITIVE {
            if b == 0.0 {
                return a;
            }
            let t1 = f64::from_bits(0x7fd << 52); // 2^1022
            (a, b, k) = (a * t1, b * t1, k - 1022);
            (ha, hb) = (high(a), high(b));
        } else {
            (ha, hb, a, b, k) = (ha + 0x2580_0000, hb + 0x2580_0000, a * two_plus_600, b * two_plus_600, k - 600);
        }
    }
    let mut w = a - b;
    if w > b {
        let t1 = with_high(ha);
        let t2 = a - t1;
        w = (t1 * t1 - (b * (-b) - t2 * (a + t1))).sqrt();
    } else {
        a += a;
        let y1 = with_high(hb);
        let y2 = b - y1;
        let t1 = with_high(ha + 0x0010_0000);
        let t2 = a - t1;
        w = (t1 * y1 - (w * (-w) - (t1 * y2 + t2 * b))).sqrt();
    }
    if k != 0 { f64::from_bits(((1023 + k) as u64) << 52) * w } else { w }
}

/// `Math.max(0, v)`, NaN kept.
fn java_max0(v: f64) -> f64 {
    if v.is_nan() || v > 0.0 { v } else { 0.0 }
}

/// `MajorMinor.axes`: the centroid and the two half axes of the region's
/// second moments; `None` for no area.
fn moments(polygons: &Polygons) -> Option<[f64; 6]> {
    let (mut area, mut sum_x, mut sum_y, mut sum_x2, mut sum_y2, mut sum_xy) = (0.0, 0.0, 0.0, 0.0, 0.0, 0.0);
    for rings in polygons {
        for (r, ring) in rings.iter().enumerate() {
            let (mut a, mut sx, mut sy, mut x2, mut y2, mut xy) = (0.0, 0.0, 0.0, 0.0, 0.0, 0.0);
            for w in ring.windows(2) {
                let ((x0, y0), (x1, y1)) = (w[0], w[1]);
                let cross = x0 * y1 - x1 * y0;
                a += cross;
                sx += (x0 + x1) * cross;
                sy += (y0 + y1) * cross;
                x2 += (x0 * x0 + x0 * x1 + x1 * x1) * cross;
                y2 += (y0 * y0 + y0 * y1 + y1 * y1) * cross;
                xy += (x0 * y1 + 2.0 * x0 * y0 + 2.0 * x1 * y1 + x1 * y0) * cross;
            }
            let sign = if (r == 0) == (a >= 0.0) { 1.0 } else { -1.0 };
            area += sign * a / 2.0;
            sum_x += sign * sx / 6.0;
            sum_y += sign * sy / 6.0;
            sum_x2 += sign * x2 / 12.0;
            sum_y2 += sign * y2 / 12.0;
            sum_xy += sign * xy / 24.0;
        }
    }
    if area.is_nan() || area <= 0.0 || area.is_infinite() {
        return None;
    }
    let (cx, cy) = (sum_x / area, sum_y / area);
    let var_x = sum_x2 / area - cx * cx;
    let var_y = sum_y2 / area - cy * cy;
    let cov = sum_xy / area - cx * cy;
    let (trace, disc) = (var_x + var_y, java_hypot(var_x - var_y, 2.0 * cov));
    let (l0, l1) = (java_max0((trace + disc) / 2.0), java_max0((trace - disc) / 2.0));
    let (mut v0, mut v1);
    if cov.abs() < 1e-12 {
        (v0, v1) = if var_x >= var_y { ((1.0, 0.0), (0.0, 1.0)) } else { ((0.0, 1.0), (1.0, 0.0)) };
    } else {
        let unit = |l: f64| {
            let v: (f64, f64) = (cov, l - var_x);
            let n = java_hypot(v.0, v.1);
            (v.0 / n, v.1 / n)
        };
        (v0, v1) = (unit(l0), unit(l1));
    }
    for v in [&mut v0, &mut v1] {
        if v.0 < 0.0 {
            *v = (-v.0, -v.1);
        }
    }
    let (r0, r1) = (2.0 * l0.sqrt(), 2.0 * l1.sqrt());
    Some([cx, cy, r0 * v0.0, r0 * v0.1, r1 * v1.0, r1 * v1.1])
}

/// `String.format(Locale.ROOT, "%.4f", v)`: the shortest decimal that reads
/// back as `v`, rounded half up to four places.
fn fixed4(v: f64) -> String {
    if !v.is_finite() {
        return if v.is_nan() {
            "NaN".into()
        } else if v > 0.0 {
            "Infinity".into()
        } else {
            "-Infinity".into()
        };
    }
    let text = crate::javafmt::double_to_string(v.abs());
    let (mantissa, exponent) = text.split_once('E').map_or((text.as_str(), 0), |(m, e)| (m, e.parse::<i64>().unwrap_or(0)));
    let point = mantissa.find('.').unwrap_or(mantissa.len()) as i64 + exponent;
    let digits: Vec<u8> = mantissa.bytes().filter(u8::is_ascii_digit).map(|b| b - b'0').collect();
    // The digits of round(|v| * 10^4), most significant first.
    let keep = point + 4;
    let mut kept: Vec<u8> = (0..keep.max(0)).map(|i| digits.get(i as usize).copied().unwrap_or(0)).collect();
    let next = if keep < 0 { 0 } else { digits.get(keep as usize).copied().unwrap_or(0) };
    if next >= 5 {
        let mut i = kept.len();
        loop {
            if i == 0 {
                kept.insert(0, 1);
                break;
            }
            i -= 1;
            if kept[i] == 9 {
                kept[i] = 0;
            } else {
                kept[i] += 1;
                break;
            }
        }
    }
    while kept.len() < 5 {
        kept.insert(0, 0);
    }
    let digits: String = kept.iter().map(|d| char::from(b'0' + d)).collect();
    let (whole, fraction) = digits.split_at(digits.len() - 4);
    let whole = whole.trim_start_matches('0');
    format!("{}{}.{fraction}", if v.is_sign_negative() { "-" } else { "" }, if whole.is_empty() { "0" } else { whole })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hypot_is_java_s() {
        // Values Java's Math.hypot gives (JDK 25).
        assert_eq!(java_hypot(3.0, 4.0), 5.0);
        assert_eq!(java_hypot(1e300, 1e300), 1.4142135623730952e300);
        assert_eq!(java_hypot(1e-310, 0.0), 1e-310);
        assert_eq!(java_hypot(f64::NAN, f64::INFINITY), f64::INFINITY);
        assert!(java_hypot(f64::NAN, 1.0).is_nan());
    }

    #[test]
    fn four_places_round_half_up_from_the_shortest_decimal() {
        assert_eq!(fixed4(205.0), "205.0000");
        assert_eq!(fixed4(199.22649730810374), "199.2265");
        assert_eq!(fixed4(0.00005), "0.0001");
        assert_eq!(fixed4(1.00005), "1.0001");
        assert_eq!(fixed4(-0.00001), "-0.0000");
        assert_eq!(fixed4(9.99996), "10.0000");
        assert_eq!(fixed4(1e-9), "0.0000");
        assert_eq!(fixed4(12345678.9), "12345678.9000");
    }

    #[test]
    fn a_square_is_measured_on_its_polygon_and_its_pixels() {
        let quad = Quad {
            graph: Term::iri(DEFAULT_GRAPH),
            subject: Term::iri("http://ex/s"),
            predicate: Term::iri("http://www.opengis.net/ont/geosparql#asWKT"),
            object: Term::Literal(Literal::typed("POLYGON ((0 0, 10 0, 10 10, 0 10, 0 0))", super::super::WKT_LITERAL)),
        };
        let got: Vec<(String, String)> = feature_quads(&quad)
            .into_iter()
            .map(|q| match (q.predicate, q.object) {
                (Term::Iri(p), Term::Literal(l)) => (p.rsplit('/').next().unwrap().to_owned(), l.lexical().to_owned()),
                _ => unreachable!(),
            })
            .collect();
        let get = |name: &str| got.iter().find(|(p, _)| p == name).map(|(_, v)| v.as_str());
        assert_eq!(get("MeshSurface"), Some("100.0"));
        assert_eq!(get("PixelSurface"), Some("100.0"));
        assert_eq!(get("Perimeter"), Some("40.0"));
        assert_eq!(get("Maximum2DDiameter"), Some("14.142135623730951"));
        assert_eq!(get("Elongation"), Some("1.0"));
        assert_eq!(get("centroid"), Some("POINT(5.0000 5.0000)"));
        // A line, a collection of polygons and a degenerate polygon's ratios: none.
        for (text, none) in [("LINESTRING (0 0, 1 1)", true), ("GEOMETRYCOLLECTION (POLYGON ((0 0, 1 0, 1 1, 0 0)))", true)] {
            let q = Quad { object: Term::Literal(Literal::typed(text, super::super::WKT_LITERAL)), ..quad.clone() };
            assert_eq!(feature_quads(&q).is_empty(), none, "{text}");
        }
    }
}
