//! String comparison as Java compares strings: by UTF-16 code unit (SPEC §2).
//!
//! This differs from comparison by code point - Rust's own - only when a
//! supplementary character (two surrogate units, `D800`-`DFFF`) meets a
//! character of `U+E000`-`U+FFFF` at the first difference: by code unit the
//! supplementary character comes first. Ids are ranks in this order.

use std::cmp::Ordering;

/// Compares `a` and `b` by UTF-16 code unit, as `String.compareTo`.
#[inline]
pub fn cmp(a: &str, b: &str) -> Ordering {
    let (x, y) = (a.as_bytes(), b.as_bytes());
    let common = x.iter().zip(y).take_while(|(p, q)| p == q).count();
    if common == x.len() || common == y.len() {
        // One is a prefix of the other, in bytes and so in code units.
        return x.len().cmp(&y.len());
    }
    if x[common] < 0x80 && y[common] < 0x80 {
        return x[common].cmp(&y[common]);
    }
    // The characters that differ start at the same byte in both.
    let mut start = common;
    while !a.is_char_boundary(start) {
        start -= 1;
    }
    let ca = a[start..].chars().next().expect("a character starts here") as u32;
    let cb = b[start..].chars().next().expect("a character starts here") as u32;
    match (ca >= 0x1_0000, cb >= 0x1_0000) {
        // A supplementary character's first unit is a high surrogate: below U+E000 and above the rest of the BMP.
        (true, false) => {
            if cb >= 0xE000 {
                Ordering::Less
            } else {
                Ordering::Greater
            }
        }
        (false, true) => {
            if ca >= 0xE000 {
                Ordering::Greater
            } else {
                Ordering::Less
            }
        }
        _ => ca.cmp(&cb),
    }
}

/// Compares as Java's `String.compareToIgnoreCase`: unit by unit, each mapped
/// to upper and then to lower case.
pub fn cmp_ignore_case(a: &str, b: &str) -> Ordering {
    let fold = |u: u16| -> u16 {
        match char::from_u32(u as u32) {
            // A surrogate has no case.
            None => u,
            Some(c) => {
                let up = single(c.to_uppercase()).unwrap_or(c);
                let low = single(up.to_lowercase()).unwrap_or(up);
                if (low as u32) < 0x1_0000 { low as u16 } else { u }
            }
        }
    };
    let (mut x, mut y) = (a.encode_utf16(), b.encode_utf16());
    loop {
        match (x.next(), y.next()) {
            (None, None) => return Ordering::Equal,
            (None, Some(_)) => return Ordering::Less,
            (Some(_), None) => return Ordering::Greater,
            (Some(p), Some(q)) => {
                if p != q {
                    let (p, q) = (fold(p), fold(q));
                    if p != q {
                        return p.cmp(&q);
                    }
                }
            }
        }
    }
}

/// The one character of a case mapping; `None` when it maps to several (Java maps a `char` to one `char`).
fn single(mut mapped: impl Iterator<Item = char>) -> Option<char> {
    let first = mapped.next()?;
    mapped.next().is_none().then_some(first)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The definition: compare the UTF-16 encodings.
    fn reference(a: &str, b: &str) -> Ordering {
        a.encode_utf16().cmp(b.encode_utf16())
    }

    #[test]
    fn the_specification_example() {
        // SPEC §2: <http://ex/😀> < <http://ex/！>, where code-point order says the opposite.
        assert_eq!(cmp("http://ex/😀", "http://ex/！"), Ordering::Less);
        assert_eq!("http://ex/😀".cmp("http://ex/！"), Ordering::Greater);
        assert_eq!(cmp("b10", "b2"), Ordering::Less);
    }

    #[test]
    fn agrees_with_the_utf16_encodings() {
        let samples = [
            "",
            "a",
            "A",
            "ab",
            "b",
            "é",
            "ée",
            "z",
            "\u{7ff}",
            "\u{800}",
            "\u{d7ff}",
            "\u{e000}",
            "\u{ffff}",
            "！",
            "😀",
            "😁",
            "\u{10000}",
            "\u{10ffff}",
            "a😀",
            "a\u{e000}",
            "a\u{d7ff}",
            "😀a",
            "\u{e000}a",
            "x\u{10000}y",
            "x\u{ffff}y",
            "x\u{fffd}",
            "日本語",
            "日本",
            "http://ex/a",
            "http://ex/b",
            "http://ex/",
        ];
        for a in samples {
            for b in samples {
                assert_eq!(cmp(a, b), reference(a, b), "{a:?} vs {b:?}");
            }
        }
    }

    #[test]
    fn ignoring_case() {
        assert_eq!(cmp_ignore_case("en-US", "EN-us"), Ordering::Equal);
        assert_eq!(cmp_ignore_case("de", "EN"), Ordering::Less);
        assert_eq!(cmp_ignore_case("en", "en-GB"), Ordering::Less);
        assert_eq!(cmp_ignore_case("fr", "en-GB"), Ordering::Greater);
    }
}
