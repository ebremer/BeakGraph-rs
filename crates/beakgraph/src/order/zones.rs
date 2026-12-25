//! Which of the format's two orders a store needs (SPEC §4.1, §6.2 rule 3).
//!
//! Up to format v8 two dates or times of one kind are compared by their
//! fields where their timezones are the same and at UTC where they are not
//! ([`TermOrder::Fields`]). Three literals can then stand in a circle:
//! `"01:00:00+02:00"` is before `"23:00:00+02:00"`, that before `"22:00:00Z"`,
//! and that before `"01:00:00+02:00"`, which at UTC is 23:00 of the day
//! before. A dictionary that holds a circle is in no order, and a search of it
//! misses terms. A writer that finds one takes [`TermOrder::Timeline`], and
//! stamps the store format v9. Without a circle the old order is an order on
//! what the store holds, and the store is written as before, for the readers
//! there are.
//!
//! A circle has two literals of one timezone and one of another. Both orders
//! this one is made of are total - by the fields within a timezone, at UTC
//! among all - so three literals of one timezone make none, nor three of
//! three. Of two of one timezone, `x` before `y` by the fields, the third
//! closes the circle where it lies between them at UTC and `y` is the first
//! there. So the literals sorted at UTC and read once tell ([`Circle`]).
//!
//! Few stores need the sort. Two literals of one timezone can only change
//! places at UTC if one of them is bent ([`Calendar::is_bent`]), so a kind
//! with one timezone, or with no bent literal, has no circle ([`Zones`]).

use std::cmp::Ordering;
use std::collections::HashMap;

use super::temporal::{Calendar, CalendarKind};
use super::{TermOrder, Value, by_syntax};
use crate::term::Literal;

/// The calendar value and the kind of a literal's value, if it is a date or a time.
fn dated(v: &Value) -> Option<(CalendarKind, &Calendar)> {
    match v {
        Value::Instant(kind, c) => Some((*kind, c)),
        Value::Date(c) => Some((CalendarKind::Date, c)),
        Value::Time(c) => Some((CalendarKind::Time, c)),
        _ => None,
    }
}

/// What the literals of one kind were seen to have.
#[derive(Clone, Copy, Debug, Default)]
struct Seen {
    /// The timezone of the first.
    zone: Option<i32>,
    /// Whether another has another timezone.
    several: bool,
    /// Whether one is bent.
    bent: bool,
}

/// What a writer notes of the literals as they come, to know which kinds may
/// hold a circle.
#[derive(Clone, Debug, Default)]
pub(crate) struct Zones([Seen; CalendarKind::COUNT]);

impl Zones {
    /// Notes a literal's value.
    pub(crate) fn note(&mut self, v: &Value) {
        if let Some((kind, c)) = dated(v) {
            let seen = &mut self.0[kind as usize];
            seen.several |= *seen.zone.get_or_insert(c.zone()) != c.zone();
            seen.bent = seen.bent || c.is_bent();
        }
    }

    /// Whether some kind may hold a circle.
    pub(crate) fn may_circle(&self) -> bool {
        self.0.iter().any(|s| s.several && s.bent)
    }

    /// Whether the value is of a kind that may hold a circle.
    pub(crate) fn concerns(&self, v: &Value) -> bool {
        dated(v).is_some_and(|(kind, _)| self.0[kind as usize].several && self.0[kind as usize].bent)
    }
}

/// Two literals that are dates or times, at UTC: kind by kind, then by their
/// fields there whatever their timezones, then by term. The order a
/// [`Circle`] is given its literals in.
pub(crate) fn at_utc(a: &Literal, va: &Value, b: &Literal, vb: &Value) -> Ordering {
    match (dated(va), dated(vb)) {
        (Some((k1, x)), Some((k2, y))) => k1.cmp(&k2).then_with(|| x.utc_cmp(y).unwrap_or(Ordering::Equal)).then_with(|| by_syntax(a, b)),
        (x, y) => x.is_some().cmp(&y.is_some()),
    }
}

/// Whether [`TermOrder::Fields`] goes round in a circle on a set of literals,
/// given each once in the order [`at_utc`].
#[derive(Default)]
pub(crate) struct Circle {
    /// The kind and the timezone of the last literal.
    last: Option<(CalendarKind, i32)>,
    /// For each timezone, of the last literal's kind.
    zones: HashMap<i32, Greatest>,
}

/// The greatest literal of a timezone by the fields, among those so far.
struct Greatest {
    /// Among them all.
    all: (Literal, Value),
    /// Among those that a literal of another timezone came after.
    parted: Option<(Literal, Value)>,
}

impl Circle {
    /// Takes the next literal. Whether it closes a circle: a literal of its
    /// timezone came before it, is after it by the fields, and one of another
    /// timezone came between the two.
    pub(crate) fn closes(&mut self, l: &Literal, v: &Value) -> bool {
        let Some((kind, c)) = dated(v) else { return false };
        let here = (kind, c.zone());
        if self.last.is_some_and(|(last, _)| last != kind) {
            self.zones.clear();
        }
        let parted = self.last.is_some_and(|last| last != here);
        self.last = Some(here);
        let after = |g: &(Literal, Value)| TermOrder::Fields.compare_valued(&g.0, &g.1, l, v) == Ordering::Greater;
        match self.zones.get_mut(&here.1) {
            None => {
                self.zones.insert(here.1, Greatest { all: (l.clone(), v.clone()), parted: None });
                false
            }
            Some(g) => {
                if parted {
                    g.parted = Some(g.all.clone());
                }
                let closed = g.parted.as_ref().is_some_and(after);
                if !after(&g.all) {
                    g.all = (l.clone(), v.clone());
                }
                closed
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::value_of;
    use super::*;
    use crate::term::XSD;

    type Valued = (Literal, Value);

    fn valued(lexical: &str, datatype: &str) -> Valued {
        let l = Literal::typed(lexical, format!("{XSD}{datatype}"));
        let v = value_of(&l);
        assert!(dated(&v).is_some(), "{lexical} is a {datatype}");
        (l, v)
    }

    fn less(order: TermOrder, a: &Valued, b: &Valued) -> bool {
        order.compare_valued(&a.0, &a.1, &b.0, &b.1) == Ordering::Less
    }

    /// Whether three of `set` stand in a circle, by trying every three.
    fn circle_of_three(order: TermOrder, set: &[Valued]) -> bool {
        set.iter().any(|a| set.iter().any(|b| less(order, a, b) && set.iter().any(|c| less(order, b, c) && less(order, c, a))))
    }

    /// Whether a writer finds a circle among `set`.
    fn found(set: &[Valued]) -> bool {
        let mut zones = Zones::default();
        set.iter().for_each(|(_, v)| zones.note(v));
        let mut sorted: Vec<&Valued> = set.iter().filter(|(_, v)| zones.concerns(v)).collect();
        assert_eq!(sorted.is_empty(), !zones.may_circle());
        sorted.sort_by(|a, b| at_utc(&a.0, &a.1, &b.0, &b.1));
        sorted.dedup_by(|a, b| a.0 == b.0);
        let mut circle = Circle::default();
        sorted.iter().any(|(l, v)| circle.closes(l, v))
    }

    #[test]
    fn the_circles_there_are_known_to_be() {
        for (datatype, three) in [
            ("time", ["01:00:00+02:00", "23:00:00+02:00", "22:00:00Z"]),
            ("time", ["12:00:00", "24:00:00", "12:00:00+02:00"]),
            ("gDay", ["---02", "---01+02:00", "---02+02:00"]),
            ("gMonth", ["--02", "--01+02:00", "--02+02:00"]),
            ("gMonthDay", ["--02-01", "--01-01+02:00", "--02-01+02:00"]),
            // Hour 24 is the next day's midnight, and which of two spellings of one instant is the first is their text's.
            ("dateTime", ["9999-12-31T24:00:00Z", "10000-01-01T00:00:00Z", "10000-01-01T01:00:00+01:00"]),
            // A leap second is carried into the next minute at UTC only.
            ("dateTime", ["2020-01-01T00:00:60.5Z", "2020-01-01T00:01:00.2Z", "2020-01-01T01:01:00.3+01:00"]),
        ] {
            let set = three.map(|t| valued(t, datatype));
            assert!(circle_of_three(TermOrder::Fields, &set), "{three:?}");
            assert!(found(&set), "{three:?}");
            assert!(!circle_of_three(TermOrder::Timeline, &set), "{three:?}");
            for left in 0..3 {
                let two: Vec<Valued> = set.iter().enumerate().filter(|(i, _)| *i != left).map(|(_, v)| v.clone()).collect();
                assert!(!found(&two), "two are never a circle: {two:?}");
            }
        }
    }

    #[test]
    fn different_timezones_alone_are_no_circle() {
        for (datatype, set) in [
            ("time", vec!["08:00:00Z", "10:00:00+01:00", "17:30:00+02:00", "17:30:00-05:00", "12:00:00"]),
            ("time", vec!["01:00:00+02:00", "00:30:00+02:00", "22:00:00Z", "03:00:00Z"]),
            ("time", vec!["01:00:00+02:00", "23:00:00+02:00", "02:30:00+02:00"]),
            // Wrapped around, but no literal lies between the two at UTC.
            ("time", vec!["01:00:00+02:00", "23:00:00+02:00", "20:00:00Z", "23:30:00Z"]),
            ("gDay", vec!["---15", "---10+02:00", "---11+02:00"]),
            ("dateTime", vec!["2020-01-01T24:00:00Z", "2020-01-02T00:00:00Z", "2020-01-02T01:00:00+01:00", "2020-06-01T00:00:00-05:00"]),
            ("date", vec!["2020-01-02+14:00", "2020-01-01-14:00", "2020-01-01", "2020-01-02"]),
            ("gYear", vec!["2020+05:00", "2019Z", "2020", "2019+05:00"]),
        ] {
            let set: Vec<Valued> = set.iter().map(|t| valued(t, datatype)).collect();
            assert!(!circle_of_three(TermOrder::Fields, &set), "{set:?}");
            assert!(!found(&set), "{set:?}");
        }
    }

    /// Numbers that look random, the same each time.
    struct Dice(u64);

    impl Dice {
        fn roll(&mut self, sides: usize) -> usize {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            (self.0 >> 11) as usize % sides
        }

        fn of<'a>(&mut self, from: &[&'a str]) -> &'a str {
            from[self.roll(from.len())]
        }
    }

    /// Small sets of literals near the edges of the day, the month and the year.
    fn set(dice: &mut Dice) -> Vec<Valued> {
        let kinds = ["time", "gDay", "gMonth", "gMonthDay", "dateTime", "date", "gYear", "gYearMonth"];
        let kind = dice.of(&kinds);
        let zones = ["", "Z", "+00:00", "-00:00", "+02:00", "-02:00", "+14:00", "-14:00", "+05:30", "-11:00", "+00:01"];
        let of: Vec<&str> = (0..1 + dice.roll(3)).map(|_| dice.of(&zones)).collect();
        let mut set: Vec<Valued> = Vec::new();
        for _ in 0..2 + dice.roll(7) {
            // Now and then of another kind, which has nothing to do with the rest.
            let datatype = if dice.roll(12) == 0 { dice.of(&kinds) } else { kind };
            let clock = |dice: &mut Dice| match dice.roll(8) {
                0 => "24:00:00".to_owned(),
                1 => format!("00:00:60{}", dice.of(&["", ".5", ".25"])),
                2 => format!("23:59:{}{}", dice.of(&["59", "60"]), dice.of(&["", ".5"])),
                3 => format!("00:01:00{}", dice.of(&["", ".2", ".3", ".7"])),
                4 => "00:00:00".to_owned(),
                _ => format!("{:02}:{}:00", dice.roll(24), dice.of(&["00", "30", "59"])),
            };
            let year = |dice: &mut Dice| dice.of(&["-0002", "-0001", "0000", "0001", "1999", "2000", "2001", "9999", "10000"]);
            let date = |dice: &mut Dice| dice.of(&["01-01", "01-02", "01-31", "02-01", "02-28", "03-01", "12-30", "12-31"]);
            let text = match datatype {
                "time" => clock(dice),
                "gDay" => format!("---{}", dice.of(&["01", "02", "03", "15", "28", "30", "31"])),
                "gMonth" => format!("--{}", dice.of(&["01", "02", "03", "11", "12"])),
                "gMonthDay" => format!("--{}", dice.of(&["01-01", "01-02", "01-31", "02-01", "02-28", "02-29", "03-01", "12-31"])),
                "dateTime" => format!("{}-{}T{}", year(dice), date(dice), clock(dice)),
                "date" => format!("{}-{}", year(dice), date(dice)),
                "gYear" => year(dice).to_owned(),
                _ => format!("{}-{}", year(dice), dice.of(&["01", "02", "11", "12"])),
            };
            // White space is part of a literal, and no part of its value.
            let l = valued(&format!("{}{text}{}", dice.of(&["", "", "", " "]), of[dice.roll(of.len())]), datatype);
            if !set.iter().any(|(k, _)| *k == l.0) {
                set.push(l);
            }
        }
        set
    }

    #[test]
    fn a_circle_is_found_where_three_literals_stand_in_one() {
        let mut dice = Dice(0x9e37_79b9_7f4a_7c15);
        let (mut circles, mut none) = (0, 0);
        for _ in 0..40_000 {
            let set = set(&mut dice);
            let circle = circle_of_three(TermOrder::Fields, &set);
            assert_eq!(found(&set), circle, "{:?}", set.iter().map(|(l, _)| l.lexical()).collect::<Vec<_>>());
            *(if circle { &mut circles } else { &mut none }) += 1;
        }
        assert!(circles > 1_000 && none > 1_000, "{circles} with a circle, {none} without");
    }

    #[test]
    fn the_timeline_has_no_circle_and_puts_no_two_literals_together() {
        let mut dice = Dice(0x2545_f491_4f6c_dd1d);
        for _ in 0..40_000 {
            let set = set(&mut dice);
            assert!(!circle_of_three(TermOrder::Timeline, &set), "{:?}", set.iter().map(|(l, _)| l.lexical()).collect::<Vec<_>>());
            for (i, a) in set.iter().enumerate() {
                for (j, b) in set.iter().enumerate() {
                    let (ab, ba) = (
                        TermOrder::Timeline.compare_valued(&a.0, &a.1, &b.0, &b.1),
                        TermOrder::Timeline.compare_valued(&b.0, &b.1, &a.0, &a.1),
                    );
                    assert_eq!(ab, ba.reverse());
                    assert_eq!(ab == Ordering::Equal, i == j, "{} and {}", a.0.lexical(), b.0.lexical());
                }
            }
        }
    }
}
