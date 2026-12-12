//! Numbers printed as Java prints them.
//!
//! A store keeps `xsd:float` and `xsd:double` objects by value (SPEC §9.3),
//! and the reference reader gives the value its lexical form back with
//! `Float.toString` / `Double.toString`. A term is its lexical form, so a
//! reader that printed `1e23` where Java prints `1.0E23` would hand out a
//! different term. This module reproduces Java's rendering (JDK 19 and later:
//! Raffaello Giulietti's shortest-decimal algorithm).

/// The decimal digits (no leading or trailing zeros) and the exponent `e` of
/// a finite, positive value written `d.ddd x 10^e`, as Rust's shortest
/// round-trip formatting gives them.
fn digits_of(scientific: &str) -> (String, i32) {
    let (mantissa, exponent) = scientific.split_once('e').expect("Rust's {:e} always has an exponent");
    let digits: String = mantissa.chars().filter(char::is_ascii_digit).collect();
    (digits, exponent.parse().expect("a decimal exponent"))
}

/// Java's layout of the digits `d1 d2 ...` of a value `d1.d2... x 10^exponent`:
/// plain notation from 10^-3 up to 10^7, "computerized scientific notation"
/// outside, and always at least one digit after the point.
fn layout(negative: bool, digits: &str, exponent: i32) -> String {
    let mut out = String::with_capacity(digits.len() + 8);
    if negative {
        out.push('-');
    }
    if (-3..7).contains(&exponent) {
        if exponent >= 0 {
            let int_len = exponent as usize + 1;
            if digits.len() > int_len {
                out.push_str(&digits[..int_len]);
                out.push('.');
                out.push_str(&digits[int_len..]);
            } else {
                out.push_str(digits);
                out.extend(std::iter::repeat_n('0', int_len - digits.len()));
                out.push_str(".0");
            }
        } else {
            out.push_str("0.");
            out.extend(std::iter::repeat_n('0', (-exponent - 1) as usize));
            out.push_str(digits);
        }
    } else {
        out.push_str(&digits[..1]);
        out.push('.');
        out.push_str(if digits.len() > 1 { &digits[1..] } else { "0" });
        out.push('E');
        out.push_str(&exponent.to_string());
    }
    out
}

/// The digits Java prints for a finite, positive value, given Rust's
/// renderings of it: `fmt(None)` the shortest decimal that reads back as the
/// value, `fmt(Some(p))` the value correctly rounded to `p` digits after the
/// first. `round_trips` says whether a decimal reads back as the value, and
/// `exact` is a precision at which the value's decimal expansion is complete.
///
/// Java (JDK 19 and later) takes, among the decimals that round to the value,
/// those of the least length - of length 2 when that is 1 - and of these the
/// one nearest to the value, the even one of two equally near. Rust's
/// shortest differs in exactly two cases:
///
/// * the shortest decimal has ONE digit: Java prints the nearest of two
///   digits (`4.9E-324`, where the shortest is `5e-324`);
/// * a tie: the value lies exactly halfway between two decimals of the least
///   length. Rust rounds the last digit up, Java to even (`284199.62` for the
///   float 284199.625).
fn java_digits(fmt: impl Fn(Option<usize>) -> String, round_trips: impl Fn(&str, i32) -> bool, exact: usize) -> (String, i32) {
    let shortest = digits_of(&fmt(None));
    let n = shortest.0.len();
    if n == 1 {
        // Correctly rounded to two digits (ties to even): the nearest of all, taken when it reads back.
        let (two, e) = digits_of(&fmt(Some(1)));
        if round_trips(&two, e) {
            let trimmed = two.trim_end_matches('0');
            if !trimmed.is_empty() {
                return (trimmed.to_owned(), e);
            }
        }
        // Else it lies on the narrow side of a power of two, and the one-digit decimal stands.
        return shortest;
    }
    // A tie shows as the digit 5 and then zeros after the n-th digit; look
    // closely only when the next three digits say it may be one.
    let (probe, e) = digits_of(&fmt(Some(n + 2)));
    if e != shortest.1 || !probe.ends_with("500") {
        return shortest;
    }
    let (full, _) = digits_of(&fmt(Some(exact)));
    let (head, rest) = full.split_at(n);
    if !rest.starts_with('5') || rest[1..].bytes().any(|b| b != b'0') {
        return shortest;
    }
    // Halfway between `head` and the decimal above it, which is what Rust printed.
    let even = (head.as_bytes()[n - 1] - b'0').is_multiple_of(2);
    if even && head != shortest.0 && round_trips(head, e) {
        return (head.to_owned(), e);
    }
    shortest
}

/// `Double.toString(v)`.
pub fn double_to_string(v: f64) -> String {
    if v.is_nan() {
        return "NaN".into();
    }
    if v.is_infinite() {
        return if v > 0.0 { "Infinity".into() } else { "-Infinity".into() };
    }
    if v == 0.0 {
        return if v.is_sign_negative() { "-0.0".into() } else { "0.0".into() };
    }
    let a = v.abs();
    let (digits, exponent) = java_digits(
        |precision| match precision {
            None => format!("{a:e}"),
            Some(p) => format!("{a:.p$e}"),
        },
        |d, e| format!("{}.{}e{e}", &d[..1], &d[1..]).parse::<f64>() == Ok(a),
        // A double's expansion has at most 767 significant digits.
        770,
    );
    layout(v < 0.0, &digits, exponent)
}

/// `Float.toString(v)`.
pub fn float_to_string(v: f32) -> String {
    if v.is_nan() {
        return "NaN".into();
    }
    if v.is_infinite() {
        return if v > 0.0 { "Infinity".into() } else { "-Infinity".into() };
    }
    if v == 0.0 {
        return if v.is_sign_negative() { "-0.0".into() } else { "0.0".into() };
    }
    let a = v.abs();
    let (digits, exponent) = java_digits(
        |precision| match precision {
            None => format!("{a:e}"),
            Some(p) => format!("{a:.p$e}"),
        },
        |d, e| format!("{}.{}e{e}", &d[..1], &d[1..]).parse::<f32>() == Ok(a),
        // A float's expansion has at most 112 significant digits.
        115,
    );
    layout(v < 0.0, &digits, exponent)
}

/// The lexical form the reference gives an `xsd:double` stored by value:
/// `Double.toString`, with XSD's spellings of the infinities.
pub fn xsd_double(v: f64) -> String {
    if v.is_infinite() {
        return if v > 0.0 { "INF".into() } else { "-INF".into() };
    }
    double_to_string(v)
}

/// The lexical form the reference gives an `xsd:float` stored by value.
pub fn xsd_float(v: f32) -> String {
    if v.is_infinite() {
        return if v > 0.0 { "INF".into() } else { "-INF".into() };
    }
    float_to_string(v)
}

/// The lexical form Jena gives an `xsd:double` it computed (`XSDNumUtils.stringForm`):
/// `Double.toString`, with an exponent always - `3.0e0` - and XSD's
/// spellings of the infinities.
pub fn jena_double(v: f64) -> String {
    let s = xsd_double(v);
    if s.contains(['E', 'e']) || v.is_nan() || v.is_infinite() { s } else { s + "e0" }
}

/// The lexical form Jena gives an `xsd:decimal` it computed
/// (`XSDNumUtils.canonicalDecimalStrWithDot`), from the canonical form of
/// XSD 1.1, which has no trailing zeros: with a point always, `6.0`.
pub fn jena_decimal(canonical: &str) -> String {
    if canonical.contains('.') { canonical.to_owned() } else { format!("{canonical}.0") }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_forms_jena_gives_values_it_computed() {
        for (v, s) in [(3.0, "3.0e0"), (0.2, "0.2e0"), (-3.0, "-3.0e0"), (1.0e7, "1.0E7"), (2.0e-5, "2.0E-5"), (-0.0, "-0.0e0")] {
            assert_eq!(jena_double(v), s);
        }
        assert_eq!(jena_double(f64::NEG_INFINITY), "-INF");
        assert_eq!(jena_double(f64::NAN), "NaN");
        for (d, s) in [("6", "6.0"), ("0", "0.0"), ("-3", "-3.0"), ("1.5", "1.5"), ("-0.25", "-0.25")] {
            assert_eq!(jena_decimal(d), s);
        }
    }

    #[test]
    fn the_forms_the_specification_names() {
        // SPEC §7.7: "always with a decimal point, switching to exponent notation outside ~[10^-3, 10^7)".
        for (v, s) in [
            (1.5, "1.5"),
            (2.5, "2.5"),
            (1.0e8, "1.0E8"),
            (0.0, "0.0"),
            (-0.0, "-0.0"),
            (1.0e7, "1.0E7"),
            (9999999.0, "9999999.0"),
            (0.001, "0.001"),
            (9.99e-4, "9.99E-4"),
            (4.9e-324, "4.9E-324"),
            (1.0e23, "1.0E23"),
            (0.30000000000000004, "0.30000000000000004"),
            (123456789012345680.0, "1.2345678901234568E17"),
            (100.0, "100.0"),
            (-2.0e-5, "-2.0E-5"),
        ] {
            assert_eq!(double_to_string(v), s);
        }
        assert_eq!(float_to_string(1.0e10), "1.0E10");
        assert_eq!(float_to_string(1.0e-4), "1.0E-4");
        assert_eq!(float_to_string(16777216.0), "1.6777216E7");
        assert_eq!(float_to_string(std::f32::consts::PI), "3.1415927");
        assert_eq!(float_to_string(1.4e-45), "1.4E-45");
        assert_eq!(xsd_double(f64::INFINITY), "INF");
        assert_eq!(xsd_double(f64::NEG_INFINITY), "-INF");
        assert_eq!(xsd_double(f64::NAN), "NaN");
        assert_eq!(xsd_float(f32::NEG_INFINITY), "-INF");
    }

    fn corpus(name: &str) -> String {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../testdata/java").join(name);
        std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()))
    }

    #[test]
    fn doubles_as_a_jvm_printed_them() {
        let mut checked = 0;
        for line in corpus("double_to_string.txt").lines() {
            let (bits, expected) = line.split_once(' ').unwrap();
            let v = f64::from_bits(u64::from_str_radix(bits, 16).unwrap());
            assert_eq!(double_to_string(v), expected, "bits {bits}");
            checked += 1;
        }
        assert!(checked > 5000);
    }

    #[test]
    fn floats_as_a_jvm_printed_them() {
        let mut checked = 0;
        for line in corpus("float_to_string.txt").lines() {
            let (bits, expected) = line.split_once(' ').unwrap();
            let v = f32::from_bits(u32::from_str_radix(bits, 16).unwrap());
            assert_eq!(float_to_string(v), expected, "bits {bits}");
            checked += 1;
        }
        assert!(checked > 3500);
    }
}
