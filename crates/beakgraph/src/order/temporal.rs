//! Date, time and duration values as the term order sees them (SPEC §6.2,
//! rule 3).
//!
//! The reference orders these through `XMLGregorianCalendar` and `Duration`
//! as Jena implements them - its own copy of Xerces' JAXP classes
//! (`org.apache.jena.ext.xerces.jaxp.datatype`), which is not the JDK's: it
//! keeps hour 24 as 24, takes a year 0000 and the old `--MM--` spelling of a
//! gMonth. A literal is in a temporal value space only if that class reads
//! it and its fields are those of its datatype. Its lexical heuristics and
//! its normalization to UTC, by adding a duration with missing fields given
//! defaults, are reproduced here because ids are ranks in the resulting order.

use std::cmp::Ordering;

use num_bigint::BigInt;
#[cfg(feature = "sparql")]
use num_bigint::{BigUint, Sign};
use num_integer::Integer;

/// A point (or a recurring point) on the timeline: any of XSD's seven
/// date/time types, by the fields it has.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Calendar {
    year: Option<BigInt>,
    month: Option<u8>,
    day: Option<u8>,
    hour: Option<u8>,
    minute: Option<u8>,
    second: Option<u8>,
    /// The digits after the point of the seconds, trailing zeros removed.
    fraction: Option<Box<str>>,
    /// Minutes east of UTC.
    timezone: Option<i32>,
    /// Whether the reference's Jena fails to build a value for the lexical
    /// form although both validators accept it; see [`Calendar::valued`].
    refused: bool,
}

/// The greatest count Jena's own date/time parser holds: it reads a fraction
/// of a second, and a duration's seconds, into an `int`.
const JENA_INT_MAX: u64 = i32::MAX as u64;

/// Whether the digits `d` (leading zeros allowed) are a number an `int` cannot hold.
fn overflows_int(d: &str) -> bool {
    let d = d.trim_start_matches('0');
    d.len() > 10 || d.parse::<u64>().is_ok_and(|v| v > JENA_INT_MAX)
}

/// Which of XSD's date/time types a value is an instance of.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum CalendarKind {
    /// `xsd:gDay`. The instant kinds are in the rank the term order gives them.
    GDay,
    /// `xsd:gMonth`.
    GMonth,
    /// `xsd:gMonthDay`.
    GMonthDay,
    /// `xsd:gYear`.
    GYear,
    /// `xsd:gYearMonth`.
    GYearMonth,
    /// `xsd:dateTime` and `xsd:dateTimeStamp`.
    DateTime,
    /// `xsd:date`.
    Date,
    /// `xsd:time`.
    Time,
}

impl CalendarKind {
    /// How many there are.
    pub(crate) const COUNT: usize = CalendarKind::Time as usize + 1;
}

fn days_in_month(year: &BigInt, month: u8) -> u8 {
    match month {
        2 => {
            let zero = BigInt::from(0);
            let leap = year % 400 == zero || (year % 100 != zero && year % 4 == zero);
            if leap { 29 } else { 28 }
        }
        4 | 6 | 9 | 11 => 30,
        _ => 31,
    }
}

struct Scanner<'a> {
    s: &'a [u8],
    at: usize,
}

impl Scanner<'_> {
    fn peek(&self) -> Option<u8> {
        self.s.get(self.at).copied()
    }

    fn skip(&mut self, c: u8) -> Option<()> {
        (self.peek()? == c).then(|| self.at += 1)
    }

    /// Exactly two digits.
    fn two(&mut self) -> Option<u8> {
        let d = self.s.get(self.at..self.at + 2)?;
        if !d.iter().all(u8::is_ascii_digit) {
            return None;
        }
        self.at += 2;
        Some((d[0] - b'0') * 10 + (d[1] - b'0'))
    }

    fn digits(&mut self) -> &str {
        let start = self.at;
        while self.peek().is_some_and(|c| c.is_ascii_digit()) {
            self.at += 1;
        }
        std::str::from_utf8(&self.s[start..self.at]).expect("ASCII digits")
    }
}

impl Calendar {
    /// Reads a lexical form as Jena's `XMLGregorianCalendarImpl` does: the
    /// form picks the type (a `T` is a dateTime, a `:` at the third character
    /// a time, and so on), and what does not fit it is `None`.
    pub fn parse(lexical: &str) -> Option<Calendar> {
        let b = lexical.as_bytes();
        // The heuristics for which fields a form holds.
        if b.contains(&b'T') {
            Self::parse_as(b, "Y-M-DTh:m:sz")
        } else if b.len() >= 3 && b[2] == b':' {
            Self::parse_as(b, "h:m:sz")
        } else if b.starts_with(b"--") {
            if b.len() >= 3 && b[2] == b'-' {
                Self::parse_as(b, "---Dz")
            } else if b.len() == 4 || (b.len() >= 6 && (b[4] == b'+' || (b[4] == b'-' && (b[5] == b'-' || b.len() == 10)))) {
                // A gMonth: in the spelling XML Schema first gave it, --MM--, or as it is now.
                Self::parse_as(b, "--M--z").or_else(|| Self::parse_as(b, "--Mz"))
            } else {
                Self::parse_as(b, "--M-Dz")
            }
        } else {
            // A date, a gYear or a gYearMonth: by the hyphens after the first
            // character (a year's sign), a timezone's own hyphen not counted.
            let end = if b.contains(&b':') { b.len().checked_sub(6)? } else { b.len() };
            match b.get(1..end).unwrap_or(&[]).iter().filter(|&&c| c == b'-').count() {
                0 => Self::parse_as(b, "Yz"),
                1 => Self::parse_as(b, "Y-Mz"),
                _ => Self::parse_as(b, "Y-M-Dz"),
            }
        }
    }

    fn parse_as(b: &[u8], format: &str) -> Option<Calendar> {
        let mut c = Calendar {
            year: None,
            month: None,
            day: None,
            hour: None,
            minute: None,
            second: None,
            fraction: None,
            timezone: None,
            refused: false,
        };
        let mut s = Scanner { s: b, at: 0 };
        // Whether Jena's XSD validator (its copy of Xerces' schema datatypes)
        // takes the form too, as far as this reading differs from it, and
        // whether the fraction of the seconds is more than Jena's own parser holds.
        let mut xsd_valid = true;
        let mut fraction_overflows = false;
        for f in format.bytes() {
            match f {
                b'Y' => {
                    let negative = s.skip(b'-').is_some();
                    let digits = s.digits();
                    if digits.len() < 4 {
                        return None;
                    }
                    let year = BigInt::parse_bytes(digits.as_bytes(), 10)?;
                    // XSD forbids a leading zero on a year of more than four digits, and Jena's validator reads the year into an int.
                    let limit = BigInt::from(i32::MAX) + i32::from(negative);
                    xsd_valid &= (digits.len() == 4 || !digits.starts_with('0')) && year <= limit;
                    c.year = Some(if negative { -year } else { year });
                }
                b'M' => c.month = Some(s.two().filter(|m| (1..=12).contains(m))?),
                b'D' => c.day = Some(s.two().filter(|d| (1..=31).contains(d))?),
                b'h' => c.hour = Some(s.two().filter(|h| *h <= 24)?),
                b'm' => c.minute = Some(s.two().filter(|m| *m <= 59)?),
                b's' => {
                    // 60 is taken, for a leap second; XSD's validator does not take it.
                    c.second = Some(s.two().filter(|x| *x <= 60)?);
                    xsd_valid &= c.second != Some(60);
                    if s.peek() == Some(b'.') {
                        s.at += 1;
                        // A point must be followed by a digit: the fraction is read as a BigDecimal.
                        let digits = s.digits();
                        if digits.is_empty() {
                            return None;
                        }
                        let significant = digits.trim_end_matches('0');
                        fraction_overflows = overflows_int(significant);
                        // A fraction of zero is no fraction: the two compare equal.
                        c.fraction = (!significant.is_empty()).then(|| significant.into());
                    }
                }
                b'z' => match s.peek() {
                    Some(b'Z') => {
                        s.at += 1;
                        c.timezone = Some(0);
                    }
                    Some(sign @ (b'+' | b'-')) => {
                        s.at += 1;
                        let h = s.two()? as i32;
                        s.skip(b':')?;
                        let m = s.two()? as i32;
                        let offset = (h * 60 + m) * if sign == b'+' { 1 } else { -1 };
                        if !(-14 * 60..=14 * 60).contains(&offset) {
                            return None;
                        }
                        xsd_valid &= m <= 59;
                        c.timezone = Some(offset);
                    }
                    _ => {}
                },
                literal => s.skip(literal)?,
            }
        }
        if s.at != b.len() {
            return None;
        }
        // Hour 24 stands, with nothing after the hour: it is not turned into the next day's midnight.
        if c.hour == Some(24) && (c.minute != Some(0) || c.second != Some(0) || !c.fraction.as_deref().unwrap_or("").is_empty()) {
            return None;
        }
        // A day its month does not have (in a leap year, when the year is not given).
        if let (Some(month), Some(day)) = (c.month, c.day) {
            let year = c.year.clone().unwrap_or_else(|| BigInt::from(2000));
            if day > days_in_month(&year, month) {
                return None;
            }
        }
        c.refused = xsd_valid && fraction_overflows;
        Some(c)
    }

    /// Whether the reference's writers give the literal a value at all. They
    /// ask Jena whether the literal is well-formed before they read it, and
    /// Jena's own date/time parser - run on what its validator accepted -
    /// throws on a fraction of a second that an `int` cannot hold. The
    /// writers then order the literal as an unparseable one. (The reference's
    /// reader does not ask, and reads it; see TODO.md, "Defects found in the
    /// reference".)
    pub fn valued(&self) -> bool {
        !self.refused
    }

    /// The XSD type the value's fields make it an instance of; `None` for a
    /// combination no type has.
    pub fn kind(&self) -> Option<CalendarKind> {
        let date = (self.year.is_some(), self.month.is_some(), self.day.is_some());
        let time = (self.hour.is_some(), self.minute.is_some(), self.second.is_some());
        Some(match (date, time) {
            ((true, true, true), (true, true, true)) => CalendarKind::DateTime,
            ((true, true, true), (false, false, false)) => CalendarKind::Date,
            ((false, false, false), (true, true, true)) => CalendarKind::Time,
            ((true, false, false), (false, false, false)) => CalendarKind::GYear,
            ((true, true, false), (false, false, false)) => CalendarKind::GYearMonth,
            ((false, true, false), (false, false, false)) => CalendarKind::GMonth,
            ((false, true, true), (false, false, false)) => CalendarKind::GMonthDay,
            ((false, false, true), (false, false, false)) => CalendarKind::GDay,
            _ => return None,
        })
    }

    /// The year, month and day fields, each where the value has it.
    pub fn date_fields(&self) -> (Option<&BigInt>, Option<u8>, Option<u8>) {
        (self.year.as_ref(), self.month, self.day)
    }

    /// Whether the value names its timezone.
    pub fn has_timezone(&self) -> bool {
        self.timezone.is_some()
    }

    /// The value with UTC as its timezone, whatever it had.
    pub fn at_utc(mut self) -> Calendar {
        self.timezone = Some(0);
        self
    }

    /// Adds `days` days and `minutes` minutes as Jena's class adds a duration (the
    /// algorithm of XML Schema part 2, appendix E): a missing field counts
    /// from its default while the sum is made - year 0, January, day 1,
    /// 00:00:00 - and is missing again afterwards.
    fn add(&mut self, days: i64, minutes: i64) {
        let had = (
            self.year.is_some(),
            self.month.is_some(),
            self.day.is_some(),
            self.hour.is_some(),
            self.minute.is_some(),
            self.second.is_some(),
        );
        self.add_in_full(days, minutes);
        self.year = self.year.take().filter(|_| had.0);
        self.month = self.month.filter(|_| had.1);
        self.day = self.day.filter(|_| had.2);
        self.hour = self.hour.filter(|_| had.3);
        self.minute = self.minute.filter(|_| had.4);
        self.second = self.second.filter(|_| had.5);
    }

    /// [`Calendar::add`], the missing fields left as the sum has them.
    fn add_in_full(&mut self, days: i64, minutes: i64) {
        let mut year = self.year.clone().unwrap_or_else(|| BigInt::from(0));
        let mut month = self.month.unwrap_or(1) as i64;
        // A leap second is carried into the minutes (the seconds are taken modulo 60).
        let carried = if self.second == Some(60) {
            self.second = Some(0);
            1
        } else {
            0
        };
        let total_minutes = self.minute.unwrap_or(0) as i64 + minutes + carried;
        let minute = total_minutes.rem_euclid(60);
        let total_hours = self.hour.unwrap_or(0) as i64 + total_minutes.div_euclid(60);
        let hour = total_hours.rem_euclid(24);
        let start_day = (self.day.unwrap_or(1) as i64).clamp(1, days_in_month(&year, month as u8) as i64);
        let mut day = start_day + days + total_hours.div_euclid(24);
        loop {
            let carry = if day < 1 {
                day += if month >= 2 { days_in_month(&year, month as u8 - 1) } else { days_in_month(&(&year - 1), 12) } as i64;
                -1
            } else if day > days_in_month(&year, month as u8) as i64 {
                day -= days_in_month(&year, month as u8) as i64;
                1
            } else {
                break;
            };
            month += carry;
            if month < 1 {
                month = 12;
                year -= 1;
            } else if month > 12 {
                month = 1;
                year += 1;
            }
        }
        self.year = Some(year);
        self.month = Some(month as u8);
        self.day = Some(day as u8);
        self.hour = Some(hour as u8);
        self.minute = Some(minute as u8);
        self.second = Some(self.second.unwrap_or(0));
    }

    /// The value at UTC.
    fn normalized(&self) -> Calendar {
        let mut c = self.clone();
        c.add(0, -(self.timezone.unwrap_or(0) as i64));
        c.timezone = Some(0);
        c
    }

    fn fields_cmp(&self, other: &Calendar) -> Option<Ordering> {
        fn field<T: Ord>(a: &Option<T>, b: &Option<T>) -> Option<Ordering> {
            match (a, b) {
                (None, None) => Some(Ordering::Equal),
                (Some(x), Some(y)) => Some(x.cmp(y)),
                // Indeterminate: a field one has and the other lacks.
                _ => None,
            }
        }
        for c in [
            field(&self.year, &other.year),
            field(&self.month, &other.month),
            field(&self.day, &other.day),
            field(&self.hour, &other.hour),
            field(&self.minute, &other.minute),
            field(&self.second, &other.second),
        ] {
            match c? {
                Ordering::Equal => {}
                decided => return Some(decided),
            }
        }
        // Fractions are decimals after the point: digit strings compare as they do. None is zero.
        let (x, y) = (self.fraction.as_deref().unwrap_or(""), other.fraction.as_deref().unwrap_or(""));
        Some(x.cmp(y))
    }

    /// The value as Jena hands it to a comparison
    /// (`XSDFuncOp.getXMLGregorianCalendarXSD`): hour 24 of a time is hour 0,
    /// of a date-time the next day's midnight.
    pub fn for_comparison(&self, kind: CalendarKind) -> Calendar {
        let mut c = self.clone();
        if c.hour == Some(24) {
            match kind {
                CalendarKind::Time => c.hour = Some(0),
                CalendarKind::DateTime => {
                    c.hour = Some(0);
                    c.add(1, 0);
                }
                _ => {}
            }
        }
        c
    }

    /// The order of XML Schema part 2 (§3.2.7.3) as Jena's copy of Xerces
    /// computes it (`XMLGregorianCalendarImpl.compare`): values with one
    /// timezone, or none, by their fields; with two, at UTC; where one has a
    /// timezone and the other none, the other is tried at -14:00 and +14:00,
    /// and `None` - indeterminate - where those disagree. A field one value
    /// has and the other lacks is indeterminate too.
    pub fn xsd_cmp(&self, other: &Calendar) -> Option<Ordering> {
        const FOURTEEN: i64 = 14 * 60;
        match (self.timezone, other.timezone) {
            (a, b) if a == b => self.fields_cmp(other),
            (None, None) => unreachable!("equal timezones"),
            (Some(_), Some(_)) => self.normalized().fields_cmp(&other.normalized()),
            (Some(p), None) => {
                let p = if p != 0 { self.normalized() } else { self.clone() };
                if p.fields_cmp(&other.shifted(-FOURTEEN)) == Some(Ordering::Less) {
                    return Some(Ordering::Less);
                }
                (p.fields_cmp(&other.shifted(FOURTEEN)) == Some(Ordering::Greater)).then_some(Ordering::Greater)
            }
            (None, Some(q)) => {
                let q = if q != 0 { other.normalized() } else { other.clone() };
                if self.shifted(FOURTEEN).fields_cmp(&q) == Some(Ordering::Less) {
                    return Some(Ordering::Less);
                }
                (self.shifted(-FOURTEEN).fields_cmp(&q) == Some(Ordering::Greater)).then_some(Ordering::Greater)
            }
        }
    }

    /// `minutes` added, the result at UTC (Xerces' `normalizeToTimezone`
    /// with the offset `-minutes`).
    fn shifted(&self, minutes: i64) -> Calendar {
        let mut c = self.clone();
        c.add(0, minutes);
        c.timezone = Some(0);
        c
    }

    /// The order of two values of one value space, a missing timezone pinned
    /// to UTC, as the format has it up to v8 (SPEC §6.2, rule 3). `None` where
    /// the comparison is indeterminate, which the term order treats as a tie.
    pub fn total_cmp(&self, other: &Calendar) -> Option<Ordering> {
        if self.zone() == other.zone() {
            // The fields are compared as they stand when the timezones are the same.
            self.fields_cmp(other)
        } else {
            self.utc_cmp(other)
        }
    }

    /// The timezone in minutes east of UTC, a missing one pinned to UTC.
    pub(crate) fn zone(&self) -> i32 {
        self.timezone.unwrap_or(0)
    }

    /// The order of two values of one kind by their fields at UTC, whatever
    /// their timezones: one that has no date wraps around there, a time around
    /// midnight, a day around the month, a month around the year.
    pub(crate) fn utc_cmp(&self, other: &Calendar) -> Option<Ordering> {
        self.normalized().fields_cmp(&other.normalized())
    }

    /// Whether the value is in another place at UTC, against the others of its
    /// timezone, than its fields are: it wraps around, or its hour is 24 or its
    /// second 60, which are carried there. Only a value that is can make
    /// [`Calendar::total_cmp`] go round in a circle.
    pub(crate) fn is_bent(&self) -> bool {
        if self.hour == Some(24) || self.second == Some(60) {
            return true;
        }
        if self.year.is_some() || self.zone() == 0 {
            return false;
        }
        // Without a year the sum counts from the year 0, and a time from its 1 January.
        let mut c = self.clone();
        c.add_in_full(0, -i64::from(self.zone()));
        c.year != Some(BigInt::from(0)) || (self.day.is_none() && self.hour.is_some() && c.day != Some(1))
    }

    /// The order of two values of one kind by their points on the timeline
    /// (format v9): the fields a value lacks are those of 1972-12-31T00:00:00,
    /// or the last day of a month that is given, a missing timezone is UTC, and
    /// the timezone is taken off into the days, the months and the year, so that
    /// nothing wraps around. Hour 24 is the end of its day. A total order of the
    /// points.
    pub fn timeline_cmp(&self, other: &Calendar) -> Option<Ordering> {
        let plain = |c: &Calendar| c.hour != Some(24) && c.second != Some(60);
        if self.zone() == other.zone() && plain(self) && plain(other) {
            // Both are moved by as much.
            self.fields_cmp(other)
        } else {
            self.point().fields_cmp(&other.point())
        }
    }

    /// The value's point on the timeline, at UTC.
    fn point(&self) -> Calendar {
        const YEAR: i32 = 1972;
        let mut c = self.clone();
        let year = c.year.get_or_insert_with(|| BigInt::from(YEAR));
        let month = *c.month.get_or_insert(12);
        c.day.get_or_insert_with(|| days_in_month(year, month));
        c.hour.get_or_insert(0);
        c.minute.get_or_insert(0);
        c.second.get_or_insert(0);
        c.normalized()
    }
}

/// An `xsd:duration`, by the two quantities the term order compares: its
/// months and its seconds, both signed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Duration {
    /// `years * 12 + months`, negated for a negative duration.
    pub months: BigInt,
    /// The seconds of the day and time fields, times `10^scale`, negated for a negative duration.
    seconds: BigInt,
    scale: u32,
    /// Whether the lexical form sets a year or a month field.
    pub has_year_month: bool,
    /// Whether the lexical form sets a day, hour, minute or second field.
    pub has_day_time: bool,
    /// As [`Calendar::valued`], for durations: Jena's parser reads the
    /// seconds' whole part and their fraction into an `int` each, and needs a
    /// digit before the point.
    refused: bool,
    /// The fields as written - years, months, days, hours, minutes - `None`
    /// where left out.
    fields: [Option<BigInt>; 5],
    /// The seconds as written: their digits, and how many follow the point.
    second_field: Option<(BigInt, u32)>,
    negative: bool,
}

/// How Jena relates two durations (`XSDDuration.durationCompare`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Relation {
    /// Less than.
    Less,
    /// Equal to.
    Equal,
    /// Greater than.
    Greater,
    /// Neither, nor provably equal (Jena's `CMP_INDETERMINATE`).
    Indeterminate,
    /// Not equal, nor ordered (`CMP_UNEQUAL`): of two kinds, not both zero.
    Unequal,
}

/// Which fields a duration sets, as `XSDDuration.durationClassify` sorts them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DurationClass {
    /// Days, hours, minutes or seconds, and no year or month.
    DayTime,
    /// Years or months, and no day or time.
    YearMonth,
    /// Both.
    Mixed,
}

/// The four instants XML Schema compares durations at (§3.2.6.2), as
/// year, month, day.
const TEST_POINTS: [(i64, i64, i64); 4] = [(1696, 9, 1), (1697, 2, 1), (1903, 3, 1), (1903, 7, 1)];

/// Days from 1970-01-01 to a date of the proleptic Gregorian calendar.
fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
    let y = if month <= 2 { year - 1 } else { year };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = (month + 9) % 12;
    let doy = (153 * mp + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// The date `days` days from 1970-01-01.
fn civil_from_days(days: i64) -> (i64, i64, i64) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    (yoe + era * 400 + i64::from(month <= 2), month, day)
}

/// An instant of a test point plus a duration: year, month, day, hour,
/// minute, and the seconds times `10^scale`.
#[derive(PartialEq, Eq, PartialOrd, Ord)]
struct Instant(i64, i64, i64, i64, i64);

impl Duration {
    /// Reads a lexical form as Jena's `DurationImpl` does:
    /// `-?P(nY)?(nM)?(nD)?(T(nH)?(nM)?(n(.n)?S)?)?`, with at least one field.
    pub fn parse(lexical: &str) -> Option<Duration> {
        let (negative, rest) = match lexical.strip_prefix('-') {
            Some(r) => (true, r),
            None => (false, lexical),
        };
        let rest = rest.strip_prefix('P')?;
        let (date, time) = match rest.split_once('T') {
            Some((d, t)) => (d, Some(t)),
            None => (rest, None),
        };
        /// The numbers before each of `designators`, in order; a designator may be left out.
        fn pieces<'a>(mut s: &'a str, designators: &str) -> Option<Vec<Option<&'a str>>> {
            let mut out = Vec::with_capacity(designators.len());
            for d in designators.chars() {
                let end = s.find(|c: char| !(c.is_ascii_digit() || c == '.')).unwrap_or(s.len());
                if end > 0 && s[end..].starts_with(d) {
                    out.push(Some(&s[..end]));
                    s = &s[end + 1..];
                } else {
                    out.push(None);
                }
            }
            s.is_empty().then_some(out)
        }
        let d = pieces(date, "YMD")?;
        let t = match time {
            Some(t) => {
                let t = pieces(t, "HMS")?;
                // A 'T' must be followed by a time field.
                if t.iter().all(Option::is_none) {
                    return None;
                }
                t
            }
            None => vec![None, None, None],
        };
        if d.iter().chain(&t).all(Option::is_none) {
            return None;
        }
        let integer = |p: Option<&str>| -> Option<BigInt> {
            match p {
                None => Some(BigInt::from(0)),
                Some(s) if s.bytes().all(|b| b.is_ascii_digit()) => BigInt::parse_bytes(s.as_bytes(), 10),
                Some(_) => None,
            }
        };
        let (years, months, days) = (integer(d[0])?, integer(d[1])?, integer(d[2])?);
        let (hours, minutes) = (integer(t[0])?, integer(t[1])?);
        // Seconds may have a fraction: digits, at most one point, at least one digit.
        let mut refused = false;
        let (seconds, scale) = match t[2] {
            None => (BigInt::from(0), 0),
            Some(s) => {
                let (int, frac) = s.split_once('.').unwrap_or((s, ""));
                if frac.contains('.') || (int.is_empty() && frac.is_empty()) {
                    return None;
                }
                // Jena's validator takes the seconds as a double (not ending in a point) and the
                // other fields as ints; its own parser then throws on what it cannot hold.
                let fits = |p: Option<&str>| p.is_none_or(|d| !overflows_int(d));
                let xsd_valid = !s.ends_with('.') && d.iter().chain(&t[..2]).all(|p| fits(*p));
                let throws = if s.contains('.') {
                    int.is_empty() || overflows_int(int) || overflows_int(frac.trim_end_matches('0'))
                } else {
                    overflows_int(int)
                };
                refused = xsd_valid && throws;
                (BigInt::parse_bytes(format!("{int}{frac}").as_bytes(), 10)?, frac.len() as u32)
            }
        };
        let fields = [d[0], d[1], d[2], t[0], t[1]].map(|f| f.map(|f| integer(Some(f)).expect("checked above")));
        let second_field = t[2].map(|_| (seconds.clone(), scale));
        let months: BigInt = years * 12 + months;
        let whole: BigInt = days * 86_400 + hours * 3_600 + minutes * 60;
        let seconds: BigInt = whole * BigInt::from(10u32).pow(scale) + seconds;
        Some(Duration {
            months: if negative { -months } else { months },
            seconds: if negative { -seconds } else { seconds },
            scale,
            has_year_month: d[0].is_some() || d[1].is_some(),
            has_day_time: d[2].is_some() || t.iter().any(Option::is_some),
            refused,
            fields,
            second_field,
            negative,
        })
    }

    /// Which fields the duration sets.
    pub fn class(&self) -> DurationClass {
        if !self.has_year_month {
            DurationClass::DayTime
        } else if !self.has_day_time {
            DurationClass::YearMonth
        } else {
            DurationClass::Mixed
        }
    }

    /// Jena's relation of two durations (`XSDDuration.durationCompare`):
    /// two of one class by Xerces' `DurationImpl.compare`, two of different
    /// classes equal only if both are zero.
    pub fn jena_cmp(&self, other: &Duration) -> Relation {
        if self.class() == other.class() {
            return match self.xerces_cmp(other) {
                Some(Ordering::Less) => Relation::Less,
                Some(Ordering::Equal) => Relation::Equal,
                Some(Ordering::Greater) => Relation::Greater,
                None => Relation::Indeterminate,
            };
        }
        if self.jena_zero() && other.jena_zero() { Relation::Equal } else { Relation::Unequal }
    }

    /// Whether each field is unset or its `intValue()` is 0 - a fraction of a
    /// second, or a multiple of 2^32, is zero to it (`durationIsZero$`).
    fn jena_zero(&self) -> bool {
        let int_value = |v: &BigInt| -> i32 {
            let (_, digits) = (v & BigInt::from(u32::MAX)).to_u32_digits();
            digits.first().copied().unwrap_or(0) as i32
        };
        self.fields.iter().flatten().all(|f| int_value(f) == 0)
            && self.second_field.as_ref().is_none_or(|(s, scale)| int_value(&(s / BigInt::from(10u32).pow(*scale))) == 0)
    }

    /// The whole seconds as written (`getSeconds()`), 0 when left out.
    fn whole_seconds(&self) -> BigInt {
        self.second_field.as_ref().map_or_else(|| BigInt::from(0), |(s, scale)| s / BigInt::from(10u32).pow(*scale))
    }

    /// Field `i` as written, signed; 0 when left out (`sanitize`).
    fn signed(&self, i: usize) -> i64 {
        let v = self.fields[i].as_ref().and_then(|v| i64::try_from(v).ok()).unwrap_or(0);
        if self.negative { -v } else { v }
    }

    /// `DurationImpl.compare`: fields past `Integer.MAX_VALUE` are
    /// indeterminate (it throws); a duration without seconds is equal to
    /// another that lands on the same instant from 1970-02-01; else the
    /// order at all four test points, indeterminate where they differ.
    fn xerces_cmp(&self, other: &Duration) -> Option<Ordering> {
        let max = BigInt::from(i32::MAX);
        for d in [self, other] {
            if d.fields.iter().flatten().any(|f| f > &max) || d.whole_seconds() > max {
                return None;
            }
        }
        if (self.second_field.is_none() || other.second_field.is_none()) && self.gregorian() == other.gregorian() {
            return Some(Ordering::Equal);
        }
        let scale = self.scale.max(other.scale);
        let mut result = None;
        for (i, point) in TEST_POINTS.iter().enumerate() {
            let order = self.added_to(*point, scale).cmp(&other.added_to(*point, scale));
            match result {
                None if i == 0 => result = Some(order),
                Some(r) if r == order => {}
                _ => return None,
            }
        }
        result
    }

    /// The instant, in seconds, 1970-02-01T00:00:00 plus the duration as
    /// `java.util.GregorianCalendar.add` adds it field by field (years,
    /// months, days, then hours, minutes and whole seconds as elapsed time),
    /// taken as UTC.
    fn gregorian(&self) -> i64 {
        let sign = if self.negative { -1 } else { 1 };
        let seconds = i64::try_from(self.whole_seconds()).unwrap_or(0) * sign;
        let months = 1970 * 12 + 1 + self.signed(0) * 12 + self.signed(1);
        let date = days_from_civil(months.div_euclid(12), months.rem_euclid(12) + 1, 1) + self.signed(2);
        date * 86_400 + self.signed(3) * 3_600 + self.signed(4) * 60 + seconds
    }

    /// A test point plus the duration, by Xerces' `add` (XML Schema part 2,
    /// appendix E): months and years, then seconds, minutes, hours and days,
    /// each carried into the next. The seconds are times `10^scale`.
    fn added_to(&self, (year, month, day): (i64, i64, i64), scale: u32) -> (Instant, BigInt) {
        let temp = month + self.signed(1);
        let (month, year) = ((temp - 1).rem_euclid(12) + 1, year + self.signed(0) + (temp - 1).div_euclid(12));
        let (digits, own) = self.second_field.clone().unwrap_or_else(|| (BigInt::from(0), 0));
        let digits = digits * BigInt::from(10u32).pow(scale - own);
        let digits = if self.negative { -digits } else { digits };
        let minute_of = BigInt::from(60) * BigInt::from(10u32).pow(scale);
        let carry = digits.div_floor(&minute_of);
        let seconds = digits.mod_floor(&minute_of);
        let carry = i64::try_from(carry).expect("whole seconds fit an int");
        let temp = self.signed(4) + carry;
        let (minute, carry) = (temp.rem_euclid(60), temp.div_euclid(60));
        let temp = self.signed(3) + carry;
        let (hour, carry) = (temp.rem_euclid(24), temp.div_euclid(24));
        let start = day.clamp(1, i64::from(days_in_month(&BigInt::from(year), month as u8)));
        let (year, month, day) = civil_from_days(days_from_civil(year, month, 1) + start - 1 + self.signed(2) + carry);
        (Instant(year, month, day, hour, minute), seconds)
    }

    /// Whether the reference gives the literal a value; see [`Calendar::valued`].
    pub fn valued(&self) -> bool {
        !self.refused
    }

    /// The lexical form of it `over / under` times, in its least form, its
    /// seconds to 18 digits after the point. Months alone are made whole, half
    /// of one a month more; `None` where a part of one is left beside days or
    /// a time, as no month has a length of its own, or `under` is zero.
    #[cfg(feature = "sparql")]
    pub(crate) fn times(&self, over: &BigInt, under: &BigInt) -> Option<String> {
        const DIGITS: u32 = 18;
        if under.sign() == Sign::NoSign {
            return None;
        }
        let negative = (over.sign() == Sign::Minus) != (under.sign() == Sign::Minus);
        let (over, under) = (over.magnitude(), under.magnitude());
        let nearest = |n: BigUint, d: &BigUint| (n * 2u32 + d) / (d * 2u32);
        let months = self.months.magnitude() * over;
        if self.class() == DurationClass::Mixed && (&months % under).bits() > 0 {
            return None;
        }
        let months = nearest(months, under);
        let one = BigUint::from(10u32).pow(DIGITS);
        let seconds = nearest(self.seconds.magnitude() * over * &one, &(under * BigUint::from(10u32).pow(self.scale)));
        if months.bits() == 0 && seconds.bits() == 0 {
            return Some(if self.class() == DurationClass::YearMonth { "P0M" } else { "PT0S" }.to_owned());
        }
        let mut out = String::from(if self.negative != negative { "-P" } else { "P" });
        let mut field = |n: BigUint, designator: &str| {
            if n.bits() > 0 {
                out.push_str(&format!("{n}{designator}"));
            }
        };
        field(&months / 12u32, "Y");
        field(months % 12u32, "M");
        let (whole, part) = (&seconds / &one, seconds % &one);
        field(&whole / 86_400u32, "D");
        let time = whole % 86_400u32;
        if time.bits() > 0 || part.bits() > 0 {
            out.push('T');
            let mut field = |n: BigUint, designator: &str| {
                if n.bits() > 0 {
                    out.push_str(&format!("{n}{designator}"));
                }
            };
            field(&time / 3_600u32, "H");
            field(&time / 60u32 % 60u32, "M");
            let seconds = time % 60u32;
            if part.bits() > 0 {
                let part = format!("{part:0>width$}", width = DIGITS as usize);
                out.push_str(&format!("{seconds}.{}S", part.trim_end_matches('0')));
            } else {
                field(seconds, "S");
            }
        }
        Some(out)
    }

    /// How many times `other` it is, two durations of days and times or two of
    /// years and months; `None` of any others, or where `other` is none.
    #[cfg(feature = "sparql")]
    pub(crate) fn ratio(&self, other: &Duration) -> Option<f64> {
        let ten = BigInt::from(10u32);
        let (over, under) = match (self.class(), other.class()) {
            (DurationClass::DayTime, DurationClass::DayTime) => {
                (&self.seconds * ten.pow(other.scale), &other.seconds * ten.pow(self.scale))
            }
            (DurationClass::YearMonth, DurationClass::YearMonth) => (self.months.clone(), other.months.clone()),
            _ => return None,
        };
        if under.sign() == Sign::NoSign {
            return None;
        }
        Some(over.to_string().parse::<f64>().ok()? / under.to_string().parse::<f64>().ok()?)
    }

    /// By months, then by seconds (SPEC §6.2, rule 3): value-equal durations compare `Equal`.
    pub fn total_cmp(&self, other: &Duration) -> Ordering {
        self.months.cmp(&other.months).then_with(|| {
            let ten = BigInt::from(10u32);
            (&self.seconds * ten.pow(other.scale)).cmp(&(&other.seconds * ten.pow(self.scale)))
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use Ordering::*;

    fn cal(s: &str) -> Calendar {
        Calendar::parse(s).unwrap_or_else(|| panic!("{s} should parse"))
    }

    #[test]
    fn the_form_picks_the_type() {
        for (s, kind) in [
            ("2024-01-02T03:04:05Z", CalendarKind::DateTime),
            ("2024-01-02T03:04:05.123+05:30", CalendarKind::DateTime),
            ("-0044-03-15T12:00:00", CalendarKind::DateTime),
            ("2024-01-02", CalendarKind::Date),
            ("2024-01-02-05:00", CalendarKind::Date),
            ("03:04:05", CalendarKind::Time),
            ("03:04:05.5Z", CalendarKind::Time),
            ("2024", CalendarKind::GYear),
            ("2024Z", CalendarKind::GYear),
            ("-2024+02:00", CalendarKind::GYear),
            ("12024", CalendarKind::GYear),
            ("2024-01", CalendarKind::GYearMonth),
            ("--01", CalendarKind::GMonth),
            ("--01--", CalendarKind::GMonth),
            ("--01--Z", CalendarKind::GMonth),
            ("--01-00:00", CalendarKind::GMonth),
            ("--01+02:00", CalendarKind::GMonth),
            ("0000-01-01", CalendarKind::Date),
            ("--01-02", CalendarKind::GMonthDay),
            ("--02-29", CalendarKind::GMonthDay),
            ("---02", CalendarKind::GDay),
            ("---31+14:00", CalendarKind::GDay),
        ] {
            assert_eq!(cal(s).kind(), Some(kind), "{s}");
        }
    }

    #[test]
    fn what_the_jdk_refuses() {
        for s in [
            "",
            "not a date",
            "2024-13-45",
            "2024-02-30",
            "2023-02-29",
            "24-01-02",
            "2024-1-2",
            "2024-01-02T03:04",
            "2024-01-02T25:00:00",
            "2024-01-02T03:60:00",
            "2024-01-02T03:04:61",
            "2024-01-02T24:00:01",
            "2024-01-02T03:04:05+15:00",
            "2024-01-02T03:04:05z",
            "03:04",
            "3:04:05",
            "--13",
            "---32",
            "---00",
            "2024-01-02 ",
            "2024-01-02T03:04:05 Z",
            "--04-31",
            "03:04:05.",
            "2024-01-02T03:04:05.Z",
            "--01Z",
            "24:00:00.5",
            "2024-01-02T24:00:00.001",
        ] {
            assert!(Calendar::parse(s).is_none(), "{s:?} should be refused");
        }
    }

    #[test]
    fn what_jena_cannot_value() {
        // A fraction past an int, in a form both validators take: the reference files it as unparseable.
        assert!(!cal("2024-01-02T03:04:05.123456789123456789Z").valued());
        assert!(!cal("03:04:05.9999999999").valued());
        assert!(cal("2024-01-02T03:04:05.123456789Z").valued());
        assert!(cal("2024-01-02T03:04:05.2147483647Z").valued());
        assert!(!cal("2024-01-02T03:04:05.2147483648Z").valued());
        assert!(cal("2024-01-02T03:04:05.00000000001230000Z").valued());
        // Where Jena's validator refuses the form, the JDK's reading stands.
        assert!(cal("02024-01-02T03:04:05.123456789123456789Z").valued());
        assert!(cal("2024-01-02T03:04:60.123456789123456789Z").valued());
        assert!(cal("123456789012-01-02T03:04:05.123456789123456789Z").valued());
        let d = |s: &str| Duration::parse(s).unwrap();
        assert!(!d("P31DT1M.5S").valued());
        assert!(!d("PT99999999999S").valued());
        assert!(!d("PT1.99999999999S").valued());
        assert!(d("PT5.S").valued());
        assert!(d("PT0.5S").valued());
        assert!(d("P99999999999DT.5S").valued());
    }

    #[test]
    fn hour_24_stands_until_the_value_is_normalized() {
        // With one timezone the fields compare as they stand: hour 24 is after 23:59:59 and after 00:00:00.
        assert_eq!(cal("23:59:59+02:00").total_cmp(&cal("24:00:00+02:00")), Some(Less));
        assert_eq!(cal("00:00:00+02:00").total_cmp(&cal("24:00:00+02:00")), Some(Less));
        assert_eq!(cal("2024-01-01T24:00:00").total_cmp(&cal("2024-01-02T00:00:00")), Some(Less));
        assert_eq!(cal("24:00:00.000"), cal("24:00:00"));
        // Normalizing to UTC - done only when the timezones differ - carries it into the next day.
        assert_eq!(cal("2024-01-01T24:00:00Z").normalized(), cal("2024-01-02T00:00:00Z"));
        assert_eq!(cal("2023-12-31T24:00:00+01:00").total_cmp(&cal("2023-12-31T23:00:00Z")), Some(Equal));
    }

    #[test]
    fn a_missing_timezone_is_utc() {
        // SPEC Appendix / rich fixture: these four are one instant, and the fifth is later.
        let same = ["2024-01-02T03:04:05", "2024-01-02T03:04:05+00:00", "2024-01-02T03:04:05Z", "2024-01-02T05:04:05+02:00"];
        for a in same {
            for b in same {
                assert_eq!(cal(a).total_cmp(&cal(b)), Some(Equal), "{a} vs {b}");
            }
            assert_eq!(cal(a).total_cmp(&cal("2024-01-02T03:04:05.5Z")), Some(Less));
        }
        assert_eq!(cal("2024-01-02T03:04:05.5Z").total_cmp(&cal("2024-01-02T03:04:05.50Z")), Some(Equal));
        assert_eq!(cal("2024-01-02T03:04:05.49Z").total_cmp(&cal("2024-01-02T03:04:05.5Z")), Some(Less));
        // The cycle of SPEC §6.2 rule 3's note, now a chain.
        let a = cal("2020-01-02T00:00:00");
        let b = cal("2020-01-02T08:00:00+14:00");
        let c = cal("2020-01-01T20:00:00Z");
        assert_eq!(b.total_cmp(&c), Some(Less));
        assert_eq!(c.total_cmp(&a), Some(Less));
        assert_eq!(b.total_cmp(&a), Some(Less));
    }

    #[test]
    fn partial_values_normalize_with_defaults() {
        // A gYear five hours east of UTC starts in the year before, at UTC.
        assert_eq!(cal("2020+05:00").total_cmp(&cal("2020Z")), Some(Less));
        assert_eq!(cal("2020-05:00").total_cmp(&cal("2020Z")), Some(Equal));
        assert_eq!(cal("2020").total_cmp(&cal("2021")), Some(Less));
        // Dates: midnight east of UTC is the day before.
        assert_eq!(cal("2024-01-02+02:00").total_cmp(&cal("2024-01-02Z")), Some(Less));
        assert_eq!(cal("2024-01-02-02:00").total_cmp(&cal("2024-01-02Z")), Some(Equal));
        assert_eq!(cal("2024-01-02").total_cmp(&cal("2024-01-02Z")), Some(Equal));
        assert_eq!(cal("2024-03-01+01:00").normalized(), cal("2024-02-29Z"));
        // Times wrap around the day; with one timezone they compare as they stand.
        assert_eq!(cal("23:00:00-02:00").normalized(), cal("01:00:00Z"));
        assert_eq!(cal("23:00:00+02:00").total_cmp(&cal("01:00:00+02:00")), Some(Greater));
        assert_eq!(cal("03:04:05").total_cmp(&cal("03:04:05Z")), Some(Equal));
        // Without a year the JDK counts in year 0, a leap year.
        assert_eq!(cal("--03-01+14:00").normalized(), cal("--02-29Z"));
        assert_eq!(cal("---01+01:00").normalized(), cal("---31Z"));
        assert_eq!(cal("--01+01:00").normalized(), cal("--12+00:00"));
    }

    #[test]
    fn durations() {
        let d = |s: &str| Duration::parse(s).unwrap_or_else(|| panic!("{s} should parse"));
        // SPEC §6.2 rule 3: P1D and PT24H are value-equal, and both below P1M.
        assert_eq!(d("P1D").total_cmp(&d("PT24H")), Equal);
        assert_eq!(d("P1D").total_cmp(&d("P1M")), Less);
        assert_eq!(d("-P1D").total_cmp(&d("PT1.5S")), Less);
        assert_eq!(d("PT1.5S").total_cmp(&d("P1D")), Less);
        assert_eq!(d("P1M").total_cmp(&d("P1Y2M")), Less);
        assert_eq!(d("P1Y").total_cmp(&d("P12M")), Equal);
        assert_eq!(d("PT1.50S").total_cmp(&d("PT1.5S")), Equal);
        assert_eq!(d("PT0.001S").total_cmp(&d("PT0.01S")), Less);
        assert_eq!(d("PT60S").total_cmp(&d("PT1M")), Equal);
        // The mixed durations the order ranks by months first.
        assert_eq!(d("P1M35D").total_cmp(&d("P2M1D")), Less);
        assert_eq!(d("-P1Y").total_cmp(&d("-P1M")), Less);
        assert!(d("P1Y2M").has_year_month && !d("P1Y2M").has_day_time);
        assert!(!d("PT5S").has_year_month && d("P3DT5S").has_day_time);
        for bad in ["", "P", "PT", "P1", "1D", "P1DT", "P1.5Y", "P1S", "PT1D", "P1M1Y", "P-1D", "PT1.2.3S", "PT.S", "p1d", " P1D", "P1D "] {
            assert!(Duration::parse(bad).is_none(), "{bad:?} should be refused");
        }
        assert!(Duration::parse("PT.5S").is_some());
        assert!(Duration::parse("PT5.S").is_some());
        assert!(Duration::parse("P99999999999999999999Y").is_some());
    }
}
