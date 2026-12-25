# `xsd:dateTime`, `time`, `gDay`, `gMonth` and `gMonthDay` on a timeline (format v9)

This is a change to SPECIFICATIONS.md, written against the v7 text (rdfarray branch), where v8 is the
last version in §4.1. It replaces the clauses of §6.2 rule 3 that compare these five kinds and adds a
version. Sections below marked **(normative)** are drop-in text. The rest is explanation.

BeakGraph-rs reads and writes v9 as it is written here, since 2026-12-24 (`crates/beakgraph/src/order`,
`tests/timezones.rs`). The first draft had `dateTime` left as it was and stamped 9 every store with two
timezones among the literals of a kind; "Decisions" below says what changed and why.

XSD 1.1 Part 2 fills the absent fields of a value from 1972-12-31T00:00:00, with the last day of a month
that is given (its §D.2.1, read in a summary and not word for word), and maps a time's `24:00:00` to
`00:00:00` (its §3.3.8.2).
Every statement about BeakGraph 0.20.0 (v7) and about Jena was checked by running them, but for the two
circles of `dateTime`, which were found with BeakGraph-rs's copy of the comparison.

## Why

In v7, the same-kind clauses of rule 3 ("compare as instants after pinning a missing timezone to UTC")
are carried out with Jena's calendar comparison. That comparison handles two cases differently:

* Two values with the **same** timezone offset are compared field by field, as written.
* Two values with **different** offsets are both normalized to UTC first. A value without a date
  wraps when it is normalized: a time wraps around midnight, a `gDay` around the month, a `gMonth`
  and a `gMonthDay` around the year.

Together, the two cases are not transitive. The BeakGraph 0.20.0 comparator gives these three cycles:

| kind | v7: a < b, b < c and c < a |
|---|---|
| `xsd:time` | `"01:00:00+02:00"` < `"23:00:00+02:00"` < `"22:00:00Z"` < `"01:00:00+02:00"` |
| `xsd:gDay` | `"---02"` < `"---01+02:00"` < `"---02+02:00"` < `"---02"` |
| `xsd:gMonth` | `"--02"` < `"--01+02:00"` < `"--02+02:00"` < `"--02"` |

When a store holds such a cycle, its dictionary is not in its own order. A binary search then misses
terms (`Cannot resolve Object (not in dictionary)` on larger mixes). A check of each term against the next
need not notice: a merge sort in two halves leaves each term before the next even where the comparison goes
round in a circle. BeakGraph-rs before v9, building in memory, wrote all of 32 stores of 300 or 1,000 random
times of five timezones without an error, and none of them found all its terms.

`gMonthDay` has the same cycles, and so does hour 24 against a value with another offset (examples
below). `xsd:date`, `gYear` and `gYearMonth` are not affected: they have a year, so normalizing them
never wraps.

`xsd:dateTime` never wraps either, and is affected in two rare cases, where normalizing carries what the
fields hold as written:

* Hour 24 is the next day's midnight at UTC and its own day's end by the fields. The two spellings of
  one instant are then ordered by the fields where their offsets are the same and by their text (§6.3)
  where they are not, and the two disagree where the text of the later day comes first: at the end of
  the year 9999, in years before 0000, or with white space before one of them.
* Second 60, a leap second, is the next minute at UTC only. `00:00:60.5` is before `00:01:00.2` by the
  fields and after it at UTC.

| kind | v7: a < b, b < c and c < a |
|---|---|
| `xsd:dateTime` | `"9999-12-31T24:00:00Z"` < `"10000-01-01T00:00:00Z"` < `"10000-01-01T01:00:00+01:00"` < `"9999-12-31T24:00:00Z"` |
| `xsd:dateTime` | `"2020-01-01T00:00:60.5Z"` < `"2020-01-01T00:01:00.2Z"` < `"2020-01-01T01:01:00.3+01:00"` < `"2020-01-01T00:00:60.5Z"` |

XSD's own order puts each of these values at one point on the timeline. XSD 1.0 compares a time as a
dateTime on an arbitrary date. XSD 1.1 fixes that date and fills the other missing fields too
(`timeOnTimeline`). The order of points is total once a missing timezone is pinned, which §6.2
already requires, and it has no wrapping.

---

## §6.2 rule 3, replaced (normative)

3. **Both in the same timezone-sensitive temporal value space**: the *instant* space (dateTime incl.
   dateTimeStamp, gYear, gYearMonth, gMonth, gMonthDay, gDay; one space, as in ARQ), date, time and
   duration. A literal is in a space only if it is a *well-formed* instance.
   * Instant space: first by kind rank `gDay < gMonth < gMonthDay < gYear < gYearMonth < dateTime`.
     Within one kind:
     * gDay, gMonth, gMonthDay, dateTime: compare the literals' **points on the timeline** (§6.2.1);
     * gYear, gYearMonth: compare as instants after **pinning a missing timezone to UTC**
       *(unchanged from v7)*.

     Equal points or instants (e.g. `…Z` vs `…+00:00`, or `"---02+12:00"` vs `"---01-12:00"`) fall
     through to §6.3. (Sending a cross-kind pair to rule 5 instead put it on ARQ's lexical fallback,
     which is a cycle against the same-kind order.)
   * time: compare the points on the timeline (§6.2.1). Equal points fall through to §6.3.
   * date: compare as instants with the same UTC pinning *(unchanged from v7)*.
   * duration: *(unchanged)*.

### §6.2.1 The point on the timeline (new, normative)

The point of a well-formed `xsd:dateTime`, `time`, `gDay`, `gMonth` or `gMonthDay` literal is the instant
reached in three steps:

1. **Fill the absent fields from the reference date 1972-12-31**, as XSD 1.1's `timeOnTimeline` does (a
   dateTime has them all):
   * the year is 1972 (none of these kinds has one);
   * an absent month (time, gDay) is 12;
   * an absent day (time, gMonth) is the **last** day of the month in 1972. So `"--02"^^xsd:gMonth`
     is on 1972-02-29, `"--04"` on 1972-04-30, and a time on 1972-12-31. A gDay is in December
     1972. 1972 is a leap year, so `"--02-29"^^xsd:gMonthDay` exists.
   * Absent hours, minutes and seconds (gDay, gMonth, gMonthDay) are 0.
2. **Pin a missing timezone to +00:00.** Treat `Z`, `+00:00` and `-00:00` as the same offset, +00:00.
3. **Subtract the offset, carrying** into the minutes, hours, day, month and year of the proleptic
   Gregorian calendar. Nothing wraps. `"01:00:00+02:00"^^xsd:time` is 1972-12-30T23:00:00Z, the day
   before the reference day, and `"--01-01+02:00"^^xsd:gMonthDay` is 1971-12-31T22:00:00Z.

Hour 24 (`24:00:00`, minutes and seconds zero) is the end of its day, which is 00:00:00 of the next
day. For a time this is 1973-01-01T00:00:00 before the offset is subtracted. So `"24:00:00"` comes
after `"23:59:59"` of the same offset, as it does in v7. *(XSD 1.1 instead maps a time's `24:00:00` to
`00:00:00`. This keeps v7's place for it. See "Decisions" below.)* Second 60 is the first second of the
next minute.

Two points are compared as instants, exactly: seconds are decimals of any precision.

For two literals with the **same** offset this is the order v7 gives, but for hour 24 and second 60 of a
dateTime and second 60 of a time: v7 compares their fields as written, and so does the timeline, which
shifts both by the same amount. All other pairs that order differently have offsets that differ.

---

## §4.1, new row and stamping rule (normative)

Version table:

| v | Change |
|---|---|
| 9 | §6.2 rule 3 compares `xsd:dateTime`, `time`, `gDay`, `gMonth` and `gMonthDay` literals by their points on the timeline (§6.2.1). It no longer normalizes a date-less value to UTC around midnight, the month or the year, which v7 did whenever two offsets differed and which is not transitive. Only a store whose dictionary holds three literals of one of these kinds that v7's rule 3 puts in a **circle** (*a* < *b*, *b* < *c* and *c* < *a*) is stamped 9. In every other store v7's rule is a total order of what the store holds, and the store is in that order and stamped as before. A v8 reader refuses a v9 store by its version, as it must: it would search the store in the v7 order. A v9 reader compares in the order of the store's version: v7's rule 3 in a store stamped 8 or lower, §6.2.1 in a store stamped 9. |

The writer bullet below the table becomes:

* **A new writer MUST stamp `formatVersion = 7`**, or 8 when it holds sequences only in
  `/.BG/arrays` (§7.6e), **or 9 when v7's rule 3 puts three literals of its dictionary in a circle**
  (literals inside triple terms and sequences count too, since they are in the dictionary). A store
  stamped 9 is sorted by §6.2.1, every other by v7's rule 3: a writer MUST NOT stamp 9 a store without a
  circle. Version 9 includes 6 to 8: it says nothing of sequences, which a reader finds by the datasets
  that are there. The writer MUST write the id sequences block-structured (§5.1a) and produce a correct
  directory (§8.4).

### How a writer finds a circle (informative)

Two literals *x* and *y* of a circle have one offset and the third, *z*, another. (v7's rule is a total
order among literals of one offset, by the fields, and among literals of which no two have one, at UTC,
so neither has a circle.) Let *x* be before *y* by the fields. The three are a circle exactly where *z*
lies between the two at UTC and *y* is the first of them there: *y* < *z* < *x*. So:

1. Sort the literals of a kind by their fields at UTC, equal ones by §6.3, whatever their offsets.
2. Read them in that order, and keep for each offset the greatest literal by v7's rule among those
   that a literal of another offset has followed since. A literal that is before the one kept for its
   offset closes a circle.

Nearly no store needs this. A pair of one offset changes places at UTC only where one of the two wraps
around, has hour 24 or has second 60. A kind that has no such literal, or whose literals all have one
offset, has no circle, and a writer can note both as the literals come. A writer that sorts as it reads
sorts by v7's rule, and again only if there is a circle.

## Readers of other versions (normative)

* **A reader of v8 or lower, given a v9 store**, refuses it ("newer than this build supports"), as
  §4.1 requires. It must not open the store: it would binary-search it in the v7 order and miss terms.
  That is why the order change takes a version and is not a silent fix.
* **A v9 reader, given a store stamped 8 or lower**, uses v7's rule 3 for every comparison. That is the
  order the store was written in. Such a store holds no circle if a v9 writer wrote it. If an older
  writer wrote it, it may hold one, and a search may then miss terms (the defect this version repairs).
  To compare each dictionary entry with the next does not always show it: under a comparator that is
  not transitive every adjacent pair can ascend while the whole is in no order. BeakGraph-rs's
  `-verify -deep` therefore looks up every literal of a kind that may hold a circle
  (`testdata/timezones/circle-v6.h5` is such a store: eight times, each before the next, of which a
  search misses `"12:00:00"`). A reader can only say so; the fix is to rebuild the store with a v9 writer.
* **A v9 reader, given a v9 store**, uses §6.2.1, in `locate`, in `-verify -deep` and wherever else it
  compares two terms.

## §10.4, addition (normative for readers)

Add to the list of constants around which no range is narrowed: *"(v9) a `time`, `gDay`, `gMonth` or
`gMonthDay` constant. ARQ compares two of these with different offsets by normalizing them around the
clock (Jena's calendar comparison), so the rows a comparison accepts are not one run of the timeline
order."* Example: `FILTER(?t < "01:00:00+02:00"^^xsd:time)`. ARQ accepts `"22:00:00Z"`, which it reads
as 22:00 against 23:00 UTC. In the timeline order `"22:00:00Z"` lies after the constant, so narrowing
would drop that row. The FILTER still decides; skipping the narrowing costs only speed.

---

## Worked examples

Each point is given in UTC. The reference day for a time is 1972-12-31. A gDay is in December 1972,
and a gMonth is on the last day of its month in 1972. "v7" is BeakGraph 0.20.0's comparator. Every v7
column entry was produced with it.

### The three-literal cycle from the defect, as an order

| literal (`xsd:time`) | point |
|---|---|
| A `"01:00:00+02:00"` | 1972-12-30T23:00:00Z |
| B `"23:00:00+02:00"` | 1972-12-31T21:00:00Z |
| C `"22:00:00Z"` | 1972-12-31T22:00:00Z |

v9: **A < B < C**. In v7, A < B (same offset, fields) and B < C (21:00 < 22:00 UTC) but C < A: A was
normalized to 23:00 UTC *on the same day*, wrapped around midnight. Only the pair (A, C) changes.
Every other pair keeps its v7 answer.

### The other kinds

| kind | v7 cycle | points | v9 order |
|---|---|---|---|
| `gDay` | `"---02"` < `"---01+02:00"` < `"---02+02:00"` < `"---02"` | `---01+02:00` 1972-11-30T22:00Z · `---02+02:00` 1972-12-01T22:00Z · `---02` 1972-12-02T00:00Z | `---01+02:00` < `---02+02:00` < `---02` |
| `gMonth` | `"--02"` < `"--01+02:00"` < `"--02+02:00"` < `"--02"` | `--01+02:00` 1972-01-30T22:00Z · `--02+02:00` 1972-02-28T22:00Z · `--02` 1972-02-29T00:00Z | `--01+02:00` < `--02+02:00` < `--02` |
| `gMonthDay` | `"--02-01"` < `"--01-01+02:00"` < `"--02-01+02:00"` < `"--02-01"` | `--01-01+02:00` 1971-12-31T22:00Z · `--02-01+02:00` 1972-01-31T22:00Z · `--02-01` 1972-02-01T00:00Z | `--01-01+02:00` < `--02-01+02:00` < `--02-01` |
| `time`, hour 24 | `"12:00:00"` < `"24:00:00"` < `"12:00:00+02:00"` < `"12:00:00"` | `12:00:00+02:00` 1972-12-31T10:00Z · `12:00:00` 1972-12-31T12:00Z · `24:00:00` 1973-01-01T00:00Z | `12:00:00+02:00` < `12:00:00` < `24:00:00` |

In the last row v7 compares `"24:00:00"` with `"12:00:00+02:00"` by normalizing it to 00:00 UTC on
*the same* day. On the timeline it is the end of the reference day.

### Pairs that do not change

| pair | v7 | v9 | why |
|---|---|---|---|
| `"01:00:00+01:00"`, `"00:00:00Z"` | `00:00:00Z` first | `00:00:00Z` first | equal points (1972-12-31T00:00Z), §6.3: lexical form |
| `"23:00:00"`, `"01:00:00+02:00"` | `01:00:00+02:00` first | `01:00:00+02:00` first | v7: equal after wrapping, then §6.3. v9: 1972-12-30T23:00Z < 1972-12-31T23:00Z |
| `"24:00:00+02:00"`, `"23:59:59+02:00"` | `23:59:59+02:00` first | `23:59:59+02:00` first | same offset: fields as written = timeline |
| `"00:00:00+14:00"`, `"23:59:59-14:00"` | `00:00:00+14:00` first | `00:00:00+14:00` first | 1972-12-30T10:00Z < 1973-01-01T13:59:59Z |
| `"---15"`, `"---10+02:00"` | `---10+02:00` first | `---10+02:00` first | 1972-12-09T22:00Z < 1972-12-15T00:00Z; v7 normalizes without crossing the month |

### Which stores are stamped 9

* `{"01:00:00+02:00", "23:00:00+02:00", "22:00:00Z"}`: a circle → **9**.
* `{"01:00:00+02:00", "23:00:00+02:00", "20:00:00Z"}`: the first two change places at UTC (23:00 and
  21:00), and 20:00 is not between them → as before, 7 or 6.
* `{"08:00:00Z", "10:00:00+01:00", "17:30:00+02:00"}`: three offsets, and none wraps around → as before.
* `{"12:00:00", "13:00:00Z", "24:00:00"}`: one offset (none counts as +00:00) → as before.
* `{"---02", "---01+02:00"}`: two literals are never a circle → as before, in v7's order, `---02` first.
  In a store stamped 9, which has other literals too, `---01+02:00` (1972-11-30T22:00Z) is the first.

A reader that searches a store stamped 8 or lower for a literal it does not hold may meet a circle, of
that literal and two of the store's. It does not find the literal, which is the right answer.

---

## Decisions

Taken in BeakGraph-rs on 2026-12-24. A v9 store of the reference is the same store only if it takes the
same ones.

1. **The reference date.** Any fixed fill gives a total order. XSD 1.1's (1972-12-31, last day of the
   month) is taken because it is XSD's own and lets `--02-29` exist. Both implementations must use the
   same fill: the spec has to name it.
2. **Hour 24 in a time.** `"24:00:00"` is at the end of the reference day: after every other time of its
   offset, as in v7. XSD 1.1 maps it to `00:00:00` instead (an equal point, so §6.3 would order the two
   terms), which would change `"24:00:00"` against every same-offset time from 00:00:01 to 23:59:59.
3. **What triggers 9.** A circle, and nothing less. The first draft had "two literals of one of the four
   kinds with different offsets", which is simpler to check. It would have stamped 9 the many stores
   whose times have several offsets and no circle, and the date-times of any two offsets had `dateTime`
   been among the kinds: stores that are in order as they are, which readers of today would then refuse.
   With this one every store that v7 can hold is written as v7 writes it, byte for byte. It costs a
   writer the v7 comparator, which a reader of older stores needs in any case, and one sort of the
   literals of a kind that may hold a circle.
4. **Jena.** ARQ's FILTER comparison keeps Jena's normalization (§10.4 addition). Reporting the
   wrapping to Jena is worthwhile: XSD's order has no wrapping, and with Jena 6.2.0
   `?a < ?b && ?b < ?c && ?c < ?a` is `true` for A, B, C above (checked with `arq.sparql` over a
   `VALUES` row), as is `"22:00:00Z"^^xsd:time < "01:00:00+02:00"^^xsd:time`.
5. **date is left alone**, and gYear and gYearMonth with it. v7's date order has no cycle (none among 40
   dates with ten offsets), but it is not the timeline order either. v7 puts
   `"2020-01-02+14:00"^^xsd:date` after `"2020-01-01-14:00"^^xsd:date`, yet they start at
   2020-01-01T10:00Z and 2020-01-01T14:00Z. That is a difference from XSD, not a defect in the store, and
   v9 does not change it. A later version could move date onto the same timeline, with a version trigger of
   its own.
6. **dateTime is on the timeline.** Its circles are rare, and without it a store that holds one would
   still have no version that can hold it.
