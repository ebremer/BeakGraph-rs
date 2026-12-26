# Changelog

Nothing has been released yet: the crates are at 0.1.0 and unpublished. Until a first release, this
file records what each stage of the work added, newest first. [`TODO.md`](TODO.md) holds the plan, and
[`docs/COMPATIBILITY.md`](docs/COMPATIBILITY.md) what is read, what is written and how each is tested.

## Unreleased

### Added
- Format v9, for stores of dates or times of several timezones that no version before can hold. Up to v8 two
  `xsd:time`, `gDay`, `gMonth`, `gMonthDay` or `dateTime` literals of one timezone are ordered by their fields
  and two of different ones at UTC, and three can then stand in a circle: `"01:00:00+02:00"`,
  `"23:00:00+02:00"`, `"22:00:00Z"`. The disk engine mostly refused such literals, "the format's term order is
  not consistent over these terms". The in-memory engine wrote a store without an error that did not find some
  of its own terms, so that a query that names one had no answer: of stores of random times of five timezones,
  6 of 16 with nine times and all 32 with 300 or 1,000, which missed up to 82 of 300. In v9 they are ordered
  by their points on the timeline (`order::TermOrder`), and every term is found. Only a store that holds such
  a circle is v9, from either engine; every other is written as before, byte for byte. Builds before this one
  refuse a v9 store, and so does the reference for now; `beakgraph` says so when it writes one, and
  `convert::Converted::format_version` does in the library. The text for the specification is
  [`docs/reference-patches/spec-order-timeline.md`](docs/reference-patches/spec-order-timeline.md).
- `-verify -deep` finds every store of a version before v9 that misses such a term; one of more than 255
  literals could pass. Such a store is to be built again. Its quads are all there, and its export is whole.
- SPARQL: `REGEX` and `REPLACE` take what the reference's do of a pattern: look-ahead and look-behind,
  back-references, atomic groups and possessive quantifiers, `\Q...\E`, `\h`, `\v`, `\R`, `\Z`, `\e`, `\cA`,
  `\0101`, `\p{Punct}` and the like, which were errors: a filter left every row out. Such a pattern may go back
  and try again 20 million times on a text, a second or two; one that would longer ends the query with an error.
  All others run as before and as fast, whatever the text. `\s` is no longer a no-break space, nor `.` a
  carriage return, as XPath has them and Java; `\w`, `\d` and `\b` stay all of Unicode and `$` the very end, as
  XPath has them (`docs/COMPATIBILITY.md`). A new dependency, `fancy-regex`, with the feature `sparql`.
- SPARQL: `"a" + "b"` of two strings is `"ab"`, as in the reference. It had no value, which is what two tests of
  the W3C's suite want.
- SPARQL: a `dayTimeDuration` times a number, a duration over a number, and one duration over another:
  `"P1D"^^xsd:dayTimeDuration * 1.5` is `P1DT12H`. They had no value.
- A limit on what a query holds in memory: `-memoryMB <n>`, at an endpoint 4,096 for each query unless
  told (0 for none; `Config::memory_bytes`, none unless set), for `-query` none unless given. A query over
  it is answered 503, as one over its time. `sparql::Cancellation::with_memory` and `is_over_memory` in the
  library, for a program whose global allocator is a `memory::Metered`, which counts; an endpoint with a
  limit does not start without one. The threads of a query are counted together, what the store's caches
  keep is not counted, and a query may be over by the last growth of one table before it stops.
- A `BeakGraph` can be cloned: the same open store and its caches, under a base and options of its own.
- `-zstd-level <1-22>` and `BuildOptions::zstd_level` (also `StoreBuilder::zstd_level`,
  `DiskStoreBuilder::zstd_level`, `StoreWriter::zstd_level`, `FcdWriter::with_level`, `encode_at`): how
  hard zstd compresses the string dictionaries' long fragments and, in Zarr, the compressed typed
  arrays, whose shards say the level. zstd's default, 3, unless given; any level reads the same, here
  and in the reference.
- `sparql::Cancellation::after`: a switch that throws itself once an evaluation has taken so many steps
  (`Cancellation::is_spent`): a bound on its work, and on what it may hold. And a cancelled
  `BeakGraph::evaluate_then` stops where it computes, not only where it reads: a product of `VALUES`
  ran on for hours past its time, an `ORDER BY` over one holding every solution. A term copied from
  one solution to another is a step, and so is a pattern the planner visits; one it copies, as `GRAPH
  ?g` is made into each named graph, is many, since four of those in one another took 64 GB. Every 64
  steps the switch is looked at. The workers of a split query stop too; only the steps of the thread that asks
  are counted. No query timed was slower. A long text is a step for each 64 bytes of it.
- `sparql::Cancellation::with_check`: a check of the caller's own, asked wherever the switch is looked at,
  on every thread of the evaluation, which throws it by saying so: for a bound only the caller can tell,
  such as the memory its allocator has given.
- `BeakGraph::open_blocks`: an HDF5 store read in place through blocks the caller gives
  (`beakgraph::Blocks`: the length, the blocks' size, a block by its index), for bytes that are neither
  a path nor a URL - behind a server's own storage, with its access checks. It takes the path of a
  store read over HTTP, without HTTP's cache: what is worth keeping, the caller keeps. A block that
  cannot be read, or is not the length it should be, is the error of the call that needed it.
- `BeakGraph::set_cached_terms`: how many terms each of the dictionary's caches keeps, 1,048,576
  unless set; fewer where many stores are open at once.
- `BeakGraph::evaluate_then`: a query's answer handed to a closure within the call, in a format
  given ahead - as results, or as an `Answer::Written`: the solutions of a query split among workers
  written in the JSON results format by the workers that found them, each its runs, put out in their
  order as they come (`Written::write`), however many, none gathered first and no row's terms handed
  from thread to thread. The bytes are the one thread's writer's. The endpoint and the CLI answer so.
  Its first pattern is cut into 1,024 runs a worker, each reached in the index rather than row by row
  (a scan passes over a run of rows by its length, or jumps to a row by its rank), a few megabytes of
  chunks a worker waiting to be put out at the most. Not streamed: another format, a `DISTINCT` or an
  `OFFSET` at the top, an answer sorted after. OKN's `scales/ontology-by-docket-entry`, 2.2 GB, answers
  in 2.7 s from 14.6 s (Java 65 s), `scales/ontology-and-nature-of-suit`, 4.0 GB, in 3.7 s from 22.8 s
  (Java 101 s).
- SPARQL: a query split among workers (`sparql/parallel.rs`), its rows in the order one thread gives them.
  A query whose rows all come from its first triple pattern, each run through the rest in turn -
  lookups, filters, `BIND`, `EXISTS`, the left of a `MINUS`, a `VALUES` of one row before - has that
  pattern's rows cut into consecutive runs, up to 16, each evaluated whole by a worker with a dataset
  and an evaluator of its own; the runs' rows put one after the other, a top `DISTINCT` and `OFFSET`
  taken of them all. Where the answer is sorted after, a hash join or an `OPTIONAL` the
  pattern is under is split too. Not split: an aggregate, a `UNION` or a `GRAPH` above the pattern,
  `REDUCED`, a `LIMIT` of an answer not sorted after (one thread stops at its last row), the fast
  paths, the spatial index, sequences; an answer not sorted after past 2 million rows is left to one
  thread. `QueryOptions::one_thread` keeps a query on one. On the OKN registry's
  examples: PFAS facilities 7.0 s from 46 s (Java 47 s), `prokn/lincs_kinase_perturbations` 20 s from
  45 s (Java 142 s), `scales/jail-population` 0.8 s from 4.0 s (Java 6.6 s), the same rows in the
  same order. The rows of the pattern split at are counted with the values a `VALUES` of one row
  before it sets, as the evaluator asks for them: counted without, OKN's oard-kg examples were split as
  2.3 million rows for 224, and every worker but the first had nothing to read.

- Native arrays (`-arrays`, `-arrays-compress`, `-arrays-min`, `-arrays-min-rows`,
  `-arrays-time-unit`, SPEC §7.6c): the numeric sequences as typed tensors and ragged arrays, and
  those that mix types by position as record tables, in `/.BG/arrays`, written by the in-memory
  engines. Raw arrays are the reference's byte for byte in HDF5, Zarr and a Zarr archive (checked
  against its own `SequenceArrays` and writers on Falcon, `testdata/arrays`); compressed ones hold
  its values. h5py and zarr-python read them. A tensor or ragged class's sequences are read from
  their arrays, and `-verify -deep` checks every row against its canonical elements.
- `-arrays-only` (format v8, SPEC §7.6e), in the in-memory engines: those sequences held only in
  the arrays, their leaves without dictionary rows of their own; such a store is read, located on
  terms, verified and exported. Our v8 stores are the reference's, dataset for dataset, and the
  reference verifies and exports them (`arrays_only.rs`).
- Aggregates over joins on ids, in workers (the reference's `GroupOnIds`): `COUNT(*)`, `COUNT(?v)`,
  `COUNT(DISTINCT ?v)`, `SUM`, `AVG`, `MIN` and `MAX` grouped by variables over triple patterns, with
  `OPTIONAL` blocks and numeric filters, joined by index lookups on every thread - 6 to 28 times faster
  on 5 million triples, the answers the evaluator's, totals of doubles to the last digit.
- The endpoint's JSON-LD `user-profile` profile (`Accept: application/ld+json;profile=user-profile`):
  a `CONSTRUCT` or `DESCRIBE` answer framed as a `geo:FeatureCollection`, as the reference frames
  it, byte for byte - a port of Titanium 1.7.0's framing and compaction (`rdf::jsonld::frame`).
- `-arrays` and `-arrays-only` on the engine that sorts on disk (`-method 1, 4, 5`), which writes
  the in-memory engines' store, byte for byte; it refused them before.
- SPARQL's sequence patterns over v8 stores: a sequence held only in the arrays is matched by term,
  as the reference's `SequenceMatcher` matches it - its prefix found by terms, its leaves bound by id
  only where its class shares values with the dictionary, the element index's candidates joined by
  the held sequences. Before, such a sequence read as empty, and 52 of the rdf-array suite's 91
  evaluation tests failed over v8 stores.
- Tests against the v7 reference, which turned out to be at hand: Turtle and TriG exports of
  sequences, the element index's bytes (`-seqindex`), the W3C SPARQL suites' answers recorded again
  (592 of 602 the same, none it fails), the query corpus and its graph answers checked again.
- Typed arrays in both containers (`container::typed`): every element type of `/.BG/arrays`,
  contiguous or chunked by rows with shuffle and deflate and a fixed-array index in HDF5, strings in
  the global heap; raw chunks or zstd shards in Zarr.
- `docs/reference-patches`: patches, with tests, for four of the reference's defects, issue texts
  for two of Jena's, and draft spec text for a transitive order of timezoned times.
- `-features`: each polygon's 2-D shape features (MeshSurface, Perimeter, the ratios,
  Maximum2DDiameter, the pixel surface and axis lengths, Elongation; the centroid and the major and
  minor axes). Those measured on the polygon are the reference's to the bit, those measured on its
  pixels close to it.
- `cargo ci readers`: libhdf5 (through h5py) and zarr-python read our stores of the reference's
  fixtures as they read the reference's.
- Examples in the API docs that run as tests; `docs/COMPATIBILITY.md`; this file.
- `-status`: the reference's end-of-run counters, and each conversion numbered as it ends.
- `-verify -deep` runs the reference's checks of the triple-term band and the sequence suffix, the
  slot count and the sequences' depth; a store whose bands do not match its `datatypes` column is
  refused when it opens, as the reference refuses it.
- Tests: stores written by libhdf5 in its oldest and newest layouts; the round trip from a source to
  our export of our store, blank nodes matched by canonicalization.
- Tests: stores of format versions 3, 4 and 5, their id sequences single-width (`testdata/v3-v5`),
  which the reference reads as we do.
- `cargo ci zip64`, a step run only when named: a store read from past 4 GiB of a ZIP archive, by
  our reader and by Python's `zipfile`.
- SPARQL: counts grouped by, `DISTINCT` and `COUNT(DISTINCT)` of any variable of one pattern read as
  ids, no term made, and a scan of a graph divided among the threads: the objects of 5.4 M triples
  counted in 0.24 s, from 2.43 s.
- Both crates package and build from their packages (`cargo package`), ready to publish: the
  repository named, the license in each, docs.rs with every feature.

### Fixed
- HDF5: a typed array of `/.BG/arrays` that another program wrote again through HDF5's `scaleoffset` filter is
  read right where a chunk of integers is as long with the filter as without it, as one of three `int64` can be.
  Its numbers were wrong, without an error, and so were a format v8 store's sequences, which are stored only
  there. The fix is Multara's (`dd3d2dc` there). No store that BeakGraph or the reference writes has that filter.
- SPARQL: a string with a language is a condition as any string is, true unless it is empty: `FILTER("a"@en)`,
  `!?label`, `IF(?label, ...)`. It was an error, and a filter left the row out, which is what the draft of SPARQL
  1.2 and a test of its suite want. With this and the one before, 1,079 of the 1,090 tests of the W3C's SPARQL
  suites pass, three fewer, and 595 of the 602 queries in them are answered as the reference answers, three more.
- SPARQL: a pattern of `REGEX` or `REPLACE` written in the query that is none, `"("`, or flags that are none,
  refuse the query, HTTP 400 at an endpoint, as in the reference. The expression had no value, and a filter with
  it left every row out without a word.
- SPARQL: a filter `?t = :x`, `sameTerm(?t, :x)`, `?t = :x || ?t = :y` or `?t IN (:x, :y)` gives no row a value it
  does not have. After an `OPTIONAL` or a `UNION` that binds `?t` in some rows only, or to something else, it could
  give rows that are none, and a term said twice gave each row twice. The reference has these rows for `||` and
  `IN`; this is SPARQL's definition.
- SPARQL: a filter on a variable of a `VALUES` with `UNDEF` is applied to the whole group:
  `VALUES ?b { UNDEF 5 } ?b :w ?a FILTER(BOUND(?b))` had no row. The reference has none either; this is SPARQL's
  definition.
- SPARQL: the same for a variable that a `BIND` of an error, or a subquery that selects or groups by it, leaves
  without a value and another part of the group gives one: `BIND(1/0 AS ?a) ?t :w ?a FILTER(?a = 5)` had no row.
- SPARQL: a `BIND` in a group, an `OPTIONAL` or a `UNION` is joined with the value a row has for its variable
  already: `VALUES ?s { :t } { BIND(:y AS ?s) ?t :q ?s }` had a row, with `:y` for the `:t`.
- SPARQL: `GRAPH ?g { ... }` around a `UNION`, a group in braces or an `OPTIONAL` that is joined on its own gives
  `?g`, and rows of one graph only: `GRAPH ?g { ?s :q ?t { ?t :w ?n } UNION { ?s :r ?n } }` had no `?g` and joined
  what is in one graph with what is in another.
- SPARQL: a variable a subquery uses and does not select is not the one of that name outside of it:
  `?s :w ?a { SELECT ?a { ?x :w ?a . ?s :q ?x FILTER(?s != :y) } }` had no row.
- SPARQL: a `MINUS` in an `OPTIONAL` or a group whose sides share no variable takes no row away:
  `?b :r :x OPTIONAL { ?b :w ?n MINUS { ?x :r ?y } }` never had a `?n`.
- SPARQL: an `OPTIONAL` that begins a group is matched without the values of what the group is joined with:
  `VALUES ?s { :z } { OPTIONAL { ?s :q ?t } ?s :w ?n }` had a row for a `:z` without a `:q`, where others have one.
  The reference has the row too; this is SPARQL's definition.
- SPARQL with rdf-array on: a filter on a variable that an empty slot of a sequence left without a value, and
  another part of the group gives one, is applied to the whole group: `?s :p (?a ?b ?c) . ?s :w ?b FILTER(?b = 5)`
  lost its rows.
- SPARQL with rdf-array on: `UNNEST(?l AS ?m AT ?i)` whose `?m` or `?i` has a value already gives the members that
  are that value. It was refused as a syntax error, or, with the value from a `VALUES` or a group beside it, could
  give members that are not.
- An endpoint that refuses a request before it has all of it (400, 408, 413, 431), or a connection because it has
  as many as it serves at once (503), hears the client for up to a second more before it closes the connection: a
  client on Windows could lose the answer.
- A `CONSTRUCT` or `DESCRIBE` answer written as RDF/XML or JSON-LD took time with the square of what it holds:
  20,000 values of one subject and property 6 s and more than 18 s, now 0.2 s. Many prefixes in the query cost
  JSON-LD the same way, and so did a large context in a JSON-LD source.
- An endpoint over a directory lists and serves a file whose name is not UTF-8 by its bytes, `a%FF.txt`; it was
  listed as `a%EF%BF%BD.txt`, and found by neither.
- SPARQL: a number written in a query that is none of its datatype, `"300"^^xsd:byte`, is no number, as a stored
  one is not: `+ 1` was 301. `xsd:double` and `xsd:decimal` of a float or a double have one value where they are
  given and where they are compared: `xsd:double("0.1"^^xsd:float) = 0.1e0` and `xsd:decimal(0.1e0) = 0.1` were
  false.
- A store that is damaged or made to harm is an error where it filled memory or panicked: chunks its metadata
  declares and its file never had, sequences that each hold the one before twice, an element index or a
  class's arrays that do not fit one another, a count no directory has blocks for. `-verify` says FAIL.
- A store over HTTP is read from a server that answers `HEAD` itself and redirects the reads, that sends
  interim responses (`103 Early Hints`) first, or that wants the user and password its URL gives, which were
  dropped: they are sent to that server alone, and are in no message. A redirect from `https` to `http` is
  not followed. A kept connection that was closed is followed by a new one, not by another kept as long.
- `BeakGraph::graphs`, `Dictionary::entity`, `predicate` and `object` of a remote store that cannot be read
  give the error; they panicked.
- An endpoint with no file descriptor left took a whole processor until it had one; it waits, and a connection
  takes one, not two. Its time limit counts from the request, with opening the store and reading the query in
  it. `?page=` of a number past 2^61 gave a page or panicked; it is 404. An `Endpoint` that is dropped scans
  its directory no more.
- A finished store that Windows, or a Windows disk under WSL, refuses to move to its place, as it does while
  another program has a file in it open, is moved as soon as it can be, for up to 5 s.
- A file whose name is not Unicode text is converted, exported, queried and verified under the name it has;
  such an argument panicked, and in a directory two of them could be written to one store.
- SPARQL: integers past 64 bits and decimals past 18 digits after the point, or some 20 before it, are
  computed with, compared, tested and rounded, as in the reference: `9223372036854775807 + 1`, `?v > 0` of a stored
  `0.1234567890123456789012`, `isNumeric`, `ABS`, `CEIL` and the like had no value, and a filter dropped the
  row. A stored decimal past 18 digits was compared as if rounded to them. `1/3 > 0.333333333333333333` is
  true. Queries without such numbers take no longer, but for one that computes with many terms that are no
  numbers, up to a quarter more.
- SPARQL: `x IN ()` is false whatever `x` is, where it had no value for an IRI or a date; a number compared with
  NaN is neither less nor greater, where that had no value; a stored literal out of the range of its datatype,
  `"300"^^xsd:byte`, is no number.
- An endpoint closes the connection of a client that hardly reads its answer: one that took a few bytes now
  and then held it, and the query it was of, as long as it liked. A client has 120 s of waiting in all, and a
  second more for each KiB it takes.
- An endpoint answers 400, not 500, to a `Host` that is no host and to a `Forwarded` or `X-Forwarded-*` header
  that names none; 400 also to two `Host` fields, an empty one, or one with more than a host and a port in it.
- Reading nothing at the very end of an array in chunks panicked, which a damaged store could ask for.
- An endpoint opened a store again, with caches of its own, for each `Host` a client named it by, up to 64
  times. It is opened once.
- A graph answer that is a long chain of blank nodes ended the process as RDF/XML (1,000 of them) or
  framed as JSON-LD; so did 50,000 `GEOMETRYCOLLECTION(` in one another in a query or a build with
  `-spatial`. RDF/XML and geometries are taken however deep; JSON-LD past 5,000 levels is an error.
- A literal, IRI or datatype longer than the 256 MiB a reader takes was written, and no query that met it
  answered. The conversion fails and names it.
- `REPLACE` reads its replacement as XPath has it, and the reference since Jena 6.4.0: `"$1x"` is the group 1 and
  an `x`, `"$12"` the group 1 and a `2` where there are fewer than twelve, a group that is not there nothing,
  `"\$"` a dollar and `"\\"` a backslash; any other `$` or `\` is an error, and with the flag `q` each stands for
  itself. A match of no characters is replaced only where it is the first.
- SPARQL: an expression that computes nothing gives the term it was given or is written with, as the
  reference's does: `+01`, `-01`, `STRDT("01", xsd:integer)`, `xsd:string("01"^^xsd:integer)`, what an
  `IF`, a `COALESCE`, `OBJECT` or `s[i]` passes on, a cast within a cast, and what `STR`, `DATATYPE`,
  `sameTerm`, `SEQ`, `MIN`, `MAX`, `SAMPLE` and `SUM` are given of them, were read by their values:
  `"01"^^xsd:int` came out as `"1"^^xsd:integer`. So does the object of a triple term made in a query. What
  is computed is written as Jena writes it: `STR(1e0 + 1)` is `"2.0e0"`, `STR(1/3)` has 24 digits.
- SPARQL: `xsd:integer`, `xsd:decimal` and `xsd:boolean` of any number, `xsd:boolean` of a string or a
  tagged literal, and `xsd:time` of a date-time are Jena's casts: `xsd:integer(1e30)` had no value,
  `xsd:decimal(-1.9e0)` was `-1.899999999999999911`, `xsd:boolean(" 1")` was true. A date-time made by
  `STRDT` or `NOW` is compared by its rules, as a stored one is: one without a timezone against one with is
  undecided within 14 hours, where it was false.
- SPARQL: `DISTINCT` in an aggregate tells terms apart, as the reference's does, and not values or strings:
  `SUM(DISTINCT ?v)` of `1`, `01` and `1.0` was 2.0 and is 3.0. `COUNT` of an expression passes over the rows
  where it is an error; one such row left it without a value.
- SPARQL: casts to the types derived from `xsd:integer` (`xsd:int`, `xsd:long`, `xsd:unsignedByte` ...), refused
  before; from one duration type to another by the fields they have, `xsd:dayTimeDuration("P1Y2M3DT4H"^^xsd:duration)`
  being `P3DT4H`; and to dates and times by the form they are cast from: `24:00:00` stays on its day.
- SPARQL: `xsd:anyURI(?x)`, refused before, is the reference's cast: any literal whose text is a URI by its
  rules, `"a b"` among them, `"%zz"` and `"x:"` not.
- SPARQL: `YEAR`, `MONTH`, `DAY`, `HOURS`, `MINUTES`, `SECONDS`, `TZ` and `TIMEZONE` take what they take in the
  reference beside date-times, and had no value of: the `g*` types (`YEAR("2020"^^xsd:gYear)`), and all but
  the last two a duration (`HOURS("P1DT5H"^^xsd:duration)` is 5).
- An endpoint over a directory serves a file as soon as it is there: one moved in with the date it had, or on
  a disk whose clock is behind the server's, was 404 until the next scan, 30 s.
- SPARQL-array: two sequences are `=` if they are the same terms, as in the reference, and were where their
  elements were equal in value; a sequence is unequal to anything else, where it was an error, so that
  `FILTER(?x != 1)`, `NOT IN` and `!(?x = 1)` dropped the rows with one. `IN` takes sequences.
- SPARQL-array: a sequence in TSV and CSV results is written as the reference writes it, `( 1 2 3 )` in TSV.
- SPARQL-array: a triple term made in a query may have a sequence as its object: it answered with an
  internal name, as `MAX` and `MIN` of sequences made in the query did. `STR` of one is the reference's.
- An endpoint gives a client 60 s for the whole of a request, and 30 s to begin one: it had 30 s for each
  read, so a byte now and then held a connection for good. Past it, 408. The empty lines before a request
  and the trailers of a chunked body are bounded too.
- An endpoint refuses, 400, a request whose length can be read two ways: `Content-Length`s that differ or
  beside a `Transfer-Encoding`, `Content-Length: +18`, a folded header.
- A Zarr store whose metadata gives an array a length no store has - 2^62 bytes in chunks of 1 - was a
  panic or as many zeros. It is an error, over HTTP too.
- An RDF/XML entity that names itself through a parameter entity ended the process. It is an error in the
  document, and entities within one another are read however deep.
- The writing of a graph answer as RDF/XML or JSON-LD, its framing, a count off the index by many values,
  and an explained query (`-explain`) while it computes stop at the time limit. One stopped before its
  first row, as in a sort, is told by its plan alone.
- The dictionary's cache of terms weighs a sequence by its elements, not as 512 bytes whatever it holds.
- Queries that ran on past their time limit, or filled memory before it was looked at:
  - `CONCAT` of a text with itself again and again, and one `REPLACE` that makes a long text of a short
    one. No text a query makes is longer than the 256 MiB a store's term may be: past it, an error;
  - joins of solutions that bind nothing (`VALUES ?v { UNDEF ... }`, `{} UNION {}`);
  - comparisons within one another, `((?a = ?p) = ?p) ...`: 14 took 5.6 GB. Where they are within an `IF`,
    very many are refused;
  - `SELECT (?a + ?a AS ?b) (?b + ?b AS ?c) ...` that does not parse, and a query that is wrong within
    `!(` in one another: read for a time that doubled with each, before any limit began;
  - sub-selects with a `GROUP BY` within one another: each doubles the time to plan. More than 17 are
    refused;
  - `GRAPH ?g` within one another: what is the same in every graph is made once, not for each, and past
    half a million patterns the query is refused. Before, 25 of them took more than 7 GB;
  - the quotient of a decimal with very many zeros, and a sequence pattern with many gaps.
- `DESCRIBE` took a time quadratic in what it describes, and did not look at its time limit while it read
  that: 60,000 resources in 0.6 s, from 11.1 s.
- `rdf:_40000000` in a graph answered or exported as RDF/XML took 6.4 GB.
- A Zarr store that is replaced is moved aside, and removed once the new one is in its place: stopped
  while the old one was removed, there was none. What came to be at the destination during the build and
  is no Zarr store is left as it is.
- Two builds of the disk engine never share a workspace, where two processes of one id - each the first
  of its container - build in one directory.
- A query cancelled, timed out, or whose remote store stopped being served, while its rows came from
  workers never returned: a group waited for rows no worker would send, and at an endpoint kept its
  connection's place for good; a sorted answer over a product computed on. It ends with the error, its
  workers with it.
- A query nested deep, or flat and long - a thousand `UNION`s, `OPTIONAL`s, `BIND`s or triple patterns -
  ran out of stack and ended the process, an endpoint with every client of it. A query is measured
  against the stack it has before it is read and before it is evaluated, and one too deep is an error,
  400 at an endpoint: `BeakGraph::set_query_stack`, `with_query_stack`, `query_stack`,
  `sparql::QUERY_STACK` (2 MiB, a thread's own unless told). An endpoint's connections have 16 MiB, the
  command line 64. A debug build, whose frames are larger, lets through less.
- With RDF-array on, a query with a sequence was refused if it had a combining character in a name or a
  `\u` escape in an IRI.
- A request whose handling panicked kept its place among the 512 connections an endpoint serves at once;
  such as an `Accept` with many weights, some `NaN`. It is answered 500, its place given back, and the
  locks it held are taken by the next all the same. A weight that is no number is as none.
- `-query ... -dest` naming the store it reads destroyed the store: refused. An answer takes the place of
  the file that was there once it is whole: a query that fails leaves that file as it was.
- One source converted onto a store that exists replaced it: it is passed over without `-force`, as a
  directory's are and as the reference does, and a source is never replaced by its own store.
- A finished store that could not be moved to its destination was deleted, while the error said where it
  was kept. It is kept.
- `-export` of two stores to one file - `a.h5` and `a.zarr` - wrote the second over the first: the second
  is told as failed. A file that an export replaces is named in a warning.
- A count or a group over a block with a nested group in it (`{ ?x :p ?c { ?y :q ?x FILTER(?c < 9) } }`,
  or an `OPTIONAL { ?y :r ?c }` there) let the nested group see the variables around it, and counted rows
  that are not there. Such a block is left to the evaluator, unless the nested group names only its own.
- `SEQ` of more than 64 variables gave internal terms (`urn:x-beakgraph:kept`) in place of the first ones.
- CSV results are quoted as Jena quotes them: an IRI with a comma or a quote in it is one field, a triple
  term is one field, spelled as in TSV, and an empty string is `""`, apart from an unbound value.
- `Converted::source_quads`, which the CLI prints, no longer counts the quads `-spatial` and `-features`
  derive.
- A copy of a Zarr store (`copy_store`, and a store converted to another container) kept a raw array
  of strings raw: it was sharded and compressed, as if the source's were, since an array of strings
  counted as compressed whenever it had a codec at all.
- `SELECT *` lists what an object's `[ ... ]` or `( ... )` holds after the triple's own variables, as Jena
  does: `SELECT * { ?s :p [ :q ?x ] }` gave `?x ?s`.
- `OPTIONAL`s in one another took twice as long to plan for each: how the inner pattern uses its
  variables was found again at each level. 24 of them took 12 s, and 60 would
  not have ended; now they plan at once.
- `GRAPH ?g` made into each of a store's named graphs was one union inside the next, as deep as the store
  has graphs: past some tens of thousands the planner could run out of stack. It is a balanced one now,
  in the same order.
- The cache of the dictionaries' decoded blocks and terms kept its old entries once full and dropped each
  new one at the next insert: the CLOCK rule filled the slot it freed with the entry inserted last, which
  the hand then met first. A small query run after large ones decoded its dictionary blocks again every
  time - OKN's `prokn/alzheimers_associated_genes` 0.42 s after the registry's other examples, 0.085 s on a
  fresh endpoint. A new entry takes the freed slot, behind the hand; the query takes 0.097 s after the
  others (Java 0.14 s).
- SPARQL: where the answer is sorted after, a sequence was hashed in any scope; inside a group or a
  subquery the order of the rows can change an answer (a `GROUP_CONCAT`, a `SAMPLE`, which rows a `LIMIT`
  keeps), and now it is hashed only in the query's own scope.

### Changed
- SPARQL: a query with hundreds of `OPTIONAL`s, each with a variable of its own, is planned in a fraction of the
  time: 600 of them take 0.3 s before the first row, where they took 8.1 s. A chain of more than 32 is nested as
  a balanced tree for the evaluator's optimizer, which took the cube of their number. The rows are the same;
  the sides of a `UNION` in such a query may come in the other order, which nothing but an `ORDER BY` fixes.
- zstd is Multara's (`multara-codecs`: the encoder `mzstd`, the frames zstd 1.6 writes, and its decoder),
  not an encoder of our own and `ruzstd`, which is no longer a dependency: on 900,000 statements with
  long literals the string dictionaries come out 18% smaller (49.3 MB, were 60.4 MB), as fast to build
  on any number of threads, and an export, which decodes them, takes half the time. Stores of before
  read the same. `bits::zstd` is now Multara's behind `compress(src, level, out)`, `decompress_into`,
  `decompress_capped`, `LEVELS` and `DEFAULT_LEVEL`; `fcd::compress_fragment` takes a level and
  returns a `Result`.
- Zarr is read and written by Multara's library too (`multara-zarr`), not by code of our own, nor are
  ZIP archives: the metadata of any Zarr v3 store (its `.BG` group listed when it is not consolidated),
  a typed array with any codec Multara decodes but Blosc and LZ4 (big-endian `bytes`, `gzip`,
  `transpose`, checksums inside, shards of any depth), its strings by `vlen-utf8`. A byte array's chunks
  are still the mapped files of their keys, the bytes of their entries where they lie in the mapped
  archive, or ranges read over HTTP; a typed array's chunks are now read when its rows are, not when the
  store opens: a store of typed arrays opens 3 to 4 times as fast, others 7 to 12% faster. Stores are written in Falcon's layout and archives
  packed as the reference's Java packs them, the same files and the same archives as before, byte for
  byte; a large array built in a file is still moved in as its one chunk. RDF sources in a ZIP archive
  are found through Multara's archive reader; the public `container::zip` module, and
  `container::zarr`'s `Keys`, `DirKeys` and `read_tree`, are gone. The command line is 6.9 MB larger
  (28.7 MB stripped), most of it Multara's zstd encoder, which the dictionaries now use too.
- HDF5 is read and written by Multara's library (`multara-hdf5`, in a checkout of Multara beside this
  one), not by code of our own: every file HDF5 1.0 to 2.0 writes is read - each superblock, object
  header and group, 2-, 4- and 8-byte addresses, the six indexes of chunks, HDF5's filters, a typed
  array chunked by an old B-tree or with chunks that skip a filter - and its metadata checksums are
  checked everywhere, its allocations bounded. A dataset's bytes are still where they lie in the mapped
  file, or a range of a remote one; a typed array's chunks are still decoded one at a time. A dataset
  that was never written can no longer make a store ask for more memory than its file has bytes. Stores
  are written in Falcon's layout, so raw typed arrays are the reference's bytes as before. Rust 1.97 is
  needed, which Multara asks for (was 1.87, and 1.89 for the command line).
- The endpoint types HDF files as IANA has them, registered by The HDF Group on 2026-03-17:
  `application/vnd.hdfgroup.hdf5` (`.h5`, `.hdf5`) and `application/vnd.hdfgroup.hdf4` (`.h4`, `.hdf`), in
  place of `application/x-hdf5` and `application/x-hdf`, which never were registered; so does the
  reference, changed with it. A `beakgraph.ttl.gz` with the old types is written again when the endpoint
  starts, and a container's `ETag` now covers its files' media types, so that a listing a client kept is
  fetched anew. A program that knows stores by their media type must know the new one.
- **RDF-array is an option, off unless it is turned on**, as in the reference since 2026-12-18:
  `-rdfarray true|false` on the command line, whatever it is used for. It was always on before. Off, a
  Turtle, TriG or SPARQL collection is an `rdf:first`/`rdf:rest` list and `()` is `rdf:nil`, N-Triples and
  N-Quads refuse a sequence, SPARQL refuses the rest of SPARQL-array and says that the option would read
  it, and a build writes format v6, which builds before v7 read; `-seqindex`, `-arrays` and `-arrays-only`
  are an error. On, everything is as it was: 2,983 stores of the suites' documents are the same bytes as
  before. The sequences a store holds are read, exported and found either way.
  In the library each has its own: `BuildOptions::rdf_array`, `StoreBuilder::rdf_array`,
  `DiskStoreBuilder::rdf_array`, `BeakGraph::set_rdf_array` (for queries), `endpoint::Config::rdf_array`,
  `rdf::ReadOptions::rdf_array`. `rdf::read_file_with` (a base and `ReadOptions`) takes the place of
  `read_file_with_base` and `read_file_parallel`, and `read_bytes` takes `ReadOptions`.
  With it off, the suites' 1,281 documents whose syntax has collections are refused or stored as the
  reference does (`testdata/suites/expected-off.txt`), the 2,969 stores it builds from the suites are
  built here the same, and the W3C SPARQL suites pass one test more, 1,082 of 1,090.
- For publishing: the library's integration tests are a crate of their own, `crates/beakgraph-tests`,
  never published, so that the library's package has no `tests/` to leave out (they read the fixtures
  of `testdata/`, which no package holds); the crates' `homepage` is the project's site; the README's
  links are absolute, as crates.io shows it for both crates, its table's `|`s escaped, and it says
  `cargo install beakgraph-cli`.
- The library's API, for a first release: what the documentation shows. The modules `convert`, `dict`,
  `export`, `ingest`, `rdf`, `term`, `verify`, `void` and `writer`, and with their features `sparql`,
  `endpoint` and `interop`; at the root `BeakGraph`, its iterators, the terms, `Container`, `Error` and
  the format versions. The implementation's modules (`bits`, `index`, `io`, `order`, `par`, `store`, ...)
  and items stay public for the command line and the tests but are hidden from the documentation and are
  no part of the API. `Error`, the public enums and the option structs (`BuildOptions`, `QueryOptions`,
  the endpoint's `Config`, `DiskOptions`, `ArrayOptions`) and result structs are `#[non_exhaustive]`: an
  option struct is made from its `Default` and its fields set. `ArrayOptions` and `TimeUnit` are
  `convert`'s, `Statement` and `allow_remote_contexts` `rdf`'s. The command line takes the library at
  exactly its own version.
- SPARQL: a sequence whose left side is a group or a sort - a subquery that aggregates, one sorted and
  cut by a `LIMIT` - at the top of the query with nothing before it is run once. The planner runs that
  side to order the triples after it against its first row, which comes only with its last; its rows
  are now kept, read again by the planner's later looks and by the query as the `VALUES` of them, in
  their order, its dates compared as the query compares them. Not kept: past a million rows, with a
  blank node among them, where it runs once a row (an `OPTIONAL`, an `EXISTS`, the right of a
  sequence) or in each named graph. OKN's `sockg/avg_soc_stock_by_state` ran its subquery three times;
  it answers in 2.0 s, from 4.6 s (Java 2.8 s).
- SPARQL: a query whose first pattern is a fast path's - a `GROUP BY` answered on ids
  (`GroupOnIds`), a count by a key - is split among workers at its rows: worked out once, they are
  shared, each worker given its run's as its own fast path, and the rest of the query run over them
  in each, streamed or gathered as any split query. OKN's `scales/case-duration`, 1.26 million groups
  each run through three lookups, answers in 4.3 s from 16.1 s (Java 100 s), the same bytes.
- SPARQL: a `GROUP BY` that runs once, nothing set before it - the query's own, a subquery's -
  takes its rows from workers: the first pattern of what it groups cut into short runs, each evaluated
  by a worker with a dataset of its own, the rows cut to the keys and the variables the aggregates
  read and handed over by their ids (a blank node made from a number, no text decoded or looked up),
  then taken run after run in their order, a few runs ahead, by `spareval`'s own group on the thread
  that asked. Every aggregate sees the rows one thread gives, in their order - totals of doubles,
  `SAMPLE`, `GROUP_CONCAT`, the distinct ones - and the groups come in the order its map holds them;
  the answer is the `VALUES` of its rows. A pattern that starts with `BIND`s of constants, one row,
  is split after them, here and in a query split whole. Not split: a group in a `GRAPH`, once a row
  of what is before it, or `GroupOnIds`'s, which works in workers of its own. On OKN's sockg examples:
  `greatest_soc_increase` 15.7 s to 5.2 s (Java 25 s), `average_change_soc_stock` 15.6 s to 4.7 s
  (Java 25 s), `avg_temp_increase` 11.0 s to 5.5 s (Java 13 s), `avg_soc_stock_by_state` 2.3 s to
  0.6 s (Java 2.8 s).
- SPARQL results in JSON are written a row at a time into a buffer, the bytes `sparesults`' serializer
  writes (the tests hold the two together on every escape): the serializer wrote a string a character
  at a time, each a call through the writer. OKN's `scales/ontology-by-docket-entry`, 2.2 GB, answers in
  15 s from 30 s (Java 65 s), `scales/ontology-and-nature-of-suit`, 4.0 GB, in 24 s from 50 s (Java 101 s).
- SPARQL: a stored term's value, kept by id for the expressions that read it row after row, is shared
  where it was copied - the value and the term, each a string - at every read, and found by a fast
  hash. OKN's `sockg/location` answers in 0.15 s from 0.16 s, the PFAS facilities in 4.1 s from 4.4 s.
- Index lookups read less of the store: a graph's run of the first level, where every lookup in it
  starts, is kept by each thread for the next (two `select1` over a level with a set bit an entity of
  the store); and `select1` searches every 1,024th entry of the stored superblock counts, read once,
  before the 1,024 after it, in place of a binary search over all of them - tens of megabytes on a
  large level, twenty reads far apart. OKN's `sockg/soc_stock` and `sock_stock_for_treatmnent_id`
  answer in 0.39 s from 0.51 s (Java 0.41 s), the PFAS facilities in 4.4 s from 6.6 s.
- SPARQL: a `MINUS` and the pattern after it (the reference's `MinusJoin`) whose left side has no row -
  found so by running that side, at the top of the query, for up to a second - are not built: the left
  side alone is run, and the answer is as empty as it was.
- SPARQL: joins run as the reference runs them. What Jena runs once a row of what is before it - a
  pattern after another, an `OPTIONAL`, and (the reference's `MinusJoin`) a pattern after a `MINUS` -
  is a `LATERAL` join here, each row's values set in the right side, decided by Jena's own join
  classifiers; spareval hashed most of them, the right side evaluated on its own. On the OKN registry's
  examples, `samples_longchain_biota` answers in 3.3 s (Java 6.0 s), `case-duration` in 19.6 s (Java
  100 s); both reached the 300 s time limit before.
- SPARQL: in a store with VoID statistics, a pattern run once a row of what is before it is ordered
  against that first row's values, as the reference orders it - found by running what is before it as
  far as its first row. Four of OKN's examples that reached the time limit now answer, as Java answers.
- SPARQL: triple patterns that only a `FILTER` stood between are one pattern, as in Jena's algebra, and
  a filter is placed as Jena's `TransformFilterPlacement` places it - through `BIND`s, sequences, the
  sides of a join, an `OPTIONAL`'s left, a `UNION`'s branches, a subquery - not only into a pattern of
  triples just under it.
- SPARQL: where the answer is sorted - a top `ORDER BY`, which is sorted as Jena sorts after the query is
  evaluated, every tie broken by the other variables, so that its order is the same whatever the order
  of the rows - a sequence at the top of the query is cut before its first `UNION`, subquery or group and
  hashed when that is cheaper: what is before it has 100,000 rows or more (counted for up to a second)
  and the rest, run on its own, gets through its rows within 2 s. Jena runs the rest once a row: OKN's
  `prokn/lincs_kinase_perturbations` ran its `UNION` and what follows once each of 583,124 rows, 112 s;
  it answers in 47 s (Java 142 s), the same rows in the same order.
- SPARQL: with duplicates removed from the answer - `DISTINCT` at the top, or before its sort - a triple
  whose variable the query neither selects nor reads anywhere else matters only by whether it has a
  match: it is looked up as an existence check, as soon as its other variables are set, not as a row a
  match. The answer, and its order, are the same. OKN's `scales/jail-population` read every register
  entry of each case only to keep the case, 4.1 million rows for 311,197; it answers in 3.9 s, from 16 s
  (Java 6.6 s).
- SPARQL: a join Jena hashes stays a hash join. spareval's planner could make it a loop over the side
  it estimated smaller, running the other side once a row in an order planned for running it once.
- SPARQL: whether a join runs once a row or is hashed is decided as Jena decides it, on the joins as
  written, before any filter is placed into them. A filter placed into a hashed join's side - into a
  subquery, past its projection, over its group's `BIND`s - made the join look like one Jena runs once a
  row: OKN's `sockg/greatest_soc_increase` ran a grouped subquery once for each of 18 rows. It and
  `sockg/average_change_soc_stock` answer in 21 s, from 84 s (Java 25 s).
- A read of several graphs - the union graph, a `FROM` list - looks only in the graphs that hold its
  predicate, and its object when that is set, as the reference's `HDF5Reader.graphsWithPredicate` and
  `graphsWithPredicateObject` look: each found once by a binary search a graph and kept while the store
  is open. It made an index lookup in every graph once a row. On OKN's 49 graphs, the union graph's
  `sawgraph-spatial-hydrology-01` answers in 5.0 s, from 62.5 s (Java 11.4 s),
  `sawgraph-hydrology-spatial_03` in 2.6 s, from 38.3 s (Java 9.3 s), and
  `sawgraph-samples-near-PFAS-facilities`, past the 300 s limit before, in 77 s (Java 47 s).
- SPARQL: `MIN` and `MAX` of dates, or of dates and times, are taken on ids in workers where Jena's
  order of them is total - all with a timezone, or all without - as the reference's `GroupOnIds` takes
  them; they were left to the evaluator. Times, durations, the `g` types, and dates with a timezone and
  without mixed still are. OKN's `scales/booking-to-hearing`, the earliest hearing of 365,026 cases and
  parties, answers in 20.4 s, from 261 s (Java 20.2 s).
- SPARQL: a stored term an expression reads is decoded and parsed once a query, kept by its id, and a
  date, time or duration compared as Jena compares it is read as Jena reads it once, when it is given to
  the expression; a comparison finds its operands by the terms `spareval` hands it, not by parsing them
  again. OKN's `scales/jail-population`, two date filters over rows by the million, answers in 16 s, from
  29 s (Java 6.6 s).
- SPARQL: a triple pattern whose variables are all set by its turn - a check, which binds nothing - is
  looked up as soon as they are set, before the lookups ordered ahead of it that it need not wait for. The
  rows that pass, and their order, are the same. The reference orders a pattern against its first row, and
  a value of that row can make a lookup that fans out look free: OKN's PFAS facilities example looked up the
  facilities in each S2 cell, 7.2 million, before checking a state set before them. It answers in 46 s,
  from 77 s (Java 47 s).
- SPARQL: a filter `?v = <a> || ?v = <b>` (or `?v IN (<a>, <b>)`) over a pattern runs the pattern once
  for each term, the variable set to it, as Jena's `TransformFilterDisjunction` does, and its rows come
  in the terms' order, as Jena's do. It was a filter over every row of the pattern: OKN's
  `list_diseases` read 14 million `rdf:type` rows for two classes.
- SPARQL: a group counted on ids is joined on its keys. They were a function's values to spareval's
  planner, which may be unbound, so a hash join with it had no key: every row met every row.
- `-query` takes `-timeout`, and `-explain` with it prints the plan as far as the query got.
- SPARQL: a query that calls another endpoint (`SERVICE <iri>`, not `SILENT`) is refused before it is
  evaluated. None is called from here, and the evaluator came to the `SERVICE` only once the rest was
  evaluated: one of the OKN registry's examples ran the 300 s time limit out before it was refused.
- The endpoint writes an answer through a buffer: its writers write a token at a time, and each write to
  the response checked what was held back and kept. OKN's `scales/ontology-by-docket-entry`, 2.2 GB of
  JSON, is sent in 33 s, from 46 s (29 s written to a file), the same bytes.
- The endpoint keeps an answer under the query whatever its comments, spacing, keywords' case and
  variables' `?` or `$`, as the reference keeps it under the query as parsed; it was the text as sent,
  so a query asked again with another comment ran again.
- SPARQL: a prefixed name whose local part holds dots apart (`kwgr:administrativeRegion.USA.13`) is read
  as the grammar reads it. spargebra takes one run of dots in a local part and refused the second, so
  14 of the OKN registry's 114 example queries were refused (`COMPARISON.md`); they are read now, their
  dots escaped before spargebra parses them.
- SPARQL: a call of a function the reference's Jena does not have either (GraphDB's `ofn:asDays`, in
  three of those 14) is an error in its expression, as Jena makes it - a variable it binds left unbound,
  a filter on it false - where spareval refused the whole query. A function Jena has and this does not
  is still refused.
- The endpoint's query page at `/sparql/` is the reference's: YASGUI (`@zazuko/yasgui` 4.3.2 with
  BeakGraph's edits for sequences and SPARQL-array syntax), its page and logo, served byte for byte
  as the reference serves them, with the bundle's licences (`assets/sparql/THIRD-PARTY-NOTICES.md`).
  It was a form of our own.
- SPARQL: a pattern's triples are joined in the reference's order. In a store without VoID
  statistics, its default build, the reference orders by Jena's fixed weights, not by its counts;
  so does this now. With statistics, the figures are read graph by graph as the reference reads
  them, its sample and its margin of 1e-9. Either way the pattern is first what Jena's optimizer
  makes of it - joined patterns merged, cut where a filter is placed, an equated term put in place
  of its variable, what a row before it binds set - and a `MINUS` followed by a pattern is joined as
  the reference's `MinusJoin` joins it. Solutions come in the reference's order, and graphs built
  from them - a `CONSTRUCT`'s, framed JSON-LD - are written in its order.
- The HDF5 writer lays its object headers out in Falcon's order (a group's subgroups, then its
  datasets, then the group), ends the file where the last header ends, and writes string attributes
  as Falcon does (null-padded, ASCII when they are).
- The disk engine spills each run at half its budget: a run filling and a run being written hold
  the budget together, as the reference's sorter does. Its peak memory on 1,000,000 quads, 608 to
  338 MB, as fast.
- A source tree's walk passes over a directory it cannot read, or one that links back to its
  ancestor, and counts it, where it stopped, or looped.
- SPARQL: the cache of terms decoded last keeps a term once it is asked for again; a full scan, 146
  to 137 ms.
- SPARQL: an `ORDER BY` under a `LIMIT` (and `OFFSET`) of less than 1000 keeps the top N as Jena does,
  in Java's priority queue, and its `REDUCED` is `DISTINCT`, as Jena's. Where Jena's comparator is no
  order (times in several time zones), answers are now the reference's where the full sort's were
  not; the top 3 of 400,000 rows takes 1.4 s, from 2.2 s.
- `beakgraph-cli` needs Rust 1.89, as the library's `https` does (graviola's minimum); the library
  without it still needs 1.87.
- JSON-LD: a property with many values no longer costs the square of their number (30,000 values:
  43 s to 1 s), and each name of a document is made a term once.
- `unsafe` is denied in the library outside its two memory mappings, and forbidden in the command
  line and `xtask`. The read path's region of a store and the HDF5 reader's arena of remote reads
  are safe code now.

## 2026-12-13

- Compress the dictionaries with a zstd encoder of our own: stores the reference's size (25.6 MB
  where ruzstd made 29.5 MB on 1,000,000 quads), and no allocator of our own needed.
- The disk engine merges its sections at once and sorts in the background: 5.4 M triples in 14 s,
  from 36 s. A document's blank node labels spill to a file past the memory budget.
- Terms hold their text as `Arc<str>`: faster scans and builds.
- `-spatial` writes the viewer's pyramid and grid tiles.
- Build on every processor (`-cores`) or on disk with bounded memory (`-method 1/4/5`), the same
  store either way; the spatial index's Hilbert cells and `geof:sfIntersects`; caches on the read
  path; stores and JSON-LD contexts over `https:`.
- SPARQL answered as Jena answers it; the endpoint's Turtle and RDF/XML as Jena's writers write
  them; `cargo ci`, the offline CI.

## 2026-12-12

- Stores read over HTTP by range requests; `-export JSON-LD`; composite literals.
- The VoID statistics (`-void`, `-voidsketch`); the endpoint, for one store or a directory as Linked
  Web Storage.
- RDF-array sequences located on their ids, `-seqindex`, SPARQL-array.
- SPARQL 1.1 and 1.2, planned as the reference plans, held to the W3C suites and to the reference's
  answers.
- `-export TTL` and `-export TRIG` as the reference writes them.

## 2026-12-11

- Read and write the reference's stores: HDF5, Zarr v3 and Zarr in a ZIP archive; every syntax the
  reference reads; N-Triples and N-Quads export; `-verify`.
