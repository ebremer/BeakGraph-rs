//! The term order (SPEC §6), pair by pair: `testdata/order/pairs.out` holds
//! what the reference's own comparator answered for every pair of the 660
//! literals of `pairs.nt` (written by `Oracle.java`, beside them), and the
//! value space the reference gave each.
//!
//! This also covers pairs no sorted dictionary can show: the timezoned
//! `xsd:time`, `gDay`, `gMonth` and `gMonthDay` values among which the
//! reference's order is not transitive (TODO.md, "Defects found in the
//! reference"). Each pair still has one answer, and it is reproduced.

use std::cmp::Ordering;
use std::path::PathBuf;

use beakgraph::order::{TermOrder, Value, value_of};
use beakgraph::{Direction, Literal, Term};

fn testdata(name: &str) -> String {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../testdata").join(name);
    std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()))
}

/// The object of one N-Triples statement whose object is a literal.
fn object(line: &str) -> Literal {
    let start = line.find(" \"").expect("a literal object") + 2;
    let mut lexical = String::new();
    let mut chars = line[start..].char_indices();
    let end = loop {
        let (i, c) = chars.next().expect("a closing quote");
        match c {
            '"' => break start + i,
            '\\' => match chars.next().expect("an escape").1 {
                't' => lexical.push('\t'),
                'n' => lexical.push('\n'),
                'r' => lexical.push('\r'),
                'u' => {
                    let hex: String = (0..4).map(|_| chars.next().unwrap().1).collect();
                    lexical.push(char::from_u32(u32::from_str_radix(&hex, 16).unwrap()).unwrap());
                }
                other => lexical.push(other),
            },
            c => lexical.push(c),
        }
    };
    let rest = line[end + 1..].trim_end_matches(" .");
    if let Some(datatype) = rest.strip_prefix("^^<") {
        Literal::typed(lexical, datatype.trim_end_matches('>'))
    } else if let Some(tag) = rest.strip_prefix('@') {
        match tag.split_once("--") {
            Some((lang, "ltr")) => Literal::lang(lexical, lang, Some(Direction::Ltr)),
            Some((lang, "rtl")) => Literal::lang(lexical, lang, Some(Direction::Rtl)),
            _ => Literal::lang(lexical, tag, None),
        }
    } else {
        Literal::simple(lexical)
    }
}

fn space(v: &Value) -> &'static str {
    match v {
        Value::String => "VSPACE_STRING",
        Value::Lang => "VSPACE_LANG",
        Value::Number(_) => "VSPACE_NUM",
        Value::Boolean(_) => "VSPACE_BOOLEAN",
        Value::Instant(..) => "VSPACE_DATETIME",
        Value::Date(_) => "VSPACE_DATE",
        Value::Time(_) => "VSPACE_TIME",
        Value::Duration(_) => "VSPACE_DURATION",
        Value::CdtList => "VSPACE_CDT_LIST",
        Value::CdtMap => "VSPACE_CDT_MAP",
        Value::Unknown => "VSPACE_UNKNOWN",
    }
}

#[test]
fn every_pair_as_the_reference_compares_it() {
    let literals: Vec<Literal> = testdata("order/pairs.nt").lines().filter(|l| l.starts_with('<')).map(object).collect();
    let answers = testdata("order/pairs.out");
    let rows: Vec<(&str, &str)> = answers.lines().map(|l| l.split_once(' ').unwrap_or((l, ""))).collect();
    assert_eq!(literals.len(), rows.len());
    assert_eq!(literals.len(), 660);
    let (mut pairs, mut wrong) = (0usize, Vec::new());
    for (i, (class, row)) in rows.iter().enumerate() {
        // The value space, as the reference's writers classify the literal.
        let expected_space = class.split('/').next().unwrap();
        assert_eq!(space(&value_of(&literals[i])), expected_space, "the value space of {}", Term::from(literals[i].clone()));
        assert_eq!(row.len(), literals.len() - i - 1);
        for (k, answer) in row.chars().enumerate() {
            let j = i + 1 + k;
            let (a, b) = (Term::from(literals[i].clone()), Term::from(literals[j].clone()));
            let expected = match answer {
                '<' => Ordering::Less,
                '>' => Ordering::Greater,
                '=' => Ordering::Equal,
                other => panic!("the reference answered {other:?} for {a} vs {b}"),
            };
            pairs += 1;
            if TermOrder::Fields.compare(&a, &b) != expected {
                wrong.push(format!("{a} vs {b}: the reference says {expected:?}"));
            }
        }
    }
    assert!(wrong.is_empty(), "{} of {pairs} pairs differ, the first of them:\n{}", wrong.len(), wrong[..wrong.len().min(25)].join("\n"));
    assert_eq!(pairs, 660 * 659 / 2);
}
