//! Numbers as the term order sees them (SPEC §6.2, rule 4): the lexical
//! spaces of the XSD numeric datatypes, as the reference's Jena reads them,
//! and the exact order of their values.

use std::cmp::Ordering;

use num_bigint::{BigInt, Sign};

/// A lexical form without the whitespace XSD's `collapse` facet removes
/// around it: space, tab, line feed, carriage return.
pub fn collapse(lexical: &str) -> &str {
    lexical.trim_matches([' ', '\t', '\n', '\r'])
}

/// The value of an `xsd:integer` lexical form: `[+-]?[0-9]+`.
pub fn parse_integer(lexical: &str) -> Option<BigInt> {
    let s = collapse(lexical);
    let digits = s.strip_prefix(['+', '-']).unwrap_or(s);
    if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let magnitude = BigInt::parse_bytes(digits.as_bytes(), 10)?;
    Some(if s.starts_with('-') { -magnitude } else { magnitude })
}

/// Whether `datatype`, the local name of an XSD datatype, is `xsd:integer` or
/// one of the twelve types derived from it.
pub fn is_integer_type(datatype: &str) -> bool {
    integer_range(datatype).is_some()
}

/// The range of the integer type with local name `datatype`: its least and
/// greatest values, `None` where it has no bound.
fn integer_range(datatype: &str) -> Option<(Option<i128>, Option<i128>)> {
    Some(match datatype {
        "integer" => (None, None),
        "nonPositiveInteger" => (None, Some(0)),
        "negativeInteger" => (None, Some(-1)),
        "nonNegativeInteger" => (Some(0), None),
        "positiveInteger" => (Some(1), None),
        "long" => (Some(i64::MIN as i128), Some(i64::MAX as i128)),
        "int" => (Some(i32::MIN as i128), Some(i32::MAX as i128)),
        "short" => (Some(i16::MIN as i128), Some(i16::MAX as i128)),
        "byte" => (Some(i8::MIN as i128), Some(i8::MAX as i128)),
        "unsignedLong" => (Some(0), Some(u64::MAX as i128)),
        "unsignedInt" => (Some(0), Some(u32::MAX as i128)),
        "unsignedShort" => (Some(0), Some(u16::MAX as i128)),
        "unsignedByte" => (Some(0), Some(u8::MAX as i128)),
        _ => return None,
    })
}

/// The value of a lexical form of the integer type with local name
/// `datatype`; `None` when it is not in that type's lexical space or range.
pub fn parse_integer_of(datatype: &str, lexical: &str) -> Option<BigInt> {
    let (min, max) = integer_range(datatype)?;
    let v = parse_integer(lexical)?;
    if min.is_some_and(|m| v < BigInt::from(m)) || max.is_some_and(|m| v > BigInt::from(m)) {
        return None;
    }
    Some(v)
}

/// The value of an `xsd:decimal` lexical form, `[+-]?([0-9]+(\.[0-9]*)?|\.[0-9]+)`,
/// as an integer and the count of digits after the point.
pub fn parse_decimal(lexical: &str) -> Option<(BigInt, u32)> {
    let s = collapse(lexical);
    let unsigned = s.strip_prefix(['+', '-']).unwrap_or(s);
    let (int, frac) = unsigned.split_once('.').unwrap_or((unsigned, ""));
    if (int.is_empty() && frac.is_empty()) || !int.bytes().chain(frac.bytes()).all(|b| b.is_ascii_digit()) {
        return None;
    }
    let digits = format!("{int}{frac}");
    let magnitude = BigInt::parse_bytes(digits.as_bytes(), 10)?;
    Some((if s.starts_with('-') { -magnitude } else { magnitude }, frac.len() as u32))
}

/// Whether `s` is a decimal or scientific numeral as both XSD's validator and
/// Java's `parseDouble` take it: `[+-]?([0-9]+(\.[0-9]*)?|\.[0-9]+)([eE][+-]?[0-9]+)?`.
fn is_float_numeral(s: &str) -> bool {
    let s = s.strip_prefix(['+', '-']).unwrap_or(s);
    let (mantissa, exponent) = match s.find(['e', 'E']) {
        Some(i) => (&s[..i], Some(&s[i + 1..])),
        None => (s, None),
    };
    let (int, frac) = mantissa.split_once('.').unwrap_or((mantissa, ""));
    if (int.is_empty() && frac.is_empty()) || !int.bytes().chain(frac.bytes()).all(|b| b.is_ascii_digit()) {
        return false;
    }
    match exponent {
        None => true,
        Some(e) => {
            let e = e.strip_prefix(['+', '-']).unwrap_or(e);
            !e.is_empty() && e.bytes().all(|b| b.is_ascii_digit())
        }
    }
}

/// The value of an `xsd:double` lexical form, read as Java reads it: a
/// numeral out of a double's range is an infinity or a zero, not an error.
pub fn parse_double(lexical: &str) -> Option<f64> {
    match collapse(lexical) {
        "INF" | "+INF" => Some(f64::INFINITY),
        "-INF" => Some(f64::NEG_INFINITY),
        "NaN" => Some(f64::NAN),
        s if is_float_numeral(s) => s.parse().ok(),
        _ => None,
    }
}

/// The value of an `xsd:float` lexical form.
pub fn parse_float(lexical: &str) -> Option<f32> {
    match collapse(lexical) {
        "INF" | "+INF" => Some(f32::INFINITY),
        "-INF" => Some(f32::NEG_INFINITY),
        "NaN" => Some(f32::NAN),
        s if is_float_numeral(s) => s.parse().ok(),
        _ => None,
    }
}

/// The value of an `xsd:boolean` lexical form.
pub fn parse_boolean(lexical: &str) -> Option<bool> {
    match collapse(lexical) {
        "true" | "1" => Some(true),
        "false" | "0" => Some(false),
        _ => None,
    }
}

/// A numeric value, exactly.
#[derive(Clone, Debug)]
pub enum Number {
    /// `-INF` of a float or a double.
    NegInf,
    /// An integer of any size.
    Int(BigInt),
    /// `unscaled / 10^scale`.
    Dec {
        /// The digits, as an integer.
        unscaled: BigInt,
        /// The power of ten they are divided by.
        scale: u32,
    },
    /// A finite float or double: it is exactly this double.
    Bin(f64),
    /// `+INF`.
    PosInf,
    /// `NaN`.
    NaN,
}

impl Number {
    /// The value of a float or a double.
    pub fn from_f64(v: f64) -> Self {
        if v.is_nan() {
            Number::NaN
        } else if v == f64::INFINITY {
            Number::PosInf
        } else if v == f64::NEG_INFINITY {
            Number::NegInf
        } else {
            Number::Bin(v)
        }
    }

    /// `-INF` = 0, finite = 1, `+INF` = 2, `NaN` = 3.
    fn rank(&self) -> u8 {
        match self {
            Number::NegInf => 0,
            Number::PosInf => 2,
            Number::NaN => 3,
            _ => 1,
        }
    }

    /// A finite value as `n / (10^t * 2^b)`.
    fn ratio(&self) -> (BigInt, u32, u32) {
        match self {
            Number::Int(v) => (v.clone(), 0, 0),
            Number::Dec { unscaled, scale } => (unscaled.clone(), *scale, 0),
            Number::Bin(v) => {
                let bits = v.to_bits();
                let exponent = ((bits >> 52) & 0x7FF) as i32;
                let fraction = bits & ((1 << 52) - 1);
                // m * 2^e, with the implicit bit of a normal number.
                let (m, e) = if exponent == 0 { (fraction, -1074) } else { (fraction | (1 << 52), exponent - 1075) };
                let m = BigInt::from_biguint(if v.is_sign_negative() { Sign::Minus } else { Sign::Plus }, m.into());
                if e >= 0 { (m << e as usize, 0, 0) } else { (m, 0, (-e) as u32) }
            }
            _ => unreachable!("only finite values have a ratio"),
        }
    }

    fn sign(&self) -> Ordering {
        match self {
            Number::Int(v) | Number::Dec { unscaled: v, .. } => v.sign().cmp(&Sign::NoSign),
            Number::Bin(v) => v.partial_cmp(&0.0).expect("finite"),
            _ => unreachable!("only finite values have a sign"),
        }
    }

    /// The exact order of two numbers: `-INF < finite < +INF < NaN`, finite
    /// values by value whatever their datatypes. `Equal` for value-equal ones.
    pub fn exact_cmp(&self, other: &Number) -> Ordering {
        let by_rank = self.rank().cmp(&other.rank());
        if by_rank != Ordering::Equal || self.rank() != 1 {
            return by_rank;
        }
        match (self, other) {
            // -0.0 and 0.0 are one value.
            (Number::Bin(x), Number::Bin(y)) => x.partial_cmp(y).expect("finite"),
            (Number::Int(x), Number::Int(y)) => x.cmp(y),
            _ => {
                let by_sign = self.sign().cmp(&other.sign());
                if by_sign != Ordering::Equal {
                    return by_sign;
                }
                let (n1, t1, b1) = self.ratio();
                let (n2, t2, b2) = other.ratio();
                // n1 / (10^t1 2^b1) against n2 / (10^t2 2^b2), cross-multiplied.
                let ten = BigInt::from(10u32);
                let left = (n1 * ten.pow(t2)) << b2 as usize;
                let right = (n2 * ten.pow(t1)) << b1 as usize;
                left.cmp(&right)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dec(s: &str) -> Number {
        let (unscaled, scale) = parse_decimal(s).unwrap();
        Number::Dec { unscaled, scale }
    }

    fn int(s: &str) -> Number {
        Number::Int(parse_integer(s).unwrap())
    }

    #[test]
    fn lexical_spaces() {
        for ok in ["0", "-0", "+5", "007", " 6 ", "\t12\n", "123456789012345678901234567890"] {
            assert!(parse_integer(ok).is_some(), "{ok:?}");
        }
        for bad in ["", "+", "1.0", "1e3", "abc", "1 2", "0x10", "\u{b}5", "٣"] {
            assert!(parse_integer(bad).is_none(), "{bad:?}");
        }
        for ok in ["0.0", "1.50", "-0.0", "100.000", "1.", ".5", "+.5", "7", " 3.14 "] {
            assert!(parse_decimal(ok).is_some(), "{ok:?}");
        }
        for bad in ["", ".", "+", "1e3", "1.2.3", "INF", "1,5"] {
            assert!(parse_decimal(bad).is_none(), "{bad:?}");
        }
        for ok in ["0", "-0.0", "1.0E10", "1e400", "1E-400", "INF", "-INF", "+INF", "NaN", " 5.5 ", ".5e1", "5.", "1.e5", "+1e+5"] {
            assert!(parse_double(ok).is_some(), "{ok:?}");
        }
        for bad in ["", "x", "inf", "Infinity", "nan", "NAN", "1e", "e5", ".", "0x1p3", "1.0f", "1d", "--1", "1 e5", "+-1"] {
            assert!(parse_double(bad).is_none(), "{bad:?}");
            assert!(parse_float(bad).is_none(), "{bad:?}");
        }
        assert_eq!(parse_double("1e400"), Some(f64::INFINITY));
        assert_eq!(parse_float("1e39"), Some(f32::INFINITY));
        assert_eq!(parse_float("16777217"), Some(16777216.0));
        for (s, v) in [
            ("true", Some(true)),
            ("1", Some(true)),
            ("false", Some(false)),
            ("0", Some(false)),
            (" true ", Some(true)),
            ("TRUE", None),
            ("yes", None),
        ] {
            assert_eq!(parse_boolean(s), v, "{s:?}");
        }
    }

    #[test]
    fn integer_types_have_their_ranges() {
        assert!(parse_integer_of("int", "2147483647").is_some());
        assert!(parse_integer_of("int", "2147483648").is_none());
        assert!(parse_integer_of("int", "-2147483648").is_some());
        assert!(parse_integer_of("byte", "300").is_none());
        assert!(parse_integer_of("unsignedInt", "-1").is_none());
        assert!(parse_integer_of("unsignedLong", "18446744073709551615").is_some());
        assert!(parse_integer_of("unsignedLong", "18446744073709551616").is_none());
        assert!(parse_integer_of("positiveInteger", "0").is_none());
        assert!(parse_integer_of("nonNegativeInteger", "-0").is_some());
        assert!(parse_integer_of("negativeInteger", "-1").is_some());
        assert!(parse_integer_of("nonPositiveInteger", "1").is_none());
        assert!(parse_integer_of("integer", "-99999999999999999999999999999999999999999").is_some());
        assert!(parse_integer_of("decimal", "1").is_none());
        assert!(is_integer_type("unsignedShort") && !is_integer_type("float"));
    }

    #[test]
    fn exact_order_across_datatypes() {
        use Ordering::*;
        // SPEC Appendix A: -7 < 1.5 (double) < 2.5 (float) < 3.14 < 42 < 9000000000 < 12345678901234567890123.
        let chain = [
            Number::NegInf,
            int("-7"),
            Number::Bin(1.5),
            Number::Bin(2.5f32 as f64),
            dec("3.14"),
            int("42"),
            int("9000000000"),
            int("12345678901234567890123"),
            Number::Bin(1e300),
            Number::PosInf,
            Number::NaN,
        ];
        for (i, a) in chain.iter().enumerate() {
            for (j, b) in chain.iter().enumerate() {
                assert_eq!(a.exact_cmp(b), i.cmp(&j), "{a:?} vs {b:?}");
            }
        }
        // Value-equal across datatypes.
        assert_eq!(int("1").exact_cmp(&dec("1.00")), Equal);
        assert_eq!(int("1").exact_cmp(&Number::Bin(1.0)), Equal);
        assert_eq!(dec("0.5").exact_cmp(&Number::Bin(0.5)), Equal);
        assert_eq!(dec("-0.0").exact_cmp(&Number::Bin(0.0)), Equal);
        assert_eq!(Number::Bin(-0.0).exact_cmp(&Number::Bin(0.0)), Equal);
        assert_eq!(int("0").exact_cmp(&Number::Bin(-0.0)), Equal);
        // 0.1 as a double is a little more than 0.1, and as a float a little more than that.
        assert_eq!(dec("0.1").exact_cmp(&Number::Bin(0.1)), Less);
        assert_eq!(Number::Bin(0.1).exact_cmp(&Number::Bin(0.1f32 as f64)), Less);
        // SPEC §6.2 rule 4: exact, not promoted - the float lies strictly between the two decimals.
        let float = Number::Bin(parse_float("0.10000000005").unwrap() as f64);
        let (low, high) = (dec("0.100000000099"), dec("0.10000000010"));
        assert_eq!(low.exact_cmp(&high), Less);
        assert_ne!(low.exact_cmp(&float), Equal);
        assert_ne!(float.exact_cmp(&high), Equal);
        // The smallest double, and a decimal just below it.
        assert_eq!(Number::Bin(4.9e-324).exact_cmp(&dec("0.0")), Greater);
        assert_eq!(Number::Bin(1e23).exact_cmp(&int("100000000000000000000000")), Less);
        assert_eq!(Number::Bin(-1e23).exact_cmp(&int("-100000000000000000000000")), Greater);
        assert_eq!(Number::Bin(9007199254740992.0).exact_cmp(&int("9007199254740993")), Less);
    }
}
