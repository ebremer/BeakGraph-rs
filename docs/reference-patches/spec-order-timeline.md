# Draft: `xsd:time`, `gDay`, `gMonth` and `gMonthDay` on a timeline (format v9)

This is a proposed change to SPECIFICATIONS.md, written against the v7 text (rdfarray branch), where
v8 is the last version in §4.1. It replaces the clauses of §6.2 rule 3 that compare these four kinds
and adds a version. Sections below marked **(normative)** are drop-in text. The rest is explanation for
the reviewer.

There was no network access while this was written, so the XSD statements are from memory and should
be checked against XSD 1.1 Part 2 before adoption: the `timeOnTimeline` fill (year 1972, month 12,
last day of the month) and the mapping of a time's `24:00:00` to `00:00:00`. Every statement about
BeakGraph 0.20.0 (v7) and about Jena was checked by running them.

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
terms (`Cannot resolve Object (not in dictionary)` on larger mixes). `gMonthDay` has the same cycles,
and so does hour 24 against a value with another offset (examples below). `xsd:dateTime`, `date`,
`gYear` and `gYearMonth` are not affected: they have a date, so normalizing them never wraps. A search
of 160 dateTimes, 40 dates and 30 gYears with ten offsets found no cycle in the 0.20.0 comparator.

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
     * gDay, gMonth, gMonthDay: compare the literals' **points on the timeline** (§6.2.1);
     * gYear, gYearMonth, dateTime: compare as instants after **pinning a missing timezone to UTC**
       *(unchanged from v7)*.

     Equal points or instants (e.g. `…Z` vs `…+00:00`, or `"---02+12:00"` vs `"---01-12:00"`) fall
     through to §6.3. (Sending a cross-kind pair to rule 5 instead put it on ARQ's lexical fallback,
     which is a cycle against the same-kind order.)
   * time: compare the points on the timeline (§6.2.1). Equal points fall through to §6.3.
   * date: compare as instants with the same UTC pinning *(unchanged from v7)*.
   * duration: *(unchanged)*.

### §6.2.1 The point on the timeline (new, normative)

The point of a well-formed `xsd:time`, `gDay`, `gMonth` or `gMonthDay` literal is the instant reached
in three steps:

1. **Fill the absent fields from the reference date 1972-12-31**, as XSD 1.1's `timeOnTimeline` does:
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
`00:00:00`. This draft keeps v7's place for it, because no same-offset pair then changes order. See
"Decisions" below.)*

Two points are compared as instants, exactly: seconds are decimals of any precision.

For two literals with the **same** offset this is the order v7 gives: v7 compares their fields as
written, and so does the timeline, which shifts both by the same amount. Only pairs whose offsets differ
can order differently.

---

## §4.1, new row and stamping rule (normative)

Version table:

| v | Change |
|---|---|
| 9 | §6.2 rule 3 compares `xsd:time`, `gDay`, `gMonth` and `gMonthDay` literals by their points on the timeline (§6.2.1). It no longer normalizes a date-less value to UTC around midnight, the month or the year, which v7 did whenever two offsets differed and which is not transitive. Only a store whose dictionary holds two literals of one of these four kinds with **different timezone offsets** is stamped 9; in every other store the v7 and v9 rules agree on every pair it holds, and it is stamped as before. A v8 reader refuses a v9 store by its version, as it must: it would search the store in the v7 order. A v9 reader compares in the order of the store's version: v7's rule 3 in a store stamped 8 or lower, §6.2.1 in a store stamped 9. |

The writer bullet below the table becomes:

* **A new writer MUST stamp `formatVersion = 7`**, or 8 when it holds sequences only in
  `/.BG/arrays` (§7.6e), **or 9 when its dictionary holds two literals of the same one of
  `xsd:time`, `gDay`, `gMonth`, `gMonthDay` whose timezone offsets differ** (a literal without a
  timezone counts as +00:00; literals inside triple terms and sequences count too). Version 9
  includes 8: a store that needs both is stamped 9. The writer MUST write the id sequences
  block-structured (§5.1a) and produce a correct directory (§8.4).

## Readers of other versions (normative)

* **A reader of v8 or lower, given a v9 store**, refuses it ("newer than this build supports"), as
  §4.1 requires. It must not open the store: it would binary-search it in the v7 order and miss terms.
  That is why the order change takes a version and is not a silent fix.
* **A v9 reader, given a store stamped 7 or 8**, uses v7's rule 3 for every comparison. That is the
  order the store was written in. Such a store holds no pair of these kinds with different offsets if
  a v9 writer wrote it. If an older writer wrote it, the store may hold such a pair, and the dictionary
  may then be out of order (the defect this version repairs). `-verify -deep` compares each dictionary
  entry with the next, so it may report such a store. It can also miss one: under a comparator that is
  not transitive, every adjacent pair can ascend while the whole is out of order. A reader that finds
  such a pair in a store stamped below 9 can only say so; the fix is to rebuild the store with a v9
  writer.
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

* `{"01:00:00+02:00", "23:00:00+02:00", "22:00:00Z"}`: offsets +02:00 and +00:00 → **9**.
* `{"01:00:00+02:00", "23:00:00+02:00"}`: one offset → 7. Both rules order it A < B.
* `{"12:00:00", "13:00:00Z", "--05+02:00"^^gMonth}`: the times have one offset (none counts as
  +00:00); the gMonth is the only one of its kind → 7.
* `{"---02", "---01+02:00"}`: offsets +00:00 and +02:00 within gDay → **9**. This pair changes order:
  v7 puts `---02` first, v9 puts `---01+02:00` (1972-11-30T22:00Z) first.
* `{"---15", "---10+02:00"}`: offsets differ → **9**, although v7 and v9 agree on this pair. The rule
  is about offsets, not about pairs: it stays simple to apply, and a reader's binary search for a
  constant with a third offset then follows the store's own order.

---

## Decisions for the maintainers

1. **The reference date.** Any fixed fill gives a total order. XSD 1.1's (1972-12-31, last day of the
   month) is proposed because it is XSD's own and lets `--02-29` exist. Both implementations must use
   the same fill: the spec has to name it.
2. **Hour 24 in a time.** This draft puts `"24:00:00"` at the end of the reference day: after every
   other time of its offset, as in v7. XSD 1.1 maps it to `00:00:00` instead (an equal point, so §6.3
   would order the two terms). The draft's choice changes no same-offset pair from v7. XSD 1.1's would
   change `"24:00:00"` against every same-offset time from 00:00:01 to 23:59:59.
3. **What triggers 9.** "Two literals of one of the four kinds with different offsets" is cheap for a
   writer to check while it collects literals. A narrower trigger, "a pair the two rules order
   differently", would stamp fewer stores 9 but needs the v7 comparator inside every v9 writer.
4. **Jena.** ARQ's FILTER comparison keeps Jena's normalization (§10.4 addition). Reporting the
   wrapping to Jena is worthwhile: XSD's order has no wrapping, and with Jena 6.2.0
   `?a < ?b && ?b < ?c && ?c < ?a` is `true` for A, B, C above (checked with `arq.sparql` over a
   `VALUES` row), as is `"22:00:00Z"^^xsd:time < "01:00:00+02:00"^^xsd:time`.
5. **date is left alone.** v7's date order has no cycle (none among 40 dates with ten offsets), but it
   is not the timeline order either. v7 puts `"2020-01-02+14:00"^^xsd:date` after
   `"2020-01-01-14:00"^^xsd:date`, yet they start at 2020-01-01T10:00Z and 2020-01-01T14:00Z. That is a
   difference from XSD, not a defect in the store, and this draft does not change it. A later version
   could move date onto the same timeline, with a version trigger of its own.
