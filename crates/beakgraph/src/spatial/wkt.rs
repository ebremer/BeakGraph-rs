//! Well-known text, read as JTS 1.20's `WKTReader` reads it (the reference's
//! reader): what it takes, the geometry it makes, and what it refuses -
//! an unclosed ring, a ring of fewer than three points, a line of one, a
//! point of two - so that a store indexes the geometries the reference's
//! does and passes over the others. A collection may be written within one
//! as deep as a text is long; what is in it is read as a part of the
//! outermost one, so that neither reading a geometry nor going over it takes
//! stack for each: 50,000 of them ended the process.

/// A point.
pub type Coord = (f64, f64);

/// A geometry, as far as its points and parts go (its Z and M are read and dropped).
#[derive(Clone, Debug, PartialEq)]
pub enum Geometry {
    /// A point; `None` when empty.
    Point(Option<Coord>),
    /// A line string or a linear ring (`LINEARRING`): no points, or two or more.
    Line(Vec<Coord>),
    /// A polygon: its shell, then its holes; none when empty.
    Polygon(Vec<Vec<Coord>>),
    /// A multi-point, multi-line string, multi-polygon or geometry
    /// collection: its parts, and those of the collections within it, none of
    /// which is one.
    Collection(Vec<Geometry>),
}

impl Geometry {
    /// Whether it has no point (`Geometry.isEmpty`).
    pub fn is_empty(&self) -> bool {
        match self {
            Geometry::Point(p) => p.is_none(),
            Geometry::Line(points) => points.is_empty(),
            Geometry::Polygon(rings) => rings.first().is_none_or(Vec::is_empty),
            Geometry::Collection(parts) => parts.iter().all(Geometry::is_empty),
        }
    }
}

/// One token, as `java.io.StreamTokenizer` set up by `WKTReader` cuts the text.
#[derive(Clone, Debug, PartialEq)]
enum Tok {
    Word(String),
    Char(char),
    End,
}

struct Reader<'a> {
    chars: std::iter::Peekable<std::str::Chars<'a>>,
    back: Option<Tok>,
}

/// A word character: letters, digits, `-`, `+`, `.`, Latin-1's 160 to 255,
/// and, as `StreamTokenizer` takes every character past 255, those too.
fn is_word(c: char) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, '-' | '+' | '.') || (c as u32) >= 160
}

impl Reader<'_> {
    fn next(&mut self) -> Tok {
        if let Some(t) = self.back.take() {
            return t;
        }
        loop {
            let Some(&c) = self.chars.peek() else { return Tok::End };
            if (c as u32) <= 32 {
                self.chars.next();
            } else if c == '#' {
                // A comment, to the end of the line.
                while let Some(&c) = self.chars.peek() {
                    if c == '\n' || c == '\r' {
                        break;
                    }
                    self.chars.next();
                }
            } else if is_word(c) {
                let mut w = String::new();
                while let Some(&c) = self.chars.peek().filter(|&&c| is_word(c)) {
                    w.push(c);
                    self.chars.next();
                }
                return Tok::Word(w);
            } else {
                self.chars.next();
                return Tok::Char(c);
            }
        }
    }

    fn push_back(&mut self, t: Tok) {
        self.back = Some(t);
    }

    /// `getNextWord`: a word (EMPTY whatever its case), or `(`, `)` or `,`.
    fn word(&mut self) -> Result<String, ()> {
        match self.next() {
            Tok::Word(w) if w.eq_ignore_ascii_case("EMPTY") => Ok("EMPTY".to_owned()),
            Tok::Word(w) => Ok(w),
            Tok::Char(c @ ('(' | ')' | ',')) => Ok(c.to_string()),
            _ => Err(()),
        }
    }

    fn look_ahead_word(&mut self) -> Result<String, ()> {
        let t = self.next();
        let w = match &t {
            Tok::Word(w) if w.eq_ignore_ascii_case("EMPTY") => "EMPTY".to_owned(),
            Tok::Word(w) => w.clone(),
            Tok::Char(c @ ('(' | ')' | ',')) => c.to_string(),
            _ => return Err(()),
        };
        self.push_back(t);
        Ok(w)
    }

    fn is_word_next(&mut self) -> bool {
        let t = self.next();
        let word = matches!(t, Tok::Word(_));
        self.push_back(t);
        word
    }

    fn is_opener_next(&mut self) -> bool {
        let t = self.next();
        let open = t == Tok::Char('(');
        self.push_back(t);
        open
    }

    /// `getNextNumber`: `NaN` in any case, else what `Double.parseDouble` takes.
    fn number(&mut self) -> Result<f64, ()> {
        match self.next() {
            Tok::Word(w) if w.eq_ignore_ascii_case("NaN") => Ok(f64::NAN),
            Tok::Word(w) => java_double(&w).ok_or(()),
            _ => Err(()),
        }
    }

    fn empty_or_opener(&mut self) -> Result<bool, ()> {
        let mut w = self.word()?;
        if w.eq_ignore_ascii_case("Z") || w.eq_ignore_ascii_case("M") || w.eq_ignore_ascii_case("ZM") {
            w = self.word()?;
        }
        match w.as_str() {
            "EMPTY" => Ok(true),
            "(" => Ok(false),
            _ => Err(()),
        }
    }

    /// `,` (true) or `)` (false).
    fn closer_or_comma(&mut self) -> Result<bool, ()> {
        match self.word()?.as_str() {
            "," => Ok(true),
            ")" => Ok(false),
            _ => Err(()),
        }
    }
}

/// What a coordinate holds besides X and Y.
#[derive(Clone, Copy)]
struct Ordinates {
    z: bool,
    m: bool,
}

impl Ordinates {
    fn xy(self) -> bool {
        !self.z && !self.m
    }
}

/// `Double.parseDouble` on a token: an optional sign, digits with at most one
/// point, an optional exponent and an optional `f`/`d` suffix, or
/// `Infinity` (in that case only). A hexadecimal number is refused here.
fn java_double(w: &str) -> Option<f64> {
    let body = w.strip_suffix(['f', 'F', 'd', 'D']).unwrap_or(w);
    let unsigned = body.strip_prefix(['+', '-']).unwrap_or(body);
    if unsigned == "Infinity" {
        return Some(if body.starts_with('-') { f64::NEG_INFINITY } else { f64::INFINITY });
    }
    if unsigned == "NaN" {
        return Some(f64::NAN);
    }
    // Only the decimal form: Rust also takes "inf", "nan" and other spellings Java refuses.
    let (mantissa, exponent) = match unsigned.find(['e', 'E']) {
        Some(i) => (&unsigned[..i], Some(&unsigned[i + 1..])),
        None => (unsigned, None),
    };
    let digits = mantissa.bytes().filter(u8::is_ascii_digit).count();
    let points = mantissa.bytes().filter(|&b| b == b'.').count();
    if digits == 0 || points > 1 || digits + points != mantissa.len() {
        return None;
    }
    if let Some(e) = exponent {
        let e = e.strip_prefix(['+', '-']).unwrap_or(e);
        if e.is_empty() || !e.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
    }
    body.parse::<f64>().ok()
}

/// Reads `text` as JTS's `WKTReader` reads it; `None` where it throws.
pub fn read(text: &str) -> Option<Geometry> {
    let mut r = Reader { chars: text.chars().peekable(), back: None };
    whole(&mut r).ok()
}

/// A geometry, the geometry collections within it opened into one.
fn whole(r: &mut Reader<'_>) -> Result<Geometry, ()> {
    let mut parts = match tagged(r)? {
        Tagged::Whole(g) => return Ok(g),
        Tagged::Opened => Vec::new(),
    };
    // The collections open, the outermost first.
    let mut open = 1usize;
    while open > 0 {
        match tagged(r)? {
            Tagged::Opened => {
                open += 1;
                continue;
            }
            Tagged::Whole(Geometry::Collection(within)) => parts.extend(within),
            Tagged::Whole(g) => parts.push(g),
        }
        while open > 0 && !r.closer_or_comma()? {
            open -= 1;
        }
    }
    Ok(Geometry::Collection(parts))
}

/// What a type's name begins.
enum Tagged {
    Whole(Geometry),
    /// A geometry collection that is not empty: its parts follow.
    Opened,
}

fn tagged(r: &mut Reader<'_>) -> Result<Tagged, ()> {
    let kind = r.word()?.to_uppercase();
    let mut o = Ordinates { z: false, m: false };
    if kind.ends_with("ZM") {
        o = Ordinates { z: true, m: true };
    } else if kind.ends_with('Z') {
        o.z = true;
    } else if kind.ends_with('M') {
        o.m = true;
    }
    if o.xy() {
        // `getNextOrdinateFlags`: a Z, M or ZM word after the type.
        let next = r.look_ahead_word()?.to_uppercase();
        match next.as_str() {
            "Z" => {
                r.next();
                o.z = true;
            }
            "M" => {
                r.next();
                o.m = true;
            }
            "ZM" => {
                r.next();
                o = Ordinates { z: true, m: true };
            }
            _ => {}
        }
    }
    let is = |name: &str| -> Result<bool, ()> {
        let Some(modifiers) = kind.strip_prefix(name) else { return Ok(false) };
        if matches!(modifiers, "" | "Z" | "M" | "ZM") { Ok(true) } else { Err(()) }
    };
    if is("GEOMETRYCOLLECTION")? {
        return Ok(if r.empty_or_opener()? { Tagged::Whole(Geometry::Collection(Vec::new())) } else { Tagged::Opened });
    }
    if is("POINT")? {
        let mut points = sequence(r, o)?;
        return match points.len() {
            0 => Ok(Geometry::Point(None)),
            1 => Ok(Geometry::Point(points.pop())),
            _ => Err(()), // "Point coordinate list must contain a single element"
        }
        .map(Tagged::Whole);
    }
    if is("LINESTRING")? {
        return line(sequence(r, o)?).map(Tagged::Whole);
    }
    if is("LINEARRING")? {
        return ring(sequence(r, o)?).map(|points| Tagged::Whole(Geometry::Line(points)));
    }
    if is("POLYGON")? {
        return polygon(r, o).map(Tagged::Whole);
    }
    if is("MULTIPOINT")? {
        return multipoint(r, o).map(Tagged::Whole);
    }
    if is("MULTILINESTRING")? {
        return collection(r, |r| line(sequence(r, o)?)).map(Tagged::Whole);
    }
    if is("MULTIPOLYGON")? {
        return collection(r, |r| polygon(r, o)).map(Tagged::Whole);
    }
    Err(()) // "Unknown geometry type"
}

fn multipoint(r: &mut Reader<'_>, o: Ordinates) -> Result<Geometry, ()> {
    if r.empty_or_opener()? {
        return Ok(Geometry::Collection(Vec::new()));
    }
    // The old JTS form, coordinates without their own parentheses.
    let next = r.look_ahead_word()?;
    if next != "(" && next != "EMPTY" {
        let mut points = Vec::new();
        loop {
            points.push(Geometry::Point(Some(coordinate(r, o, true)?)));
            if !r.closer_or_comma()? {
                break;
            }
        }
        return Ok(Geometry::Collection(points));
    }
    let mut points = Vec::new();
    loop {
        let mut seq = sequence(r, o)?;
        points.push(match seq.len() {
            0 => Geometry::Point(None),
            1 => Geometry::Point(seq.pop()),
            _ => return Err(()),
        });
        if !r.closer_or_comma()? {
            break;
        }
    }
    Ok(Geometry::Collection(points))
}

fn collection(r: &mut Reader<'_>, mut part: impl FnMut(&mut Reader<'_>) -> Result<Geometry, ()>) -> Result<Geometry, ()> {
    if r.empty_or_opener()? {
        return Ok(Geometry::Collection(Vec::new()));
    }
    let mut parts = Vec::new();
    loop {
        parts.push(part(r)?);
        if !r.closer_or_comma()? {
            break;
        }
    }
    Ok(Geometry::Collection(parts))
}

fn polygon(r: &mut Reader<'_>, o: Ordinates) -> Result<Geometry, ()> {
    if r.empty_or_opener()? {
        return Ok(Geometry::Polygon(Vec::new()));
    }
    let mut rings = vec![ring(sequence(r, o)?)?];
    while r.closer_or_comma()? {
        rings.push(ring(sequence(r, o)?)?);
    }
    if rings[0].is_empty() && rings[1..].iter().any(|h| !h.is_empty()) {
        return Err(()); // "shell is empty but holes are not"
    }
    Ok(Geometry::Polygon(if rings[0].is_empty() { Vec::new() } else { rings }))
}

/// A line string: no points or two and more.
fn line(points: Vec<Coord>) -> Result<Geometry, ()> {
    if points.len() == 1 {
        return Err(());
    }
    Ok(Geometry::Line(points))
}

/// A linear ring: no points, or three and more (JTS 1.20's
/// `LinearRing.MINIMUM_VALID_SIZE`), the last the first.
fn ring(points: Vec<Coord>) -> Result<Vec<Coord>, ()> {
    if points.is_empty() {
        return Ok(points);
    }
    let (first, last) = (points[0], points[points.len() - 1]);
    if first.0 != last.0 || first.1 != last.1 || points.len() < 3 {
        return Err(());
    }
    Ok(points)
}

/// `getCoordinateSequence`: `EMPTY`, or coordinates in parentheses.
fn sequence(r: &mut Reader<'_>, o: Ordinates) -> Result<Vec<Coord>, ()> {
    if r.empty_or_opener()? {
        return Ok(Vec::new());
    }
    let mut points = Vec::new();
    loop {
        points.push(coordinate(r, o, false)?);
        if !r.closer_or_comma()? {
            break;
        }
    }
    Ok(points)
}

/// `getCoordinate`: X, Y, and what the ordinates add; in the old JTS form a
/// third number of a plain coordinate is its Z.
fn coordinate(r: &mut Reader<'_>, o: Ordinates, try_paren: bool) -> Result<Coord, ()> {
    let opened = try_paren && r.is_opener_next();
    if opened {
        r.next();
    }
    let (x, y) = (r.number()?, r.number()?);
    if o.z {
        r.number()?;
    }
    if o.m {
        r.number()?;
    }
    if o.xy() && r.is_word_next() {
        r.number()?;
    }
    if opened && r.word()? != ")" {
        return Err(());
    }
    Ok((x, y))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_jts_reads_and_refuses() {
        assert_eq!(read("POINT (1 2)"), Some(Geometry::Point(Some((1.0, 2.0)))));
        assert_eq!(read("point(1 2 3)"), Some(Geometry::Point(Some((1.0, 2.0)))));
        assert_eq!(read("POINT Z (1 2 3)"), Some(Geometry::Point(Some((1.0, 2.0)))));
        assert_eq!(read("POINT ZM (1 2 3 4)"), Some(Geometry::Point(Some((1.0, 2.0)))));
        assert_eq!(read("POINT EMPTY"), Some(Geometry::Point(None)));
        assert_eq!(read("POINT (1e2 -2.5d) trailing"), Some(Geometry::Point(Some((100.0, -2.5)))));
        assert_eq!(read("MULTIPOINT (1 2, 3 4)").map(|g| g.is_empty()), Some(false));
        assert_eq!(read("MULTIPOINT ((1 2), (3 4))").map(|g| g.is_empty()), Some(false));
        assert!(read("POLYGON ((0 0, 1 0, 1 1, 0 0))").is_some());
        assert!(read("POLYGON ((0 0, 1 0, 1 1, 0 1))").is_none(), "unclosed");
        assert!(read("POLYGON ((0 0, 1 0, 0 0))").is_some(), "three points, as JTS 1.20 takes them");
        assert!(read("POLYGON ((0 0, 0 0))").is_none(), "two points");
        assert!(read("LINESTRING (0 0)").is_none(), "one point");
        assert!(read("POINT (1 2, 3 4)").is_none(), "two points");
        assert!(read("POINT (inf 2)").is_none(), "Java's spellings only");
        assert!(read("POINTS (1 2)").is_none());
        assert!(read("CIRCLE (1 2)").is_none());
        assert!(read("POINT").is_none());
        let gc = read("GEOMETRYCOLLECTION (POINT (1 1), MULTIPOLYGON (((0 0, 2 0, 2 2, 0 0)), EMPTY))").unwrap();
        assert!(!gc.is_empty());
        assert!(read("GEOMETRYCOLLECTION EMPTY").unwrap().is_empty());
    }

    /// A collection in a collection, whatever is around it, and as deep as a text may write one.
    #[test]
    fn collections_within_one_another() {
        let point = |x: f64| Geometry::Point(Some((x, x)));
        let nested =
            "GEOMETRYCOLLECTION (POINT (1 1), geometrycollection z (MULTIPOINT ((2 2), EMPTY), GEOMETRYCOLLECTION EMPTY), POINT (3 3))";
        assert_eq!(read(nested), Some(Geometry::Collection(vec![point(1.0), point(2.0), Geometry::Point(None), point(3.0)])));
        for refused in [
            "GEOMETRYCOLLECTION (POINT (1 1)",
            "GEOMETRYCOLLECTION ()",
            "GEOMETRYCOLLECTION (POINT (1 1), )",
            "GEOMETRYCOLLECTION (GEOMETRYCOLLECTION (POINT (1 1))",
            "GEOMETRYCOLLECTION (GEOMETRYCOLLECTION (POINT (1 1)) POINT (1 1))",
            "GEOMETRYCOLLECTIONS (POINT (1 1))",
        ] {
            assert_eq!(read(refused), None, "{refused}");
        }
        const DEEP: usize = 1_000_000;
        let deep = "GEOMETRYCOLLECTION(".repeat(DEEP) + "POINT(1 1)" + &")".repeat(DEEP);
        assert_eq!(read(&deep), Some(Geometry::Collection(vec![point(1.0)])));
        assert_eq!(read(&deep[..deep.len() - 1]), None, "one left open");
        let empty = "GEOMETRYCOLLECTION(".repeat(DEEP) + "GEOMETRYCOLLECTION EMPTY" + &")".repeat(DEEP);
        assert!(read(&empty).unwrap().is_empty());
    }
}
