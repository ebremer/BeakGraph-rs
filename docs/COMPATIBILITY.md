# Compatibility with the Java reference

What of BeakGraph's file format this implementation reads and writes, and how each line is held to
the Java reference (BeakGraph 0.20.0 on Falcon 0.3.0). "Tested" names the test under
`crates/beakgraph-tests/tests/` (or the `cargo ci` step) and the reference-built fixtures under `testdata/`
it compares against; [`testdata/README.md`](https://github.com/ebremer/BeakGraph-rs/blob/main/testdata/README.md) says how each fixture was built.
Tests marked *ref* also run the reference jar itself when `BEAKGRAPH_REF_JAR` is set (`cargo ci --ref`).

RDF-array sequences are an option, off unless it is turned on (`-rdfarray true`), in both. Off, a build
writes format v6; on, v7 or v8. `rdf_array.rs` holds what the option changes, and what it does not.

Either way a build writes format v9 where a store holds dates or times of several timezones that the
order of the versions before goes round in a circle on (below). The reference does not know v9 yet and
refuses such a store by its version. `beakgraph` says so when it writes one.

## Format versions

| Format | Read | Written | Tested |
|---|---|---|---|
| v7, the canonical format (SPECIFICATIONS.md of 0.20.0) | yes | yes, with `-rdfarray true` | `reference_export.rs`: our N-Quads of the reference's stores are its own export's bytes, from every container. `writer_parity.rs` (*ref*): our store of a source is the reference's store of it, dataset for dataset and attribute for attribute, and the reference's `-verify -deep` and `-export` pass on ours. `suite_stores.rs`: the 2,967 stores the reference builds from the suites' documents are built here the same |
| v6, what both write with rdf-array off, the default | yes | yes | `suite_stores.rs`: the 2,969 stores the reference builds from the suites' documents are built here the same, `formatVersion` included. `turtle_export.rs`, `jsonld_export.rs`, `sparql.rs`, `graph_answers.rs` read the main line's stores (`testdata/export`, `testdata/sparql`) |
| v7 with native arrays (`-arrays`), v8 (`-arrays-only`, §7.6e) | yes | yes, with `-rdfarray true`, by every engine (`-method 0` to `5`) | `arrays.rs`: the arrays of the reference's own writers, raw byte for byte, compressed by value. `arrays_only.rs` (*ref*): four v8 stores built here are the reference's, dataset for dataset, the arrays by value; its `-verify -deep` and `-export` pass on ours, in every container; ours read its v8 stores as it does. `sparql_array.rs`: the rdf-array suite over v8 stores |
| v9, ours: a store of dates or times of several timezones that no order of v6 to v8 is an order of, `"01:00:00+02:00"`, `"23:00:00+02:00"` and `"22:00:00Z"` for one ([the text for the specification](reference-patches/spec-order-timeline.md)) | yes | yes, by every engine, for such a store and no other | `timezones.rs`: every term is found, `-verify -deep` passes, the two engines write the same bytes; a store that needs no v9 is not one. In `order/zones.rs`, what is found to be a circle is one, on 40,000 random sets |
| v3, v4, v5: id sequences single-width | yes | no | `older_versions.rs`: the reference's stores rewritten in that layout (`testdata/v3-v5`), which the reference verifies and exports as it exports the originals; ours the same |
| Stores of BeakGraph 0.18.0 and before | not tested | - | - (no fixtures yet) |

## Containers

| Container | Read | Written | Tested |
|---|---|---|---|
| HDF5 | yes, every layout HDF5 writes (Multara's `multara-hdf5`) | yes, in Falcon's layout | `containers.rs`: the tree read from the reference's HDF5 file equals the one from its Zarr copy. `libhdf5.rs`: the reference's stores rewritten by libhdf5, in its oldest and newest layouts, read as the reference's. `writer_parity.rs`. `cargo ci readers`: libhdf5 (h5py) reads ours as it reads the reference's - every object, type, shape, chunk layout, filter, attribute and byte, but the zstd frames |
| Zarr v3 directory | yes, consolidated or not, every codec but Blosc and LZ4 (Multara's `multara-zarr`) | yes, in Falcon's layout | `container_writers.rs`, `writer_parity.rs`: our Zarr tree is the reference's file for file where no zstd frame is involved. `cargo ci readers`: zarr-python reads ours as it reads the reference's |
| Zarr in one ZIP archive | yes | yes, packed as the reference's Java packs it | `containers.rs`, `container_writers.rs`: our archive is the reference's byte for byte; `cargo ci zip64`: a store read from past 4 GiB of an archive, by our reader and by Python's `zipfile` |
| Any of them over `http:` / `https:` | yes, in place by range requests | - | `remote.rs`, `https.rs`; `endpoint.rs` (*ref*): the reference's reader opens stores over HTTP from our endpoint |
| HDF5 through blocks the caller gives (`open_blocks`) | yes, in place | - | `blocks.rs` |

A zstd frame is ours, not the reference's: SPEC §5.4 leaves its bytes to the encoder. Ours are
Multara's (`mzstd`, at the level `-zstd-level` asks, 3 by default), and decode with the reference's
decoder (aircompressor): its `-verify -deep` passes on stores of levels 1 and 19, and the tests run it on
every store they write. The stores come out smaller than the reference's where long strings are many.

## What a store holds

| Part (SPEC) | Read | Written | Tested |
|---|---|---|---|
| Dictionaries: IRIs, blank nodes, literals of every value space (§7) | yes | yes | `reference_order.rs`, `reference_pairs.rs`: the term order, against the reference's dictionaries and its comparator on 217,470 pairs; `writer_parity.rs` on `testdata/rich` and `testdata/stress` |
| The quad indexes `GSPO`, `GPOS`, every access path (§8) | yes | yes | `patterns.rs`, `find.rs` |
| RDF 1.2 triple terms (§7.6a), base directions | yes | yes | `composites.rs`, `suite_stores.rs` |
| RDF-array sequences (§7.6b-§7.6d), `-seqindex` | yes | yes, with `-rdfarray true` | `sequences.rs`, `sparql_array.rs`; `writer_parity.rs` (*ref*) and `arrays_only.rs`: the element index, the reference's bytes |
| VoID statistics, `-void`, `-voidsketch`, `-voidbase` (§10.1) | yes | yes | `void.rs`: the reference's graph, blank nodes aside; its HyperLogLog estimates to the unit |
| Spatial index: Hilbert cells (§10.2) | yes | yes | `spatial.rs`: the reference's cells, quad for quad |
| Spatial index: the viewer's pyramid and grid tiles | yes | yes | `spatial.rs`: 57,323 of the reference's 57,329 quads; the 6 others are levels it repairs with JTS's `buffer(0)` |
| Shape features, `-features` (§10 (D)) | yes | yes | `spatial.rs`: what is measured on the polygon is the reference's to the bit; what is measured on its pixels (informational in the spec) is the reference's on `geo.trig`, and on 300 random polygons within 1.9% |

## Sources and exports

| | Tested |
|---|---|
| Turtle, TriG, N-Triples, N-Quads, RDF/XML, JSON-LD read | `syntax_suites.rs`: 3,628 documents of the W3C RDF 1.1 / 1.2, rdf-array and JSON-LD API suites, each refused or stored as the reference does, with rdf-array on, and those with collections with it off, and 489 probes of our own |
| `-export NT`, `NQ`, `TTL`, `TRIG`, `JSON-LD` | `reference_export.rs`, `turtle_export.rs`, `jsonld_export.rs`: the reference's bytes |
| Building in memory on N threads, or on disk (`-method 1/4/5`) | `parallel.rs`, `disk_engine.rs`: the same store, byte for byte |
| The round trip | `round_trip.rs`: eleven fixtures, each the dataset its source states against our export of our store, blank nodes matched by canonicalization |
| `-verify -deep` | `verify.rs`: the reference's deep checks find what they find in its own store, damaged an attribute at a time |

## SPARQL and the endpoint

| | Tested |
|---|---|
| SPARQL 1.1 and 1.2 over a store | `sparql.rs` (239 queries of our own, the reference endpoint's answers, among them top-N sorts Jena's comparator does not order; 58 more whose rows come in the reference's order - its join order with and without VoID statistics, a pattern ordered against the first row before it, a disjunction of equalities a branch a term; 209 more, with rdf-array on, on the terms expressions give and sequences in triple terms, 5 of them known to differ, and 389 on which values are equal, `DISTINCT` in aggregates, casts, the fields of dates and durations, sums of strings and strings as conditions, 13 of them, 147 on numbers past 64 bits and past 18 digits after the point, 2 of them, and 341 on numbers that are none of their type, casts of floats, durations, patterns and replacements, 35 of them), `sparql_suites.rs` (the W3C suites: 1,079 of 1,090 pass, 1,078 with rdf-array on), `sparql_plans.rs` (the store's planning against spareval's, joins Jena runs once a row run so) |
| SPARQL-array, with `-rdfarray true` | `sparql_array.rs`: the rdf-array contrib suite's 197 tests, and its 91 evaluation tests again over stores that hold their numeric sequences only in the arrays (v8), with and without the element index |
| `CONSTRUCT` / `DESCRIBE` answers | `graph_answers.rs`, `turtle_pretty.rs`: Jena's writers' bytes; and the JSON-LD `user-profile` profile, framed as the reference frames it (Titanium's framing and compaction), byte for byte |
| `-endpoint`: one store, or a directory as Linked Web Storage | `endpoint.rs` (*ref*): request for request the reference's statuses, media types, tags and listings |

What a query computes that is not the reference's, on purpose:

- **Patterns of `REGEX` and `REPLACE`.** The reference reads them as Java does. Here XPath, from which SPARQL
  has them, comes first: `\w`, `\d` and `\b` are of all of Unicode (`é` is a word character, `٣` a digit; in
  Java neither), `$` is the very end of the text (in Java also the place before a last line feed), and with the
  flag `m` a line ends with a line feed only. An `(?i)` in the pattern is of all of Unicode, as the flag `i` is.
  `[[:alpha:]]` is the class of letters. What XPath has nothing of is Java's. A pattern or flags that are none,
  `"("`, refuse the query where they are written in it, as there; stored or computed they are an error of the
  expression, where the reference refuses a query for a pattern it computes from constants, `CONCAT("(", "")`,
  and `REGEX` one for a pattern that is no string, `5` or `"a"@en`. A replacement with a language is an error;
  the reference takes its text. Not taken: a quantifier on something of no width, `(?=a)+`; it ends the query
  with an error, and so does a pattern that goes back more than 20 million times on one text.
- **Durations** computed are in the datatype they had and in their least form, `"PT12H"^^xsd:dayTimeDuration`
  where the reference has `"P0DT12H"^^xsd:duration`; one duration over another has its sign and the parts of its
  seconds.
- **Sequences** are ordered by the values of their elements, `SEQ(9)` before `SEQ(10)`, as a store's ids are;
  the reference sorts them by the lexical forms.
- **Fields of dates**: `MONTH` is `5`, not `05`.
- **Conditions**: an `xsd:normalizedString`, and a literal of `rdf:langString` without a language, are no strings
  to a filter or `!`, and an error; strings to the reference. A string with a language is a condition in both, as
  SPARQL 1.1 has it; the draft of SPARQL 1.2 makes it an error.
- **Filters**, in two places, are as SPARQL defines them and not as in the reference. One on a variable that a
  `VALUES` with `UNDEF`, a `BIND` of an error or a subquery leaves without a value reads what a later pattern gives
  it: `VALUES ?b { UNDEF 5 } ?b :w ?a FILTER(BOUND(?b))` has a row for each `:w`, and none there. And
  `?t IN (:x, :y)`, or `?t = :x || ?t = :y`, leaves out a row without a `?t`, of the other side of a `UNION`, and has
  a row once for a term said twice; there it is a row for each term.
- **An `OPTIONAL` that begins a group** is matched as SPARQL defines it, on its own, and not with the values of what
  the group is joined with, as in the reference: `VALUES ?s { :z } { OPTIONAL { ?s :q ?t } ?s :w ?n }` has no row
  where `:z` has no `:q` and others have one, and one row there. So is a `BIND` before the pattern of its group that
  binds what it reads: `?s :r ?n OPTIONAL { BIND(COALESCE(?s, :t) AS ?b) ?s :w ?a }` has `:t` for each `?b`, and the
  `?s` there.
- **`+` of two strings** joins them, `"a" + "b"` is `"ab"`, in both. SPARQL has no value for it, and lets an
  implementation add one.

Where the reference departs from the specifications it implements, this implementation reproduces it
when a store depends on it, and [`TODO.md`](https://github.com/ebremer/BeakGraph-rs/blob/main/TODO.md) lists each case under "Defects found in the
reference".
