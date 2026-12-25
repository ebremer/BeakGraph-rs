# BeakGraph-rs - TODO

A pure-Rust implementation of [BeakGraph](https://github.com/ebremer/BeakGraph): read-only, indexed RDF
datasets, HDT-style succinct structures (sorted dictionaries, bitmap-plus-sequence quad indexes) kept
in an HDF5 file or, the same store, in a Zarr v3 hierarchy (a directory, or one ZIP archive).

The goal is **file compatibility in both directions**: every store the Java reference writes is read
here, and every store written here is read by the Java reference, answers the same queries, and passes
its `-verify -deep`.

- Written: 2026-12-11
- Status (2026-12-14): Phases 1-4 and 6 done; the containers, the reader, the term order. Phase 8, the
  in-memory writer, done, on every processor (the same bytes on any number of threads), and Phase 12,
  the engine that sorts on disk with bounded memory (`-method 1/4/5`), which writes the same store byte
  for byte. Phase 7, the sources, done: Turtle, TriG, N-Triples, N-Quads, RDF/XML and
  JSON-LD, plain, gzipped or zipped, Turtle, TriG and RDF/XML read as streams, JSON-LD's remote
  contexts with `-jsonLdRemote`. Milestones **M1**
  ("we read theirs") and **M2** ("they read ours") hold on the fixtures, on 3,628 documents of the W3C
  and rdf-array suites, on 489 probes, and on a store of 1,000,000 quads. Export writes NT, NQ, TTL and
  TRIG as the reference does, byte for byte (Phase 5; JSON-LD is open). Phase 13, querying, has begun:
  patterns of terms, counts off the index, a base for relative IRIs, `oxrdf` terms, and SPARQL 1.1 and
  1.2 through `spareval` on ids, over the reference's dataset (default graph, union graph, `FROM`,
  `FROM NAMED`, Jena's `DESCRIBE`), `-query` on the command line: 121 queries checked against the
  reference's endpoint. The store plans as the reference does: counts, groups and `DISTINCT` read
  off the index, numeric range filters read as ranges of ids, each pattern's triples joined by index
  lookups in the order its counts favour. The W3C SPARQL 1.0, 1.1 and 1.2 query suites run over
  stores built here, 1,079 of 1,090 tests passing, and the reference endpoint answers 595 of their 602
  queries as we do, every other one explained (`testdata/sparql-suites/expected.txt`): spareval's
  semantics are brought to SPARQL's where they differ (`GRAPH` scoping, zero-length paths, `BNODE`,
  `GROUP_CONCAT`, seven parser verdicts), and stored terms kept where Jena keeps them (`MIN`, `MAX`,
  `SAMPLE`, `SUM` of one value, `OBJECT()`, unary `+`, casts). RDF-array
  sequences are located on their elements' ids, `-seqindex` writes their element index, and SPARQL-array
  (sequence patterns with gaps and slots, `UNNEST`, the sequence functions, sequences in every results
  format) passes the rdf-array contrib suite's 197 SPARQL tests. Builds write the VoID statistics
  (`-void`, `-voidsketch`) as the reference writes them, sketch estimates included, and `-endpoint`
  serves a store, or a directory as Linked Web Storage, answering as the reference's endpoint does -
  the same entity tags for the same files - while the reference reads stores over HTTP from it, and
  this reader stores over HTTP from it and from the reference's endpoint, in place by range requests
  (`https:` too, by rustls on a pure-Rust provider). `-export JSON-LD` writes the reference's bytes: 2,789 of the suites'
  stores and every fixture the same, the same 180 refused. A composite literal is refused as the
  reference refuses it (ill-formed, a blank node or a relative IRI inside), a base direction is matched
  as part of its term, and 2,914 stores built from the suites' documents are the reference's, dataset for
  dataset. The endpoint's `CONSTRUCT` and `DESCRIBE` answers come in the reference's order, and its
  JSON-LD, Turtle and RDF/XML, byte for byte, as are the directory's Turtle and its metadata file.
  `ORDER BY` (Jena's comparisons of dates, times and durations, its sort, subqueries ordered), `MIN`,
  `MAX`, decimal arithmetic, casts and `STR` answer as Jena's do. A remote read that fails is an error,
  not a panic, at every level, ids included. Every reader that takes bytes is fuzzed. The read path is
  benchmarked against the reference's JMH benchmarks on the same file, and keeps the reference's caches.
  Native arrays (`-arrays`) and format v8 (`-arrays-only`) are written as the reference writes them,
  and it reads ours; SPARQL matches the sequences a v8 store holds only in its arrays by term, as it
  does. The jar at hand proved to be the v7 reference (v7 and v8), not the v6 build it was taken for:
  the fixtures and answers once recorded with the v6 build were checked against it again.
  `-spatial` writes the Hilbert cell index as the reference writes it, cell for cell, and its viewer
  pyramid and grid tiles, `-features` its shape features, and `geof:sfIntersects` answers as the
  reference's, seeded from the index. The checks run offline, on this machine (`cargo ci`), libhdf5
  and zarr-python reading our stores among them. `docs/COMPATIBILITY.md` is the matrix of what is read
  and written, and how each is tested.
- Measured on 1,000,000 quads (139 MB of N-Quads, one machine, one run - an indication, not a
  benchmark): convert 6.7 s on one thread (reference `-method 0`: 37 s; `-method 3 -cores 8`: 9.0 s),
  1.8-2.1 s on 24 threads since (2026-12-13), 3.3 s with `-method 1`;
  `-verify -deep` 5.8 s (reference: 5.8 s); `-export NQ` 5.7 s (reference: 6.2 s), the same bytes.
- Measured on 1,000,000 quads in 14 graphs (`make_gen.py` scaled up; one machine, one run, process
  start and store opening included here, HTTP there): `SELECT * WHERE { ?s ?p ?o }`, 214,368 rows as
  CSV, 0.9 s (reference endpoint: 3.6 s); `COUNT(*)` over every graph 0.01 s, off the index
  (reference: 0.01 s; 0.12 s by a scan before the fast paths); answers the same for ten queries.
- Measured on 5,375,008 triples of a social graph (a million people, types, names, ages, cities,
  links piling onto a few people; one machine, best of two runs, process start included), planned
  against `-plain`: `COUNT(*)`, `DISTINCT ?p`, `GROUP BY ?p`, `COUNT(DISTINCT ?s)` 0.01 s (0.54-0.77 s);
  `FILTER(?age > 97)` 0.02 s (0.32 s); `?p ex:knows ex:p0 . ?p a ex:Admin` 0.01 s (0.13 s); no query
  slower. A lookup by subject in a graph of a million subjects took 16 µs, a word-by-word walk of the
  bitmap to the end of the graph's run; with the rank directory past 16 words, 0.29 µs.
- Measured on 1,200,000 statements about 200,000 nodes, the same data in two syntaxes (one machine, one
  run): from JSON-LD 16 s (reference: 18 s), the reference's store blank node for blank node; from
  RDF/XML 5.8 s (the reference, on Java 25, refuses the document: it has 200,000 entity references).
- Format authority: `SPECIFICATIONS.md` of BeakGraph 0.20.0 (format v7; v8 optional), referred to below
  as **SPEC §n**. Where this plan and the spec disagree, the spec wins and this file is wrong.
- Reference implementation (the oracle): BeakGraph 0.20.0 on Falcon 0.3.0,
  `java -jar BeakGraph-0.20.0.jar`.

Legend: `[ ]` open, `[x]` done and verified by a test in this repository, `[~]` partly done (the line
says what is missing). **Gate** lines are what must hold before a phase counts as done; they are
checkboxes too.

---

## Ground rules

1. **Pure Rust.** No C or C++ library and no `-sys` crate that wraps one: no libhdf5, no libzstd, no
   zlib. Operating-system calls through `std` and `memmap2` are fine. Every dependency is checked
   against this rule when it is added (`cargo tree` shows no `cc`/`cmake` build of a native library).
2. **The format is not ours to change.** Dataset names, attribute names and types, byte order, the
   term order (SPEC §6) and the ingest normalization (SPEC §9) are reproduced exactly. A feature the
   format does not have is not added to stores written here.
3. **Verified against the reference, not against ourselves.** A round trip through our own reader
   proves little. Each phase has fixtures built by the Java reference (checked in under `testdata/`)
   and, where it writes, an opt-in test that runs the reference jar over our output
   (`BEAKGRAPH_REF_JAR=<path to BeakGraph-0.20.0.jar>`, needs Java 25).
4. **Readers are defensive, writers are strict.** A reader takes anything the spec says a reader MUST
   accept (any power-of-two block size, any regular Zarr chunking, attributes of any integer width,
   v3-v8 stores) and names the dataset and the rule in every error. A writer emits exactly what the
   reference writers emit.
5. **MIT** for everything in this repository; dependencies MIT, Apache-2.0 or BSD.

## Decisions

Defaults taken so that work can start. Each can be revisited; the phase that depends on it is named.

| # | Decision | Affects |
|---|---|---|
| D1 | **Workspace of two crates**: `beakgraph` (the library) and `beakgraph-cli` (the `beakgraph` binary, same options as the Java CLI). Heavy dependencies (RDF parsers, SPARQL, HTTP) sit behind cargo features of the library so the core stays small. | Phase 0 |
| D2 | **Our own HDF5 and Zarr code**, for the narrow profiles of SPEC §3 and §3a, as modules with no knowledge of RDF (`container::hdf5`, `container::zarr`). No third-party HDF5 crate: the pure-Rust ones are read-only or incomplete, and the profile is small. They can be split into crates of their own later. Superseded: HDF5 by D12, Zarr by D13. | Phases 2, 3 |
| D3 | **HDF5 as Falcon writes it**: superblock v3, version-2 object headers, link messages in the header (compact groups). The reader also takes what older stores hold (jHDF and libhdf5 output: superblock v0-v3, version-1 object headers, symbol-table groups, dense groups in a fractal heap). | Phase 2 |
| D4 | **Our own term model** (`Term`: IRI, blank node, literal, triple term, sequence with slots), converted to and from `oxrdf` at the parser and SPARQL boundaries. `oxrdf` has no sequences. | Phase 6 |
| D5 | **Parsers of our own**, each the reference's parser followed function by function. N-Triples and N-Quads take RDF 1.2 triple terms and rdf-array sequences (what the reference's exports write). Turtle and TriG need their own: with rdf-array on, the reference reads a collection `( 1 2 3 )` as ONE sequence term, not as an `rdf:first`/`rdf:rest` ladder, and no parser crate does (`oxttl` cannot be made to). RDF/XML and JSON-LD were to be `oxrdfxml` and `oxjsonld`; they are our own too - an XML reader, `java.net.URI` and Titanium's JSON-LD algorithms included - because a store is the reference's only if the statements leave the parser in the reference's order (blank nodes are numbered in it), and because Jena's RDF/XML parser and Titanium are not their specifications in a dozen small ways each. Where the reference behaves differently from a specification (language-tag case, what an IRI is, a number in an `rdf:JSON` literal), our layer reproduces the reference. | Phase 7, 10 |
| D6 | **zstd through Multara** (`multara-codecs`: `mzstd` encodes, `blosc-decode` decodes; pure Rust), at the level a build asks for (`-zstd-level`, 1-22, zstd's default 3). Before 2026-12-21 `ruzstd` decoded, and a compressor of our own encoded (`bits/zstd.rs`, from 2026-12-13: ruzstd's encoder has only its fastest level); Multara's makes dictionaries 18% smaller and decodes them twice as fast. Frames differ from the reference's bytes, which SPEC §5.4 allows. | Phase 1 |
| D7 | **Two writer engines, six method numbers.** An in-memory engine (parallel) and an external-memory engine (spill and merge). `-method 0/2/3` select the first, `1/4/5` the second, so scripts written for the Java CLI keep working. | Phases 8, 12 |
| D8 | **Dataset-level byte parity** is the bar for a writer: for a source without blank nodes and without fragments of 64 bytes or more, every dataset and attribute equals the reference's, and the Zarr tree is the same file for file. HDF5 *file* bytes are not compared (metadata layout is the library's own). | Phase 8 |
| D9 | **SPARQL through `spargebra` + `spareval`**, evaluating on ids over our indexes. BeakGraph's own fast paths (range pushdown, spatial seeding, grouping on ids) are added on top, measured. | Phase 13 |
| D10 | **Rust 1.97 at least** (was 1.85, then 1.87): every stable `oxrdf` 0.3 and `spareval` 0.2, which D9 builds on, asks for 1.87; Multara's HDF5 (D12) for 1.97. | Phase 13 |
| D12 | **HDF5 through Multara's library** (`multara-hdf5`, ADR 0046 there), in place of a reader and a writer of our own: every file HDF5 1.0 to 2.0 writes is read (each superblock, object header and group, the six indexes of chunks, HDF5's filters), the bytes of a dataset where they lie in the mapped file or a remote one, a typed array's chunks decoded one at a time; stores are written in Falcon's layout (`FileLayout::Falcon`), so that raw arrays stay the reference's bytes. A path dependency on the Multara checkout beside this one until it is published. | Phase 2 |
| D13 | **Zarr through Multara's library** (`multara-zarr`, ADR 0047 there), in place of a reader, a writer and a ZIP layer of our own: the metadata of every node, consolidated or listed (`.BG` only), every codec but Blosc and LZ4 in a typed array, strings by `vlen-utf8`; a byte array's chunks still where they lie in mapped files, in the mapped archive (`ZipStore::entry`) or over HTTP; typed arrays read a chunk of rows at a time when they are used. Stores are written in Falcon's layout (`Layout::Falcon`) and archives packed as the reference's Java packs them (`ZipLayout::Java`), so the Zarr tree and the archive stay the reference's bytes; a large array's file is still moved in as its chunk. Multara's zstd writes and reads the shards, as it does the dictionaries' fragments (D6). RDF sources in a ZIP archive are found through `ZipStore` too. | Phase 3 |
| D11 | **BeakGraph plans before spareval does**: fast paths, range narrowing and the join order are rewrites of the query and of what the dataset answers, not a planner of our own. spareval runs with SEP-0006 (`LATERAL`), which is what lets it join by index lookups, and gets each pattern of several triples as a `LATERAL` chain in the order chosen, and each join Jena runs once a row of its left side as a `LATERAL` too. `QueryOptions::plain` (`-plain`) turns the three off, for comparison: the same answers, which `tests/sparql_plans.rs` checks. | Phase 13 |

---

## Phase 0 - Project scaffold

- [x] Cargo workspace, `beakgraph` and `beakgraph-cli` crates, edition 2024
- [x] `LICENSE` (MIT), `README.md`, `.gitignore`, this file
- [x] `testdata/` with stores built by the reference from one fixture (SPEC Appendix A): `.h5`, `.zarr`,
      `.zarr.zip`, and the reference's N-Quads export of it
- [x] `git init`, first commit
- [x] CI, offline and on this machine, not hosted: `cargo ci` (`xtask/`, the standard library alone)
      runs `cargo fmt --check`, `cargo clippy -D warnings` for every target with each feature set of the
      library on its own and then the workspace, rustdoc with `-D warnings`, the tests, and `cargo deny`;
      every step runs, a summary ends it, it fails if one did. Cargo runs `--locked --offline`;
      `--fetch` (the network) fetches the locked crates and the advisory database first. A step can be
      named alone (`cargo ci clippy`). Also checked: no CR in a tracked file outside `testdata/`
- [x] The opt-in parity tests: `cargo ci --ref <jar>` (or `BEAKGRAPH_REF_JAR` set), with Java 25 on the path
- [ ] Linux and macOS: `cargo ci --linux` runs the same steps in WSL's Linux (`target/linux`), once Rust
      is installed there and the crates fetched there once - not yet tried; macOS has no way here
- [x] `cargo deny` (`deny.toml`): licenses (MIT, Apache-2.0, Zlib, Unicode-3.0), crates.io alone, and
      no native code - `cc`, `cmake`, `bindgen`, `pkg-config`, `vcpkg` and the usual `-sys` crates
      banned, and a build script allowed only to the twelve crates whose scripts were read (each asks
      `rustc` its version or the target, none compiles anything). The advisories are checked against the
      local copy of their database, left out with a warning when it is older than 90 days

## Phase 1 - Primitive encodings (SPEC §5)

- [x] `MinBits`, byte-rounded widths (SPEC §2)
- [x] Bit-packed sequence reader: widths 1-57 and 64, MSB-first, the unaligned 64-bit read, signed
      values at widths 32 and 64 (§5.1)
- [x] Bit-packed sequence writer, final byte zero-padded (§5.1)
- [x] Block-structured sequence reader: directory of 9-byte entries, width 0, width 64, the 8-byte
      tail; any power-of-two `blockEntries` (§5.1a)
- [x] Block-structured sequence writer: block size from `numEntries` alone (1024, x4, at most 2^22
      blocks), base = smallest entry, widths 58-63 become 64 (§5.1a)
- [x] Searches over a block-structured run: `binary_search`, `lower_bound`, `upper_bound`, narrowed by
      the bases of whole blocks (§5.1a, informative)
- [x] VByte, HDT convention (§5.2)
- [x] Raw big-endian value sequences: int64, binary32, binary64 (§5.3)
      (read in the dictionary reader, written by the writer of Phase 8: `writer_parity.rs` on
      `testdata/rich` and `testdata/stress`, whose floats and doubles are stored by value)
- [x] Compressed fragment: 4-byte length + zstd frame, with a bound on the declared length (§5.4)
- [x] FCD reader: blocks of 16, UTF-16 prefix lengths, per-entry `compressed` bits, a block cache
      (§5.5)
- [x] FCD writer: longest common prefix by code point, compression at 64 bytes and above (§5.5)
- [x] Bitmap `select1` / `next_set` with the `SB`/`BB` directory, and the linear fallback for v1-v2
      stores (§8.4)
- [x] Rank/select directory writer: seeds, 512/64 crossings, widths (§8.4)
- [x] **Gate:** unit tests for every item, including the spec's worked bytes (§5.2, §5.5.6, Appendix A.3)
- [x] **Gate:** property tests: write then read returns the input, for random widths and lengths

## Phase 2 - Container: HDF5 (SPEC §3)

Reader:

- [x] Superblock v0, v1, v2, v3; base address; the 8-byte offset and length sizes only (others refused)
- [x] Object headers: version 1 (with continuation blocks) and version 2 (`OHDR`/`OCHK`, checksums
      verified)
      (read from libhdf5's own files since 2026-12-13: `testdata/libhdf5`, made by h5py from the
      reference's stores in libhdf5's oldest layout - superblock 0, object headers 1 - and its newest -
      superblock 3, object headers 2; `tests/libhdf5.rs`)
- [x] Messages: dataspace (v1, v2), datatype (fixed-point, floating-point, string, enum,
      variable-length), fill value, data layout (v3 contiguous; compact and chunked recognised and
      refused by the profile rule), attribute (v1, v2, v3), link, link info, group info, symbol table,
      header continuation, filter pipeline (for `/.BG/arrays`)
      (the byte profile refuses chunked and filtered datasets; the typed arrays of `/.BG/arrays` read
      them: layout v4 with a single-chunk or fixed-array index, filter pipelines v1 and v2 of shuffle
      and deflate)
- [x] Groups: link messages (compact); symbol tables (B-tree v1, local heap, `SNOD`); dense storage
      (fractal heap direct and indirect blocks, B-tree v2 name index)
      (link messages and dense storage on the reference's files and libhdf5's newest layout; symbol
      tables on libhdf5's oldest (`tests/libhdf5.rs`); what our writer writes, libhdf5 reads
      (`cargo ci readers`))
- [x] Attributes as integers of any width, and strings (fixed and variable-length through the global
      heap)
      (`testdata/libhdf5/*-odd.h5`: every integer attribute in the narrowest type, big-endian or
      unsigned, and a fixed and a variable-length string, read back by `tests/libhdf5.rs`)
- [x] A contiguous dataset as a byte range of the file: memory-mapped locally (`memmap2`), or read by
      ranges through a `RangeRead` trait
      (memory-mapped, or read in place over HTTP by range requests: Phase 15, `remote.rs`)
- [x] Errors that name the object and the profile rule (SPEC §3, items 1-4)

Writer:

- [x] Streaming writer: dataset bytes first as they are given, metadata at the end, superblock patched
      last; written beside the destination and moved into place (the reference's atomic publish)
      (an array given whole, or, from the engine that sorts on disk, from the file of the workspace it
      was encoded into, copied in a piece at a time - `ByteSink`, `array_file`)
- [x] Version-2 object headers with Jenkins lookup3 checksums; groups with link info, group info and
      link messages
- [x] Datasets: 1-D int8, contiguous, with the fill-value and layout messages the reference writes
- [x] Scalar attributes: int32, int64, fixed-length string
- [x] **Gate:** our reader reads the reference's `.h5` fixtures: every group, dataset length and
      attribute equals the reference's Zarr copy of the same store
- [x] **Gate:** the reference reads a file our writer wrote (`-verify -deep` over a store copied
      dataset by dataset from a fixture)
- [x] **Gate:** h5py / libhdf5 opens our files (opt-in Python test), so they are valid HDF5 and not
      only Falcon-readable
      (`cargo ci readers`, `xtask/readers.py`, skipped where Python has not h5py and zarr: our stores of
      `appendix_a`, `rich`, `gen` and `stress` read by h5py 3.16 / HDF5 2.0.0, and the first three as
      Zarr by zarr-python 3.2, every object and every byte; objects, types, shapes, chunks, filters,
      attributes and bytes equal the reference's stores', but the zstd frames of a string buffer and
      their offsets)
- [ ] Reads of stores written by BeakGraph <= 0.18.0 (jHDF and libhdf5 output), from fixtures

## Phase 3 - Container: Zarr v3 (SPEC §3a)

- [x] `zarr.json` for groups and arrays, read and written with the reference's key order and spelling
      (so that a tree written here equals the reference's, byte for byte)
- [x] Directory store reader: one chunk memory-mapped; several chunks read as one array; a missing
      chunk reads as zeros; the padding of the last chunk is not data; `int8` accepted
- [x] Refusals by rule: other shapes, element types, codecs, a non-zero fill value with a missing chunk
- [x] Consolidated metadata: read when present, written as the reference writes it
- [x] Directory store writer: one chunk up to 2^30 bytes, else the fewest equal chunks; a zero-length
      array has no chunk; built beside the destination and moved into place
- [x] ZIP archive reader: stored entries only, Zip64, chunks mapped where they lie; a compressed entry
      refused by rule; container detected by content (`PK\x03\x04`), not by name
      (Zip64 past 4 GiB: `cargo ci zip64`, opt-in for the 4.5 GiB it writes to the temporary drive.
      No store reaches 4 GiB short of some hundreds of millions of quads - its string buffers are
      compressed - so the reference's `rich` is packed behind an entry of 4.5 GiB that no node
      names: each of its keys lies past 4 GiB and is read there, as keys and as a store, `-verify
      -deep` passing; Python's `zipfile` reads the archive too, every entry's CRC checked)
- [x] ZIP archive writer: root `zarr.json` first, then keys in order, method 0, the 1980 timestamp,
      Zip64 when needed: the same store is the same archive
- [x] Container abstraction above both: `StoreGroup`, `StoreArray`, attributes; nothing above it knows
      which container it has
- [x] **Gate:** the reference's `.zarr` and `.zarr.zip` fixtures read identically to its `.h5`
- [x] **Gate:** a store copied HDF5 -> Zarr -> ZIP -> HDF5 here is unchanged, and the Zarr tree and the
      archive equal the reference's byte for byte
- [x] **Gate:** zarr-python opens our directory and ZIP stores (opt-in Python test)
      (`cargo ci readers`: zarr-python 3.2 reads our Zarr stores of `appendix_a`, `rich` and `gen` as
      it reads the reference's - every array, attribute and byte but the zstd frames)

## Phase 4 - Reading a store: dictionary and indexes (SPEC §4, §7, §8)

- [x] Open: `.BG`, `formatVersion` (absent = 1; newer than supported refused), `numQuads`, the empty
      store (§4.1, §7.9)
- [x] Section reader: `datatypes`, `offsets`, `typedLiterals`, `langTags`, `langDirs`, and the value
      stores `iri`, `strings`, `integers`, `longs`, `floats`, `doubles`, `typedLiteralsDictionary`,
      `langs`; absent datasets mean "not used" (§7.2)
- [x] `extract(id) -> Term` for every routing-table row: blank node labels `b%020d`, relative IRIs
      verbatim, canonical lexical forms of the value-typed rows (§7.7)
- [x] `Float.toString` / `Double.toString` as Java prints them, tested against values printed by a JVM
- [x] Object id space: entities then literals (§7.1)
- [x] Role lists `graphs`, `subjects`, `objects`: block-structured (v6+) and single-width (v3-v5) (§7.8)
      (`testdata/v3-v5`: the reference's stores with every id sequence written again single-width, at
      a v5 writer's widths, and stamped 3, 4 and 5 as their features allow - v6 changed only that
      encoding. The reference verifies them and exports each as it exports the store it was made
      from, byte for byte; here the same, and the role lists entry for entry: `tests/older_versions.rs`)
- [x] Index reader: `S<c>`, `B<c>`, `SB<c>`, `BB<c>` for `GSPO` and `GPOS`, both sequence forms,
      padding rows skipped (§8)
- [x] Traversal on ids for every access path of SPEC §8.5: (G,S,P,?), (G,S,?,?), (G,?,P,O), (G,?,P,?),
      (G,?,?,O) by one probe per predicate, (G,?,?,?), and each with every position bound
- [x] Graph variable: fan out over `graphs`; union graph with duplicates removed
      (`BeakGraph::named_graph_ids`, `union_quad_ids`: the triples of several graphs, each once, as
      the reference's `readUnion`; `quads_matching` on `urn:x-arq:UnionGraph` gives them in quads of
      that name, as its `find` does)
- [x] Triple terms (v5): `tripleTerms`, recursive extract, the band's range test (§7.6a)
- [x] Sequences (v7): `sequenceStarts`, `sequenceElements`, slots, recursive extract (§7.6b)
- [x] **Gate:** N-Quads written from our reader equal the reference's `-export NQ` of the same store,
      line for line after sorting, for every fixture and for all three containers
- [x] **Gate:** every pattern shape over a fixture returns what a scan filtered in memory returns

## Phase 5 - Export and verify (CLI, read side)

- [x] `beakgraph -src <store|dir> -export NT|NQ|TTL|TRIG` with the reference's rules: quad upgrade,
      metadata graphs left out, relative IRIs need `-base` for NT/NQ, atomic write, `-compress` (gzip)
      (TTL and TRIG: `export/turtle.rs`, Jena's streaming "blocks" writer followed function by function -
      its column arithmetic in UTF-16 code units, `a` for `rdf:type`, bare numbers and booleans by its own
      tests, `_:b<n>` labels in the order written, the default graph as a block named
      `<urn:x-arq:DefaultGraph>`. Byte for byte the reference's on `testdata/export/` and on `gen`
      (`tests/turtle_export.rs`); and, as a one-off sweep on 2026-12-12, on all 3,262 stores the reference's
      main line builds from the suites and probes, as TTL, as TRIG and as TTL with `-base`)
- [x] `beakgraph -verify <store|dir>`: the structural pass (both indexes, equal row counts, declared
      sizes fit the bytes, sampled dictionary order and re-location), the reference's output lines and
      exit codes
- [x] `-verify -deep`: whole dictionary order, every triple through GSPO, the same rows through GPOS
      (the dictionary, GSPO and GPOS; the sequences on ids - elements in range, none itself, the suffix
      ascending - and the element index against its sequences; since 2026-12-13 the reference's other
      deep checks: every literal row where its kind says - a triple term inside the triple-term band, a
      sequence inside the sequence suffix (`checkCompoundBands`) - the slots as many as `numSlots`
      records, no sequence nesting past 1,000 levels or holding itself; and, when a store opens, the
      bands' counts against the `datatypes` column, as the reference opens one (`checkTripleTermBand`,
      `checkSequenceSuffix`). `tests/verify.rs` damages the reference's `rich.zarr` an attribute at a
      time. Not `/.BG/arrays`: Phase 11)
- [x] Tree walks: `.h5`/`.hdf5`, `*.zarr.zip`, `*.zarr` directories; a store named outright opened by
      what it is
- [x] `-export JSON-LD` (refused for stores with triple terms or sequences, as the reference does)
      (`export/jsonld.rs`, each step of the reference's followed: its dataset's order (the default graph,
      then the named graphs in id order), Jena's `DatasetGraphMap` - named graphs in the bucket order of a
      `java.util.HashMap` of Jena's node hashes - and `GraphMemFast` - subjects last in first out, a
      subject's statements too, but past sixteen the sixteenth and earlier first in first out after the
      rest; Titanium 1.7.0's `fromRdf` - lists, `@type`, `@json`, a base direction as an `i18n`
      datatype, a list head changed in place wherever its object went - then expansion (our port) and
      compaction against an empty context, and Parsson's pretty printer, numbers as Java's `int`,
      `long` or `BigDecimal` print them. `tests/jsonld_export.rs`: 13 stores of `testdata/export/jsonld`
      and `-base`, the reference's bytes; and a sweep of the 2,969 stores the reference builds from the
      suites: the same 2,789 files, and the same 180 refused - 160 for triple terms and sequences, 20 where
      Titanium fails (the defects))
- [x] **Gate (milestone M1 - "we read theirs"):** export and verify agree with the reference on every
      fixture and on a store of some millions of quads
      (every fixture, and a store of 1,000,000 quads: exports identical, each tool's deep verify passes on the other's store)

## Phase 6 - Terms and the total order (SPEC §6)

The heart of the format: ids are ranks in this order. A drifted comparator writes stores whose terms
cannot be found.

- [x] `Term` model: IRI (absolute or relative), blank node, literal (lexical form, datatype, language,
      direction), triple term, sequence with slots (D4)
- [x] UTF-16 code-unit string comparison without allocating (§2)
- [x] Top level: default-graph sentinels, macro kinds, blank nodes by label, IRIs, triple terms and
      sequences by recursion (§6.1)
- [x] XSD lexical parsing as the reference's Jena does it: numeric types and their ranges, boolean,
      the seven date/time types, duration; well-formedness decides the value space
- [x] Exact numeric order: arbitrary-precision decimals, floats and doubles converted exactly,
      `-INF < finite < +INF < NaN` (§6.2 rule 4)
- [x] Temporal order: kind ranks in the instant space, missing timezone pinned to UTC, date, time,
      durations by months then seconds (§6.2 rule 3)
- [x] Language-tagged literals by (tag, lexical form, direction); composites by datatype then lexical
      form (§6.2 rules 1-2)
- [x] The cross-space ranks and the clusters of ill-formed and unknown-datatype literals (§6.2 rule 5)
- [x] The exact-term tie-break (§6.3)
- [x] `locate(term) -> id` by binary search with this order, per section and over the object space
- [x] **Gate:** every reference fixture's dictionary is strictly ascending under our comparator, and
      every extracted term is located at its own id
      (on five dictionaries, and on 217,470 pairs compared by the reference; `-verify -deep` locates the terms)
- [x] **Gate:** a stress set of some thousands of literals (the §11 traps: timezones, `P1D` vs `PT24H`,
      value-equal numerics across datatypes, language and direction variants, CDT spellings, ill-typed
      literals, supplementary characters) sorted by the reference and by us: the same permutation
- [x] **Gate:** shuffled input sorts the same; antisymmetry and transitivity hold on random triples of
      terms (a property test)

## Phase 7 - Ingest: parsing and normalization (SPEC §9)

- [x] Sources by file name: `.ttl`, `.nt`, `.nq`, `.trig`, `.rdf`, `.jsonld`, each also `.gz` and `.zip`
      (the one RDF document of the archive)
      (the syntax is the one the reference's Jena gives the name, which is not always the extension's: see the
      defects below, `#`. A `.zip` is read as the reference reads it - the one entry that is an RDF source, or
      else the one file; its syntax by its own name, or else by the archive's - but an entry in RDF/JSON, TriX,
      RDF Thrift or Protobuf is refused: not read here)
- [x] Parsers to our `Term`, with RDF 1.2 (triple terms, reified triples, annotations, base direction)
      (Turtle and TriG: `rdf/turtle.rs`, Jena's parser function by function, so that triples leave it in Jena's
      order and blank nodes get the reference's ids; N-Triples and N-Quads: `rdf/ntriples.rs`, a line at a time,
      on the same tokens - Jena has one tokenizer for the family, and its leniencies are the format's.
      RDF/XML: `rdf/rdfxml.rs`, Jena's "RRX" SAX parser function by function, on an XML reader of our own,
      `rdf/xml.rs` - encodings, the internal subset's entities and attribute defaults, namespaces - that reads
      no external entity, as the reference's does not.
      JSON-LD 1.1: `rdf/jsonld/`, Titanium 1.7.0 class by class - `json.rs` (JSON with numbers kept as the
      decimals they were written as, and Titanium's canonical JSON), `uri.rs` (`java.net.URI` as far as
      Titanium uses it, and its resolver), `context.rs`, `expand.rs`, `nodemap.rs` (node map generation and
      the quads from it, in Titanium's order))
- [x] Streaming: Turtle, TriG and RDF/XML read as the parser goes, never held whole (JSON-LD is held in
      memory, as the reference holds it)
      (`rdf/turtle.rs`: the lexer reads a window of the text, filled from the reader as its lookahead
      needs and dropped behind the parser's tokens, UTF-8 decoded a piece at a time, line and column of an
      error counted through what was dropped. `rdf/xml.rs`: the document a window filled until it holds
      the whole of the markup or text ahead - a tag to its `>` outside quotes, a comment, a processing
      instruction, a CDATA section, the document type declaration with its internal subset, a reference,
      text to the next markup - and dropped behind each event; its encoding found from the first bytes and
      decoded a piece at a time, UTF-16 surrogates and line ends across pieces. Tests read documents a byte
      at a time with the window dropped after every token or event, against the same documents held whole;
      stores built both ways are the same bytes, at the same speed)
- [x] Default graph named `urn:x-arq:DefaultGraph` (§9.1)
- [x] Relative IRIs: parse against the sentinel base, relativize back to reference form at any depth,
      datatype IRIs too; merged sources relative to the merge root (§9.2)
      (resolution as Jena resolves, `iri::resolve_jena`: non-strict RFC 3986, and its own removal of dot segments.
      What Jena does not take for an IRI - `iri::jena_syntax_error`, its grammar walked as it walks it - is kept
      as written, unresolved, where its parsers are lenient (Turtle, an XML name), and gives the document up
      where they are not (`rdf:about`, `rdf:resource`, `rdf:ID`, `xml:base`); an export leaves it as it is)
- [x] Language tags formatted as Jena formats them (`en-us` -> `en-US`)
      (`rdf::format_language_tag`: Jena's parser of RFC 5646 with its own reading of a variant, then its
      fallback by the subtags' lengths, then the tag as written; 79 tags checked against the reference)
- [x] Blank nodes scoped per document, relabelled in first-encounter order (§9.4, §7.6)
- [x] Numeric canonicalization of `xsd:int`, `long`, `float`, `double` objects, inside triple terms
      too (§9.3)
- [x] Term guards: positions, triple terms outside the object position, blank nodes inside `cdt:`
      literals, nesting depth (§9.5)
      (a `cdt:` literal is parsed by `cdt.rs` on Jena's grammar: ill-formed, a blank node or a relative IRI
      inside, each refused with the reference's message - `tests/composites.rs`)
- [x] `numQuads` counts source quads before deduplication (§9.6)
- [x] JSON-LD `@context` loading rules (local tree only unless `-jsonLdRemote`)
      (a context by reference is loaded from the tree of sources - next to the document, by a `file:` URL
      inside the tree - as the reference loads it; a remote one fails the file with the reference's
      message, unless `-jsonLdRemote` (`rdf::jsonld::allow_remote_contexts`): then it is fetched as
      Titanium's `DefaultHttpLoader` fetches it - its `Accept`, up to 10 redirects, a `Link` to an
      `alternate` JSON-LD document where the answer is not JSON, a JSON media type asked for - over `http:`
      or `https:`, once a process, failures too, as the reference's cache keeps them. `tests/https.rs`:
      refused, then fetched directly, through a redirect and through a `Link`; a text answer and a 404
      refused)
- [x] **Gate:** for each source syntax, our normalized quads equal the reference's export of the store
      it built from the same file
      (3,628 documents: the W3C RDF 1.1 and 1.2 suites for Turtle, TriG, N-Triples, N-Quads and RDF/XML, the
      rdf-array suite, and all 2,143 JSON-LD documents of the W3C JSON-LD API suite; and 489 probes of our
      own - XML features, the ways of Jena's RDF/XML parser, JSON numbers, contexts from files, IRIs,
      language tags, blank node order, file names, archives - each refused or stored as the reference does,
      `tests/syntax_suites.rs`. Seven probes are converted here that the reference refuses: see the defects
      below. A merge of JSON-LD and Turtle documents that share contexts gives the reference's store, blank
      node for blank node)

## Phase 8 - The in-memory writer (SPEC §7, §8)

- [x] Sections: entities, predicates (isolated), literals; terms inside triple terms recursed into
      (§7.1)
- [x] Section writer: the per-node columns with their widths, the value stores, `typedLiteralsDictionary`,
      `langs`, zero placeholders (the parallel-array invariant) (§7.2-§7.5)
- [x] Widths of `integers` and `longs` (32 and 64 when negative) (§7.2)
- [x] Role lists, block-structured (§7.8)
- [x] Index construction: sort, deduplicate, runs, padding rows for every unused L0 id, for `GSPO`
      and `GPOS` (§8.1-§8.3)
- [x] Rank/select directories with the reference's widths (§8.4)
- [x] The empty store (§7.9)
- [x] Parallel sort and parallel index emission, with the same bytes as the sequential path
      (`par.rs`, on the standard library's scoped threads - `rayon` is not needed: `-cores n`, every
      processor by default. The three sections are sorted at once, each by a merge sort whose merges
      are the one-thread sort's, run in parallel where independent - blocks of a power of two apart, then
      each pass's segments - so the order is the same even for the reference's comparison where it is no
      order; a literal's value worked out on every thread; the sections, the role lists and both indexes
      encoded at once, each into a plan of its calls, and the plans written in the one-thread order; the
      string dictionaries encoded in runs of whole blocks at once and joined; an N-Triples or N-Quads
      document parsed in pieces cut at line ends, and the documents of a merge each on a thread, the
      statements normalized and interned in document order; the first error in that order is the one
      given. `tests/parallel.rs`: every fixture, a merge of the W3C N-Triples suite with fixtures of
      every syntax, and five failing builds, the same on 1, 4 and 7 threads. On 1,000,000 quads 4.1-4.3 s
      to 1.8-2.1 s (24 threads), byte for byte the store of before. Found on the way: ruzstd allocated
      ~260 KB a frame, which the Windows heap gave back and took again at once, a decommit that stops
      every thread - ten times slower on eight threads than on one; the encoder of our own (`bits/zstd.rs`,
      below) allocates little, and no allocator of our own is needed. Terms hold their text as
      `Arc<str>`: the writer's interner keeps one copy of a string where it kept two)
- [x] Triple terms: the `tripleTerms` store and the band (§7.6a)
- [x] `beakgraph -src <file|dir> -dest <path>`: per-file mode, `-merge`, `-force`, `-threads`,
      `-cores`, `-zarr`, `-zip`, destination naming and skipping rules, `-status`
      (per-file mode, `-merge`, `-force`, `-zarr`, `-zip`, naming and skipping; `-cores` the threads a
      conversion builds with, `-threads` the per-file conversions at once; `-status` the reference's
      end-of-run counters - directories, RDF files, other files, zero-length, unreadable, skipped,
      failed, successful - the same counts on the same tree, and each conversion numbered as it ends in
      place of its progress bar. A directory that cannot be read, or links back to one it is in, is
      passed over and counted, where the walk used to stop, or loop)
- [x] **Gate (milestone M2 - "they read ours"):** the reference's `-verify -deep` passes on stores
      written here in all three containers, and its `-export NQ` equals the source dataset
      (for N-Triples and N-Quads sources: all three containers, fixtures and a store of 1,000,000 quads)
- [x] **Gate:** dataset-level byte parity with the reference (D8) on the fixtures; Zarr trees equal
- [x] **Gate:** round-trip isomorphism: source dataset = our export of our store, for every fixture
      (through the reference's export of our store, which equals its export of its own; and directly,
      `tests/round_trip.rs`: eleven fixtures - every syntax, triple terms, sequences, blank nodes in
      them, relative IRIs - each the dataset its source states, normalized, against our export of our
      store read back, blank nodes matched by oxrdf's canonicalization)

## Phase 9 - RDF 1.2 and composite literals, end to end

- [x] W3C RDF 1.2 N-Triples, N-Quads, Turtle and TriG suites (syntax and evaluation) through ingest
      and export
      (and the RDF 1.1 suites, against the reference's own verdict on each file: `tests/syntax_suites.rs`)
- [x] Base-direction literals stored and matched term-exactly (`langDirs`)
      (stored as the reference stores them - the suites' stores below - and `tests/composites.rs`: a
      literal and its base direction one term, located, counted and matched in SPARQL as written;
      `LANGDIR` gives it back)
- [x] `cdt:List` / `cdt:Map`: stored verbatim, ordered lexically, blank nodes inside refused; relative
      references inside refused
      (`cdt.rs`, the grammar of Jena's `CDTLiteralParser`, applied to every composite a build reads, in
      every syntax, as Jena's parser profile applies it: an ill-formed one refused, then one holding a
      blank node or a relative IRI - a datatype inside not counted - as `CdtTerms.requireStorable`
      refuses them; held to the reference's verdict on 20 literals and in five syntaxes. Two spellings
      of one value stay two terms, ordered by their text)
- [x] **Gate:** stores built here from the suites' documents equal the reference's, dataset for dataset
      (`tests/suite_stores.rs`, opt-in: the 2,969 stores the reference builds from `testdata/suites`
      are built here the same - groups, datasets, attributes, bytes (zstd frames by what they decode
      to), quads - and so are the 2,967 it builds with rdf-array on (2026-12-20; before rdf-array was an
      option here, 55 documents with a Turtle collection were left out). Found on the way, and fixed: a graph named
      `urn:x-arq:DefaultGraphNode` is the default graph, as Jena's `Quad.isDefaultGraph` has it)

## Phase 10 - RDF-array sequences (format v7, SPEC §7.6b-§7.6d)

- [x] Syntax: Turtle-array and TriG-array (a collection is one sequence term), `undef`, in N-Triples
      and N-Quads too; a parser of our own where `oxttl` cannot be extended (D5)
- [x] Ingest: recursion into sequences, the guards of §9.5, value semantics (equal sequences are one
      term)
- [x] Writer: sequence rows as the literals section's suffix, `sequenceStarts`, `sequenceElements`,
      `numSlots`
      (written and equal to the reference's on the `rich` fixture; here because the N-Quads parser already reads sequences)
- [x] Locating a concrete sequence on element ids
      (`Dictionary::locate` of a sequence: its elements located, then a binary search of the suffix on
      id arrays, which order the sequences (§7.6b), no candidate extracted; `sequences_with_prefix`, the
      contiguous run of those that begin with given ids. `tests/sequences.rs`: every sequence of the
      rich fixture and of the rdf-array suites found at its id, one element longer found only if stored,
      every prefix's run against a scan of them all)
- [x] The element index, `-seqindex` (§7.6d)
      (`writer::sequence_index`, the reference's `SequenceIndex.build`: distinct element ids, their starts,
      the sequences' ordinals, each a block-structured dataset after `sequenceElements`, none when every
      sequence is `()`; `-seqindex` on the command line; read by `sequences_holding`, which the matcher
      uses to narrow a pattern's candidates to those holding a constant or `undef`; checked by
      `-verify -deep` as the transpose it is. `tests/sequences.rs`: against a scan of every sequence, in
      30 stores. The reference's, byte for byte (2026-12-14): `writer_parity.rs` holds the rich fixture
      built with `-seqindex` to the reference's store of it, `arrays_only.rs` four v8 stores)
- [x] Export of sequences in NT, NQ, TTL, TRIG
      (NT and NQ against the reference; TTL and TRIG written as the N-Triples spell a sequence, elements in
      Turtle's forms: the v7 reference's `-export TTL` of a store of nested sequences, booleans, doubles
      and slots, and its `-export TRIG` of the rich fixture with and without `-base`, byte for byte
      (`turtle_export.rs`, `testdata/export/README.md`); and read back to the same statements)
- [x] **Gate:** the rdf-array contrib suites' documents build stores equal to the reference's
      (its Turtle, TriG, N-Triples and N-Quads documents, in `tests/syntax_suites.rs`)
- [x] An option, off unless it is turned on: `-rdfarray true|false`, as the reference has it since
      2026-12-18
      (off: collections are `rdf:first`/`rdf:rest` lists, stated in stock Jena's order, N-Triples and
      N-Quads refuse a sequence, SPARQL-array is refused, stores are stamped v6. The reference's switch
      is its process's; here each build, open store, endpoint and document read has its own
      (`rdf_array` in `BuildOptions`, `BeakGraph`, `Config`, `ReadOptions`), so there is nothing like
      its system property `jena.rdfarray`. `tests/rdf_array.rs`; and against the reference with the
      switch off, the syntax suites (`expected-off.txt`), the W3C SPARQL suites (`reference-off.json`)
      and the suites' stores)

## Phase 11 - Native arrays (format v7 `-arrays`, v8 `-arrays-only`, SPEC §7.6c, §7.6e)

- [x] HDF5 typed datasets: N-D, float64/float32/int64/int32/uint16, the bool enumeration,
      variable-length strings; chunked with shuffle and deflate (`miniz_oxide`); string attributes
      (`container::typed`, the writer and the reader: contiguous, or chunked by rows under a fixed-array
      index, strings in global-heap collections placed as Falcon places them. Raw arrays are the
      reference's byte for byte: `tests/arrays.rs` against `testdata/arrays`, written by the
      reference's own `SequenceArrays`, `RecordArrays` and container writers on Falcon 0.3.0
      (`testdata/arrays/oracle`). Compressed ones hold its values: the deflate is not the JDK's zlib)
- [x] Zarr typed arrays: `data_type`s, `dimension_names`, sharding with zstd, `vlen-utf8`
      (chunks that hold only the fill value left out, as Falcon leaves them; byte for byte raw, by
      value sharded, our zstd frames being our own)
- [x] Packing rules: which sequences pack, tensor, ragged and record classes, class names and numbers,
      `sequenceArrays`, masks (`arrays`, a port of the reference's classification)
- [x] Reading packed sequences from `values` and `mask` (`arrays::read`; `-verify -deep` reads the
      canonical elements and checks every row of every class against them)
- [x] v8: `arraysOnly`, empty `sequenceStarts` ranges, `shared`, locating by terms
      (written by the in-memory engines, read, located on terms, verified, exported. SPARQL's sequence
      patterns match a held sequence by term, as the reference's `SequenceMatcher.matchHeld`: its elements
      read from its class, a leaf or inner sequence bound by id only when the class is `shared` and the
      dictionary holds it, else as the term itself, with no lookup; a prefix found by terms
      (`Dictionary::sequences_with_prefix_terms`), a named gap's run located by term, a constant the
      dictionary lacks kept as a leaf a held sequence may have, and the element index's candidates joined
      by the held sequences, which it has no entries for. `sparql_array.rs`: the rdf-array suite's 91
      evaluation tests over v8 stores, with and without the element index, 142 sequences held only in
      the arrays, 118 of them in unshared classes - 52 of the 91 failed before)
- [x] `-arrays`, `-arrays-min`, `-arrays-min-rows`, `-arrays-time-unit`, `-arrays-compress`,
      `-arrays-only`, on every engine
      (the in-memory engines, `-method 0, 2, 3`, and the disk engine, `-method 1, 4, 5`, which writes the
      same store byte for byte: the suffix classified as the literals' merge meets it, each sequence's
      records saying whether it is a quad's object and whether a sequence stored with its elements holds
      it - a held sequence's leaves never sent to the sorters, as the in-memory engine never interns
      them - and a class's `shared` found by looking its rows' parts up among the literals. The arrays
      are held in memory, as the in-memory engine holds them: the reference's disk engines spill their
      rows. `disk_engine.rs`: v7 and v8, raw and compressed, with and without the element index, shared
      and unshared classes, at budgets that spill forty runs; `arrays_only.rs`: the reference's stores)
- [~] **Gate:** h5py, zarr-python, pandas and xarray read our arrays as they read the reference's
      (h5py 3.16 and zarr-python 3.2 read them, raw and compressed; pandas and xarray are not installed here)
- [x] **Gate:** the reference reads our v8 stores
      (`arrays_only.rs`, `testdata/arrays-only`: four stores the reference built with `-arrays-only` -
      sequences, records, the rich fixture, compressed - and ours from the same sources in HDF5, Zarr and
      a Zarr archive, dataset for dataset, the Zarr trees file for file but the zstd frames, the arrays by
      value; the reference's `-verify -deep` of each of ours (format v8) and its export, its own N-Quads)

## Phase 12 - The external-memory writer (`-method 1/4/5`)

- [x] Term sorters that spill sorted runs by record count or by bytes, and merge with a bounded fan-in
      (`writer/spill.rs`: a workspace of files removed with the build however it ends; records written
      as bytes - terms by a codec of their own - runs sorted on every thread and merged by a heap,
      `fan_in` at a time in passes, the oldest first, so records the order puts level keep their order)
- [x] Id assignment by merge; quads rewritten to id tuples; external sort of both index orders
      (`writer/external.rs`: each term tagged with its row and place; a section's merge gives each new
      term the next id, its node to the section, its places to a sorter of (place, id); those, merged,
      are each quad's four ids, sorted twice more into `GSPO` and `GPOS`; the role lists come off the
      merges. The ids of the terms inside triple terms and sequences are looked up last: the lookups
      sorted by term and merged with each section's terms, written in id order as they came)
- [x] Streaming dictionary and index emission: datasets written a piece at a time
      (`writer/emit.rs`, which both engines share: columns kept in memory or in the workspace, encoders
      that stream - bit-packed, block-structured, front-coded in runs of whole blocks, the rank
      directory as it grows - and arrays handed to the container from files, `StoreWriter::array_file`)
- [x] Parallel multi-file ingest for `-merge` (`convert::read_documents`, every engine)
- [x] `-workdir`, `-spillMB`, `-termSpillBatch`, `-idSpillBatch`, `-mergeFanIn`; `-method 1`, `4` and `5`
      and `-huge` choose it, with the reference's defaults for each method (methods 4 and 5 are one
      engine here)
- [x] Zarr arrays past 2^30 bytes cut into chunks (the sink already cut them; one from a file is cut alike)
- [x] **Gate:** a store built with a small spill budget is isomorphic to the in-memory engine's
      (more: the same bytes. `tests/disk_engine.rs`: every fixture, sequences and their index, the
      statistics, the empty store, in HDF5 and Zarr, with the default budget and with budgets that spill
      some forty runs a sorter and merge them two or three at a time; what cannot be stored, refused
      alike. Blank nodes are relabelled before either engine sees them, so unlike the reference's disk
      engines this one makes the very store)
- [x] **Gate:** a build larger than RAM completes with bounded memory (measured)
      (peak working set, `-spillMB 64 -termSpillBatch 200000 -idSpillBatch 1000000`: 1,000,000 quads
      338 MB here, 468 MB in memory, 2.8 s against 2.1 s; 5,375,008 triples 370 MB here, 1,732 MB in
      memory, 13 s against 7.9 s - flat in the input. The same stores. The three sections are merged at
      once, each run sorted and written while records go on coming, and both indexes built at once -
      from 36 s to 14 s. Each run is spilled at half its budget, so the run filling and the run being
      written hold what the reference's sorter holds, the budget: the peak had been twice it (630 and
      600 MB), the three term sorters' runs at once while the source was read. A document's blank nodes are numbered in a table of 128-bit hashes,
      24 bytes a label (`labels.rs`), which past the spill budget moves into a file of the workspace,
      mapped: the labels the in-memory engine gives, with memory bounded)

## Phase 13 - Querying

- [x] Library API: `BeakGraph::open(path)`, `quads_matching(g, s, p, o)`, graph listing, counts read
      off the index, conversion to `oxrdf`
      (`find.rs`: a pattern of terms, looked up exactly as stored, as the reference does; `count` and
      `count_ids` off the index - a bound position that leads `GSPO` or `GPOS` costs a binary search and
      two `select1` a level, one after a variable a search a row above; `distinct_subjects`,
      `distinct_predicates`, `quads_by_predicate`. `interop.rs`, feature `oxrdf` (oxrdf 0.3, `rdf-12`):
      terms and quads both ways, sequences and relative IRIs refused, language tags lowered and given
      Jena's case back. `tests/find.rs`: all 16 shapes against a filter of every quad, on four fixtures)
- [x] Resolution of relative IRIs against a base at query time
      (`BeakGraph::set_base`, the reference's `RelativeIRIResolver`: what goes out is resolved - terms,
      datatypes, inside triple terms and sequences; a term coming in is rewritten only when the store
      lacks it and holds one of its relative forms - textual, Jena's, path-absolute - in that order.
      Checked against the reference's `-export -base` of `rich`, and every quad given out finds itself)
- [x] SPARQL 1.1 queries through `spareval` on ids (`QueryableDataset`), results in JSON, XML, CSV, TSV
      (`sparql.rs`, feature `sparql`: spargebra 0.4.9, spareval 0.2.10 with `sparql-12` and
      `sep-0002`, sparesults 0.3.6 - pure Rust. A node is an object-space id, a predicate id for an IRI
      that is a predicate only, or a term the store lacks: one node a term, so joins compare ids.
      Terms go out as Jena's do - resolved against the base, tags in Jena's case, in expressions too,
      and a query's own tags given that case. `SELECT *` lists variables in Jena's order. `DATATYPE(?v)`
      and `STR(?v)` read the stored literal, not its value (`"42"^^xsd:int` stays `xsd:int`). `DESCRIBE`
      is Jena's `DescribeBNodeClosure` on ids. `-query <file|text> -results JSON|XML|CSV|TSV`.
      `tests/sparql.rs`: 121 queries against the reference endpoint's recorded answers,
      `testdata/sparql`)
- [x] SPARQL 1.2 triple-term patterns answered from the index
      (spareval takes a triple term apart and hands its parts back; they come back as the ids of
      `tripleTerms`, and a triple term built from bound variables is found as the stored one, not as
      one rebuilt from values - `<<( ?s ?p ?o )>>` binds `"7"^^xsd:int`, not the integer 7)
- [x] Dataset clauses: `FROM`, `FROM NAMED`, the union graph
      (the reference's rules, `QueryEngineBG.dynamicDataset`: the default graph is the stored one;
      `FROM` merges, a triple two graphs hold once; `FROM NAMED` alone leaves the default graph
      empty; `urn:x-arq:UnionGraph` in `GRAPH` or `FROM` is the named graphs' merge, with
      `urn:x-arq:DefaultGraph` too in `FROM` also the default graph; `QueryOptions` carries the
      protocol's `default-graph-uri` and `named-graph-uri`, which replace the clauses, and Jena's
      union default graph)
- [x] The stored term where Jena keeps it
      (`sparql/stored.rs`: spareval computes on values and gives values back, where Jena keeps the term
      it was given. `MIN`, `MAX` and `SAMPLE` are aggregates of our own that order values as spareval
      does and give the stored term of the one chosen; `SUM` of one value is that value's term
      (Jena's `AccSum` adds from the second on); `SUBJECT`, `PREDICATE` and `OBJECT` give the stored
      parts; unary `+` of a variable or a constant is `IF(isNumeric(e), e, ?none)`, which spareval
      evaluates to `e` itself; a cast that is a `BIND`'s or a `SELECT`'s expression keeps what Jena's
      `CastXSD` keeps - the literal for its own type, a lexical form valid for a numeric target
      (`xsd:double("+33.3300")` is `"+33.3300"^^xsd:double`). A kept term reaches spareval as a literal
      of a datatype of ours and becomes the term again when it is bound. A double computed is written
      as Jena writes one, `"1.5e0"`, even when the store holds that value)
- [x] spareval's semantics brought to SPARQL's, where the reference's Jena follows the W3C suites
      (`sparql/scope.rs`, rewrites of the algebra: a `GRAPH ?g { P }` whose `P` gives solutions
      without triples or mentions `?g` - `VALUES`, a subquery, `MINUS`, a nested `GRAPH`, `?g` in a
      filter or an `OPTIONAL` - is spelled out as a union over the named graphs (a blank node among
      them named by its id), and a `GRAPH <g>` of such a `P` is nothing when the dataset has no `<g>`;
      a zero-length path from a constant also gives the constant; `BNODE(str)` is keyed on the string
      and the solution; `GROUP_CONCAT` concatenates `STR` of its values. `sparql/syntax.rs`, the
      parser's: `TRUE` and `False`, a `CONSTRUCT` with `GROUP BY`, a `SELECT` expression naming an
      earlier one's variable are read, and a prefixed name whose local part holds two runs of dots
      (`kwgr:administrativeRegion.USA.13`, 2026-12-15: spargebra's `PN_LOCAL` takes one) is read with
      its dots escaped; a function the reference's Jena does not have either (`ofn:asDays`, 2026-12-15:
      `src/sparql/jena-functions.txt`, from `testdata/java/ListFunctions.java`) is an error where it is
      called, as Jena binds it, not a refusal; `?x<?a&&?b>?y`, a literal or triple term as the subject of a
      triple term in an expression, and an aggregate in an aggregate are refused. Of the suites'
      tests that spareval failed alone, none is left)
- [x] Jena's answers where spareval's are its own
      (`sparql/order.rs`: the `ORDER BY` of a `SELECT` sorted after spareval, by Jena's comparator - the
      rank of a value's space, then its value, a language-tagged string by its tag first, then its syntax,
      and where the conditions tie the whole solution by syntax, variable by variable in the order of
      their names - stable; `DISTINCT` and `REDUCED` (Jena's: a solution the same as the one before)
      before the sort where every condition reads only selected variables, as Jena's optimizer moves them,
      the slice after. Under a `LIMIT` that adds to less than 1000 with its `OFFSET`, Jena's top N
      (`TransformTopN`, `QueryIterTopN`): Java's `PriorityQueue` of N on the comparator reversed, a
      solution put in only where it sorts before the head, then Java's sort of what is kept - and
      `REDUCED` made `DISTINCT` there, as `TransformTopN` sets one flag for both. Where the comparator is
      no order the kept solutions are not a full sort's first N: of 407 queries drawn at random, the
      full sort answered 178 otherwise than the reference's endpoint, the queue none; and it is faster -
      the top 3 of 801,001 groups, 12.9 s to 5.2 s, the top 3 of 400,000 rows 2.2 s to 1.4 s (a key's
      syntax made only where values tie, an integer parsed once). Faster than spareval's own sort where it sorts much: 3.3 s to 1.3 s for 300,000
      rows sorted by object; a sort of rows the index gives in order costs about 0.2 s more for 100,000.
      `sparql/numeric.rs`: a division of integers or decimals exact where it ends, else 24 digits rounded
      half to even, and the arithmetic over it, where a `BIND`'s or `SELECT`'s result shows it; `SUM` and
      `AVG` add and divide as Jena's do; a decimal past spareval's 18 digits read as its 18 digits where
      an expression reads it again. `sparql/stored.rs`: a cast keeps its lexical form in an `IF` or
      `COALESCE` branch of a result, and under `STR` anywhere; `SEQ` holds the terms its variables hold.
      `STR` of a triple term is Jena's string, `"<< s p o >>"`. 34 probes against the reference's
      endpoint the same)
- [x] Jena's order and comparisons, all through
      (`sparql/timsort.rs`: the sort is Java's `TimSort`, comparison for comparison, since Jena's
      comparator is no total order and only the same comparisons leave the same order; Java's
      contract error where Java throws it. `order/temporal.rs`, `sparql/temporal.rs`: dates, times and
      durations as Jena's copy of Xerces compares them - XML Schema's partial order, a date with a time
      zone at its UTC date, hour 24, a value without a time zone against one with indeterminate within
      fourteen hours, the `g*` types one space with date-times but ordered only within a datatype;
      durations by the fields they set (day-time by length, year-month by months, both at the four test
      points, Java's `GregorianCalendar` from 1970-02-01 where one has no seconds), two kinds equal only
      as zeros - in `ORDER BY`, in `MIN` and `MAX` (Jena's `AccMin`/`AccMax`: `ORDER BY`'s comparison,
      one value after the other), and in `=`, `<`, `<=`, `>`, `>=` and `IN` (`IF(TEMPORAL(a, b),
      op'(a, b), a op b)`, each operand as written: a constant under a datatype spareval does not parse,
      a variable's term found among those last given). A sub-SELECT's `ORDER BY` sorted the same way:
      the subquery evaluated on its own, over the query's dataset - in each named graph in turn under
      `GRAPH ?g` - and made the `VALUES` of its solutions, blank nodes and triple terms as IRIs the
      dataset maps back; before what it joins, as Jena's hash join gives it. Sequences sorted after
      every other term, in the store's order (SPEC §7.6b). `sparql/stored.rs`: what reads a term's
      text reads the term a cast keeps - `STR` of a cast through `IF`, `COALESCE` and unary `+`, any cast
      to `xsd:string` (Jena's: an integer as written, a decimal or a double near 1 by value), a cast to a
      date, a time or a duration from a string as written; casts to the `g*` types, which spareval has
      not; `STR` and `DATATYPE` of a constant as written; `STR` of a blank node `_:` and its stored
      label. 82 probes against the reference's endpoint the same, now queries of `sq.rq`)
- Where our answers still differ from the reference's, each a `#known` query in
  `testdata/sparql/sq.rq` or a line of `testdata/sparql-suites/expected.txt`: where Jena is not SPARQL
  (the defects), `BNODE(str)` a new node in each expression of a solution, a zero-length path between a
  term and itself that holds only when the term is in a triple. Not compared, and perhaps not the
  same: rows in an order no `ORDER BY` gives (spareval's joins are not Jena's), which an inconsistent
  comparison then sorts from another start; a value an expression computes and a comparison then reads
  (a duration sum's lexical form is spareval's); a sub-SELECT under `EXISTS`, `LATERAL` or `SERVICE`,
  sorted by spareval; composite literals compared by their syntax.
- [x] Numeric range pushdown over value-equal clusters, with the widened bounds of SPEC §10.4
      (`sparql/range.rs`: `?v > c`, `>=`, `<`, `<=` of a filter over `?s <p> ?v` - through joins,
      `OPTIONAL`, `UNION`, `GRAPH`, `BIND`, the left of `MINUS`, not a subquery, `LIMIT` or aggregate -
      read as the ids of the numbers from one value to another (`Dictionary::numbers_within`, two
      binary searches by exact value), a range of rows under the predicate (`Bound::Within`). Each
      bound widened by two units in the last place of the float and the double nearest it, both
      ways, which covers spareval's promotions (an integer against a double as doubles); only
      numbers, since strings are ordered by UTF-16 unit in the store and by code point in spareval.
      Kept only where `<p>` is no other pattern's or path's predicate and no pattern has a variable
      predicate: the store is asked for a pattern by its predicate. `tests/sparql_plans.rs`: 278
      filters, constants of every numeric datatype on the edges promotion rounds across, the same
      rows as spareval's own plan)
- [x] Join reordering from VoID statistics when present, a fixed heuristic otherwise
      (`sparql/reorder.rs`. With statistics, the reference's `BGReorderTransform` on figures read
      from the index graph by graph as its `PredicateFigures` reads them - a predicate's rows and
      distinct objects from `GPOS`, its distinct subjects counted up to 65,536 rows and estimated
      past that from its sample of the graph's (subject, predicate) pairs, a predicate and object's
      exact count - and its margin of 1e-9; without them, as the reference falls back to
      `ReorderLib.fixed()`, Jena's fixed weights. Either way after what Jena's optimizer makes of
      the pattern: joined patterns merged, a filter's conjuncts cutting it where they are placed, a
      variable equated with an IRI or a string made that term, what a row before an `OPTIONAL`, a
      `BIND`, a `VALUES`, a `LATERAL` or - the reference's own `MinusJoin` - a `MINUS` binds set. A
      pattern of several triples goes to spareval as a chain of `LATERAL` joins in that order: an
      index lookup a row, as the reference evaluates a pattern (D11))
- [x] Fast paths, each measured before it is kept: `COUNT` off the index, `DISTINCT ?p`, grouping on
      ids, parallel scans, the graph-variable walk
      (`sparql/fast.rs`: `COUNT(*)` and `COUNT(?x)` of one pattern; grouped by the graph, by the
      subject or predicate of `?s ?p ?o`, by the object of `?s <p> ?o`; `DISTINCT` and
      `COUNT(DISTINCT)` of the graphs, those subjects and predicates, those objects, the predicates
      of `<s> ?p ?o` - each the runs of one level of an index, put to spareval as one pattern on a
      reserved predicate the dataset answers, so `HAVING`, `ORDER BY`, `LIMIT` and joins around it
      run as before. 0.54-0.77 s to 0.01 s on 5.4 M triples. The same of any other variable of one
      pattern - the objects of `?s ?p ?o`, the subjects of `?s <p> ?o` or of `?s ?p <o>` - and the
      counts grouped by it: its rows read as ids and counted by the id at that place, in a table the
      ids index where they are few enough, else a hash table, no term made (`Tally`); a scan of a
      graph with nothing bound, from 262,144 rows, divided among the threads by its subjects' rows,
      each with its own table, put together in their order so that `DISTINCT`'s first-met order is
      one thread's. On 5.4 M triples, the objects counted 2.43 s to 0.35 s on one thread and 0.24 s
      on all; `COUNT(DISTINCT ?o)` 1.53 s to 0.30 s and 0.18 s. Parallel scans pay only where the
      workers keep what they read: rows handed on to spareval's one thread gain nothing, as the
      reference found (PERFORMANCE.md). The graph-variable walk is ids already: `GRAPH ?g` reads
      graph by graph, and a lookup in a graph without the predicate is one search.
      `sparql_plans.rs`: 56 shapes, the answers of spareval's own plan; the division among threads
      counts as one thread does)
- [x] Aggregates over joins, filters and optionals on ids, in workers (the reference's `GroupOnIds`:
      the group found by the key variables' ids, counts from ids, `SUM`/`AVG`/`MIN`/`MAX` by Jena's
      accumulators in each worker, the workers' groups put together in the order of the work)
      (2026-12-14: `sparql/group.rs`. A `GROUP BY` of variables, or none, whose aggregates are
      `COUNT(*)`, `COUNT(?v)`, `COUNT(DISTINCT ?v)`, `SUM`, `AVG`, `MIN` and `MAX` of a variable, over
      triple patterns in the active graph with `OPTIONAL` blocks after them and filters comparing a
      variable with a number: the first pattern's rows read in batches, each divided among the threads,
      every thread joining by index lookups and aggregating on ids with groups of its own, the parts put
      together in row order; the patterns joined in the order the planner chains them, so the rows
      come as the evaluator's lookups give them. `SUM` and `AVG` are our `AccSum`/`AccAvg`, each value
      the number the accumulator would be given, exact values added in any order and, from a group's
      first float or double on, one by one in row order - totals of doubles the evaluator's to the last
      digit; `MIN` and `MAX` our `AccMin`/`AccMax` on stored terms. A missing value fails the aggregate,
      as in the evaluator. What the order of the rows could change and the parts cannot put together
      as the rows would - dates, times and durations under `MIN`/`MAX`, two terms equal in Jena's
      order, exact values after a double in a later part - goes back to the evaluator. A filter
      compares as spareval does; the groups one reserved pattern's rows, tuples whose values `GET`
      binds, so `HAVING`, `ORDER BY` and what is around run as before; a cancelled query stops between
      rows. On 5,018,340 triples of a social graph, process start included: a grouped count over a join
      1.33 s to 0.21 s, a filtered count 1.04 s to 0.15 s, a grouped count of an `OPTIONAL` 1.54 s to
      0.17 s, a grouped `AVG` 2.68 s to 0.19 s, `SUM`, `MIN` and `MAX` grouped 5.88 s to 0.21 s - the
      reference endpoint, warm: 0.49, 0.105, 0.11 and 0.115 s. `sparql_plans.rs`: 251 queries answered
      as spareval's plan answers them, sums of 20,000 doubles in several parts as the planner's
      evaluation adds them, and the shapes taking this path)
- [ ] The rest of `GroupOnIds`: aggregates under `GRAPH ?g` and `GRAPH <iri>`, over a `UNION`, by a
      key that is an expression, `SAMPLE` and `GROUP_CONCAT` (the reference leaves the last two, and
      keys that are expressions, to Jena's group too). Here those are the evaluator's, as before
- [x] The reference's join order where a pattern of three triples meets an `OPTIONAL`
      (found 2026-12-14, `testdata/sparql/frame/frame.rq` query 8: `?c a geo:FeatureCollection ;
      rdfs:member ?f . OPTIONAL { ?c dct:title ?t } ?f ?p ?o`; the same 132 solutions came in another
      order. The store has no VoID statistics, and the reference then orders by Jena's fixed weights -
      `?c a <class>` 5, `?c <p> ?f` 30 - not by its counts, which we had used for every store. Query 8
      now comes in the reference's order, its framed JSON-LD byte for byte. `tests/sparql.rs`: 47
      queries of `testdata/sparql/order.rq` - filters placed, equalities, `OPTIONAL` with and without
      a condition, `BIND`, `VALUES` before and after, `LATERAL`, `MINUS`, `GRAPH`, blank nodes, triple
      terms - give the reference's rows in its order over the store without statistics and over one
      with them, but for one `UNION`; before, 7 of them came in another order)
- [x] Joins run as the reference runs them, and a pattern after another ordered against the first
      row of what is before it
      (found 2026-12-14, on the OKN registry's examples over its store, which has VoID statistics:
      `COMPARISON.md` said otherwise. What Jena runs once a row of what is before it - a sequence
      (`JoinClassifier`), an `OPTIONAL` (`LeftJoinClassifier`, its condition a filter on its pattern),
      the pattern after a `MINUS` (the reference's `MinusJoin`) - is a `LATERAL` here, as sparopt
      keeps it; the classifiers are Jena's, with its `VarFinder`, decided on the algebra as written, as
      `TransformJoinStrategy` decides before filters are placed. Before, only patterns of triples,
      paths and tables on the right were taken as sequences, and only for their order: spareval hashed
      the joins, a side evaluated on its own - every quad of a predicate before a `MINUS`'s rows were
      looked at, a group's 2.2 million rows against a pattern's million. And a pattern after another,
      in a store with statistics, is ordered against the first row of what is before it, that row's
      values set in it, as `OpExecutorBG.reorder` orders each pattern it runs: the row found by running
      what is before it here, as far as its first row (2 s at most, else what is known orders it - which
      variables are set). Triple patterns only a filter stood between are one pattern, as Jena's algebra
      makes them, the group's filters taken out first. `tests/sparql.rs`: `first.rq`, 7 queries over a
      store built with and without statistics whose rows come in an order the first row decides - 1 of
      them in the reference's order before, 7 now; `tests/sparql_plans.rs`: 16 joins answered as
      spareval answers them, those Jena runs once a row run so here. On OKN's store, process start
      included: `sawgraph/samples_longchain_biota` 3.3 s (Java 6.0 s, Rust no answer in 330 s),
      `scales/case-duration` 19.6 s (100 s, cut off at 300 s), `sockg/average_soc_stock_0_30cm` 10.1 s
      (6.0 s; 4.5 s once filters were placed, below), `spoke-genelab/spaceflight-vs-ground-control-60day-deg`
      13.4 s (12.4 s), the two other `sockg` examples with `ofn:asDays` 37 s (25 s; 86 s once filters
      were placed - open, Phase 16) - each answered as Java answers, where Rust reached the time limit
      before)
- [ ] Solutions in the reference's order where it is not the order of a pattern's triples: of the 115
      answers of several rows in `testdata/sparql/sq.rq`, 94 come in the reference's order, and the
      other 21 are, as far as told so far, a `UNION`'s branches (spareval's optimizer orders them by
      their hashes, sparopt's `union_all`; also alternative paths), the groups of `GROUP BY`, property
      paths (and the reference's `PathMerge`, which moves triples across a path), and the graphs of
      `FROM` with several graphs and of `GRAPH ?g`. Not done either: Jena's `TransformFilterImplicitJoin`
      (`?a = ?b`, where one is a subject, predicate or graph somewhere), `TransformFilterDisjunction`
      where the disjuncts are not all one variable's equalities (a branch a disjunct, and one for the
      rest, which a `UNION` here would put in another order), and a pattern the reference runs once a
      row ordered against each row rather than the first (an `OPTIONAL`'s, which Jena runs anew for
      each row). The answers are the same
- [x] Filters placed as Jena's `TransformFilterPlacement` places them, through what is not a pattern of
      triples, and the joins Jena hashes kept hash joins
      (found 2026-12-14, OKN's `spoke-genelab/genes-expression-and-methylation-spaceflight-osd48`:
      triple patterns only filters stood between are one pattern, as in Jena - and Jena then cuts it
      where each filter's variables are bound, the filters over the group placed through its `BIND`s
      and sequences. Here a filter was placed into a pattern of triples directly under it alone, so
      21 triples were ordered as one, 3.3 s became 19.5 s. `reorder::place`: into a pattern of triples
      (the planner cuts it), along a sequence - before the first part once the parts before it bind
      its variables, else into a part - into each side of a hash join that binds them all, the left of
      an `OPTIONAL`, a `BIND`'s pattern or over the `BIND`, each branch of a `UNION`, a subquery that
      projects them, over a `VALUES`; past anything else not. And a join Jena hashes - its right side
      not run once a row - is a projection of each side's variables to spareval's planner, which
      would make it a loop over the side it estimates smaller (OKN's `sockg/avg_temp_increase`: the
      pattern once a group's 605 rows, 13 s became the 300 s limit). `tests/sparql_plans.rs`: 11
      placements and disjunctions answered as spareval answers them; `order.rq` 52-55: filters through
      a `BIND`, an `OPTIONAL`, a `UNION` (its branches `#known-order`) and a `VALUES`. Of `sq.rq`'s 115
      answers of several rows, 94 come in the reference's order, one more)
- [x] Jena's `TransformFilterDisjunction`, after `TransformExpandOneOf`, where every disjunct equates
      one variable with a term `TransformFilterEquality` would set in its place
      (found 2026-12-14, OKN's `prokn/list_diseases` and `prokn/alzheimers_associated_genes`:
      `?disease a ?type FILTER(?type = upcore:Disease || ?type = efo:0000651)`, 14 million `rdf:type`
      rows filtered here, two lookups there. The first such disjunction of a filter, over a pattern
      `safeToTransform` takes, is a `LATERAL` from a `VALUES` of its terms: the pattern once a term,
      in the order written, as Jena's branches come - a `UNION` would come in spareval's order, by
      hashes. An `IN` of fewer than 250 terms is that disjunction. `testdata/sparql/order.rq` 48-51:
      three come in the reference's order now, none of them before; the fourth, two variables'
      equalities, is a `UNION` in Jena and is left a filter here, `#known-order`)
- [x] `COUNT` of an expression that errors (found 2026-12-15): spareval makes the count an error, Jena
      counts the values that are not errors - 0 where every one errors, a cast that fails or a function
      it does not have (`testdata/sparql/sq.rq`, `#known`). A `BIND` of the expression inside the group,
      counted as a variable, would be Jena's count. 2026-12-23: Jena's count (`testdata/sparql/values.rq`);
      ticked 2026-12-24
- [ ] `SERVICE`: call the other endpoint, as the reference does (Jena's `QueryIterService`, a call for
      each row of what comes before it). Five of the OKN registry's examples call one (`COMPARISON.md`).
      Until then a query with a `SERVICE <iri>` that is not `SILENT` is refused before it is evaluated
      (2026-12-14; the evaluator came to it once the rest was evaluated, on one example for the whole
      300 s limit)
- [x] SPARQL-array: sequence patterns, `UNNEST`, sequence functions, results formats
      (`sparql/array.rs` reads SPARQL-array and writes SPARQL `spargebra` parses: a collection in a
      pattern - a sequence in rdf-array - becomes a variable and marker triples that spell its elements,
      which the algebra then turns into a join (or, when its variables are its own, a lateral join) with
      the matches of a reserved predicate; `UNNEST` a `BIND` and a `LATERAL` group on another; `SEQ`,
      `SEQLEN`, `isSEQ`, `s[i]`, `s[m...n]`, `x IN s` calls of functions; a template's sequence a `SEQ`
      bound in `WHERE`. A query without any of it is parsed as written. `sparql/seq.rs`: the match on ids,
      as the reference's `SequenceMatcher` (a constant by id, `undef` only a slot, a variable at a slot
      unbound, a gap a row a placement but the last one's run closed, a named gap bound to the stored run
      or a sequence of its own), its prefix's run and the element index's candidates; a stored sequence is
      its id, another a node of its elements' nodes, so equal ones join; in expressions a handle that
      orders after every other literal and stored ones by id; `=`, `!=` and `sameTerm` made to compare
      sequences by their elements where the store holds sequences. `sparql/results.rs`: the four formats
      as `sparesults` writes them, byte for byte (`tests/sparql.rs`, 300 answers), and sequences and slots.
      `tests/sparql_array.rs`: the rdf-array contrib suite's 197 SPARQL tests, all passing, as the
      reference passes them. On 200,000 sequences of eight integers: `( 1 2 3 ... )` 0.09 s, `( ... 5 ... )`
      0.15 s, `UNNEST` of 1.6 M members 1.2 s. Where it differs: `<` and `>` between sequences are an error; a computed
      sequence orders after stored ones, and a sequence before a triple term)
- [x] **Gate:** the W3C SPARQL 1.1 and 1.2 query suites over stores built here
      (`tests/sparql_suites.rs`, `testdata/sparql-suites`: the SPARQL 1.0, 1.1 query and results, and
      1.2 suites of rdf-tests, 1,090 tests, 602 of them queries over data. Each dataset is built into
      a store by our parsers and writer - `qt:data` the default graph, `qt:graphData` and what `FROM`
      names the named graphs - and the answer held to the suite's, as RDF terms, blank nodes up to
      their labels. 1,081 pass, 34 by value: the store keeps four numeric types by value (SPEC §9.3),
      and a number computed is written as Jena writes it, `6.0`, `3.0e0`. Each other test has a line in
      `expected.txt` saying why: 7 the store's numbers by value, which the reference shares; 1 a cast
      to a literal's own type, the literal as in Jena; 1 a collection, a sequence in rdf-array, as a
      template's subject; 10 Jena's ways where ours are the suites'. None is spareval's or spargebra's
      any longer; a query's absolute IRI with dot segments is looked up as a parser stores it)
- [x] **Gate:** a query corpus answered identically by the reference endpoint and ours
      (two corpora. `testdata/sparql`: 224 queries of our own over a store with `xsd:int`, language
      tags in mixed case, triple terms, graphs named by blank nodes, relative IRIs - `MIN`, `MAX`,
      `SAMPLE`, `SUM`, casts and unary `+` of stored terms, `GRAPH` around `VALUES`, subqueries, `MINUS`
      and another `GRAPH`, zero-length paths, the parser's cases, Jena's orders and comparisons of dates,
      times and durations, sorted subqueries, casts read as text - 223 answered as the reference does,
      the other `#known`, and a `#known` query that answers as the reference fails the test.
      `testdata/sparql-suites/reference.json`: the v7 reference endpoint's answer to each of the 602 W3C
      queries, over its own store of the same dataset - 592 the same, and each of the other 10 a line of
      `expected.txt`, where ours is the suites' answer and the reference's is not, or is written
      otherwise; it fails none. Of the suites' queries but the CSV tests the reference answers 586 of
      598 as they say, ours 593 of 602. Recorded again on 2026-12-14 with the v7 reference (before, with
      a v6 build on Jena 6.2.0, which could not read the four datasets with a sequence). Since 2026-12-24 three
      of the ten are answered as the reference does, against the suites, which 590 of ours pass)

## Phase 14 - Statistics and spatial (SPEC §10)

- [x] VoID / SD statistics graph: `-void` (exact), `-voidsketch` (HyperLogLog, the reference's hash so
      estimates agree), `-voidbase`
      (`void.rs`, the reference's `BGVoIDSD`: per graph named by an IRI and the default graph, the
      statements - each source quad, a repeated one too - predicates, classes, distinct subjects and
      objects, typed entities, a partition a predicate and a class, the vocabularies, the subjects'
      `void:uriSpace` and its pattern as `Pattern.quote` spells it; counts as `xsd:long`, in
      `urn:x-beakgraph:void`, indexed and not counted in `numQuads`. `-voidsketch` counts exactly to
      65,536 nodes a counter and then in 2^14 HyperLogLog registers fed the reference's hash - a
      polynomial over UTF-16 units, kind by kind, structural for triple terms and sequences, splitmix64
      after. `tests/void.rs`: the graph the reference wrote into its store of `testdata/void/void.trig`,
      with and without `-voidbase`, and for 140,000 quads past the sketch's limit, where its estimates
      (69,666, 69,127, 69,882) are ours to the unit. The statistics' blank nodes are labelled after the
      source's, so those keep their ids)
- [x] Hilbert curve, 2 x 31 bits, bit-identical to `hilbert-curve` 0.2.3
      (`spatial/hilbert.rs`, its `SmallHilbertCurve`: Skilling's transposed index, the inverse, and the
      perimeter algorithm's ranges of a box, ported from its sources in the local Maven repository)
- [x] `-spatial`: cell covers for `geo:wktLiteral` objects (`hal:hilbertCell{s}` as `xsd:long`)
      (`spatial/mod.rs`, the reference's `SpatialAugmenter.addSpatialIndexCells`: each part - a polygon
      at any depth by its shell's box, any other leaf by its box grown by half a unit - floored and
      clamped into `[0, 2^31)`, at the smallest scale of at most 16 cells, in `urn:x-beakgraph:Spatial`,
      derived quads not counted in `numQuads`; `spatial/wkt.rs` reads WKT as JTS 1.20's `WKTReader` does,
      what it refuses included - an unclosed ring, one of fewer than three points (its minimum is 3), a
      line of one point, a point of two - so the same geometries are indexed and passed over)
- [x] `geof:sfIntersects`: seeding from the cell index, exact verification of candidates (`geo`, `wkt`)
      (`spatial/geometry.rs`: whether two geometries share a point, by orientation tests exact past
      floating point (a fallback to exact integers); a polygon the even-odd area of its rings, which a
      ring crossing itself makes the point set JTS's `GeometryFixer` keeps (a bow tie's two triangles),
      and a collapsed ring or a line of one point dropped, as the fixer drops them; a `<crs>` read off,
      two different ones an error. `sparql/spatial.rs`: a filter conjunct `sfIntersects(?w, "<wkt>")`
      over a pattern `?s ?p ?w` gets `?s` seeded with the subjects whose cells overlap the region's cover
      at some scale (the reference's `coverRanges`, its perimeter budget and 256 ranges), read off
      `GPOS` as ranges of numbers; the filter stays and decides. Not under `GRAPH`. On 200,000 squares a
      small region took 58 ms seeded, 820 ms not, the same 16 rows)
- [x] The pyramid `hal:asWKT{s}` and the grid-tile graphs (viewer support; bit parity with JTS is not
      promised and is measured instead)
      (`spatial/pyramid.rs`, the reference's `PolygonScaler.toPolygons` for a valid polygon: on the
      integer grid as Java rounds, repeated and collinear points dropped, halved while valid and of area
      4 or more, at most 20 levels; the first 15 as JTS's `WKTWriter` writes them, in the spatial graph
      and in each 512-unit tile they meet, no tiles for a level of more than 65,536. Measured on
      `testdata/spatial/geo.trig`: 57,323 of the reference's 57,329 quads, and none it does not have; the
      6 others are levels it repairs with `buffer(0)` - the bow tie, a hole meeting its shell once halved -
      where the pyramid ends here (`tests/spatial.rs`))
- [x] `-features`: 2-D shape features (informational, as in the reference)
      (`spatial/features.rs`, the reference's `Gen2DFeatures` and `MajorMinor`, for a polygon or a
      multi-polygon, in the default graph. On the polygon: JTS's area and length - its `Math.hypot`,
      fdlibm's, ported: the platform's differed in the last bit on 11,785 of 200,000 pairs - the ratios,
      the hull's diameter, the centroid and half axes of the second moments written as `%.4f` writes
      them: the reference's to the bit. On pixels, the polygon as Java2D fills it - fitted on 400 random
      polygons, a pixel lit whose top left corner is inside, no snapping: on `testdata/spatial/geo.trig`
      every feature is the reference's; on 300 random polygons the pixel surface and the PCA axes are
      within 1.9%, a pixel fewer lit there along an edge, Java2D stepping it in fixed point.
      `tests/spatial.rs`)
- [x] **Gate:** the Hilbert cell quads of a geometry fixture equal the reference's
      (`tests/spatial.rs`: `testdata/spatial/geo.trig`, 35 geometries - every kind, nested collections,
      Z and M, the old JTS forms, negative space and past 2^31, a CRS, the ones JTS refuses - and the
      reference's store of it built with `-spatial`: its 255 cells are ours, line for line)
- [x] **Gate:** `geof:sfIntersects` answers equal the reference's on a geometry fixture
      (the reference's endpoint's answers to 15 queries of `testdata/spatial/sf.rq` - holes, boundaries,
      negative space, a CRS that matches and one that does not, the bow tie, the region as the first
      argument, `GRAPH ?g` - are ours, over our store seeded and over one without the index)

## Phase 15 - Remote stores and the endpoint

- [x] Range reads over HTTP: block cache, read-ahead, retries, validators (`ETag`, `Last-Modified`),
      for an `.h5` file and for a `.zarr` directory store
      (`remote/`, the reference's `HTTPSeekableByteChannel` and `BG.getBeakGraph(URI)`: an HTTP/1.1
      client on the standard library; 128 KiB blocks in an LRU cache of 256 a store shares; eight in one
      request after two misses in a row; five attempts, backing off or as `Retry-After` asks; the size by
      HEAD, else a one-byte range; the validator pinned and sent as `If-Range`, a changed size, ETag or
      answer an error; redirects followed when an object is first asked, a 403 or 404 at their end sent
      back to the original once; a Zarr chunk asked nothing until it is read, a 404 at it zeros when its
      fill is. The HDF5 reader reads its metadata by ranges into pieces kept for the read, a dataset is a
      region read as it is used; a Zarr store needs its consolidated metadata; a `.zip` is refused, as the
      reference refuses it. The URL, without its query, is the store's base. A block that cannot be read
      after every attempt is an error: the readers take values without a `Result`, so the failure
      unwinds, carrying the error, to `remote::caught` at each entry point that returns one - opening a
      store, a query and each of its results, `quads_matching`, `count`, the exports - and is that
      `Err` (a query's last result); the panic hook is kept quiet for it. So are the id-level calls:
      `count_ids`, `distinct_subjects` and `distinct_predicates` return a `Result`, `quad_ids`,
      `graph_ids` and the other iterators of ids yield one (`Checked`, the error the last item), and
      the dictionary's readers catch it; the index's readers are the crate's own, and only the bit
      structures under them still unwind. `-src http://...` for `-query` and `-export`. `tests/remote.rs`: every
      container from our endpoint, the same exports as local; retries, redirects, a server without
      ranges, a store replaced while it is read and one whose server stops answering, each an error)
- [x] `https:` without a C library, behind a feature
      (feature `https`, on in the command line where it builds: rustls 0.23, TLS 1.2 and 1.3, on
      graviola's cryptography - pure Rust with its own assembly, no C compiler, x86_64 and aarch64 with
      AES and AVX2 or their kin, a clear error on a CPU without - the server's certificate checked
      against Mozilla's roots (`webpki-roots`), the PEM file `SSL_CERT_FILE` names and
      `remote::http::trust`; the handshake made as the connection opens, so a certificate refused is an
      error at once, never tried again; connections kept per scheme, host and port. `tests/https.rs`: a
      TLS server of the test's own with throwaway credentials (`testdata/tls`), its certificate refused
      until its CA is trusted, then a store read in place exporting what its local copy exports)
- [x] `-endpoint <store>`: SPARQL 1.1 Protocol at `/rdf`, read-only, `-port`, `-base`, `-timeout`,
      dataset parameters, a query page at `/sparql`
      (`endpoint/`, feature `endpoint`, on an HTTP/1.1 server of its own over the standard library: a
      thread a connection, persistent connections, request bodies by length or in chunks up to 1 MiB,
      IPv6 and IPv4. `service.rs` is the reference's `BGSparqlService`: GET, form and direct POST,
      `default-graph-uri`/`named-graph-uri`, the format by its substring tests of `Accept` - XML when
      nothing matches - relative IRIs resolved against the live base plus `rdf` (`Forwarded` and
      `X-Forwarded-*` honoured, `-base` over both), an answer held back for 16 KiB so a failure there is
      a status, streamed in chunks past that and cut off by a failure, JSON-LD and RDF/XML held whole to
      a million triples and refused for triple terms; errors as Jetty writes them, HTML or text as
      `Accept` allows. `-timeout` throws spareval's cancellation token: 503, or a cut-off transfer once
      streaming. `CONSTRUCT` builds its triples as Jena's `TemplateLib` does - each solution's in the
      template's order, a triple two solutions make given twice - and `DESCRIBE` gives Jena's order:
      the resources in the order of a `java.util.HashSet`, each one's closure depth first, the
      statements as Jena's `GraphMemFast` gives them back. JSON-LD is the reference's to the byte
      (`export::write_graph_jsonld`: Jena's `GraphMemValue` order, Titanium compaction against the
      query's prefixes in `java.util.HashMap` order, the empty prefix as `@vocab`, the context last;
      16 of 17 probes the same, the other one's blank nodes Jena's random labels), and so is a data
      resource's description. Turtle is the reference's to the byte too (`export::write_turtle_stream`:
      Jena's streaming blocks writer, given the query's prefixes first, as `PREFIX` lines in the order
      Jena gives them back, and its prefix map, a namespace's prefix before the first that starts the
      IRI, a prefixed name only where both parts pass `NodeFormatterTTL`'s test, `rdf:type` written `a`
      unless a prefix names the RDF namespace). A template's triples come in the order Jena's parser
      gives them (`syntax::template_order`: a triple, then what its `[ ... ]` or `( ... )` holds, then
      its annotations). RDF/XML is the reference's to the byte too (`export::write_graph_rdfxml`: Jena's
      pretty writer, `RDFXML_Abbrev`, its `Unparser` and `BaseXMLWriter`, step for step - the subjects in
      `Unparser.listSubjects`' stages (the OWL and RDFS "pleasing" types, what is no object, what is on a
      cycle, the rest), each out of a `java.util.HashSet` of nodes; typed nodes, blank nodes nested as
      `rdf:parseType="Resource"` or as nodes, lists as `rdf:parseType="Collection"`, `rdf:_n` as `rdf:li`;
      every query prefix declared, `j.0`, `j.1`, ... by a `HashSet`'s order, in a `HashMap`'s order; Jena's
      XML 1.0 and 1.1 name tables and IRI splits (`export/xmlchar.rs`, generated from its source); lines
      broken at 60 columns of UTF-16 units and ended with Java's `line.separator`; what it throws on a bare
      500, as the reference sends it). `tests/graph_answers.rs`: 41 answers in N-Triples, Turtle, JSON-LD
      but where Jena's random blank labels order it, and RDF/XML but where they do; and 15 more in RDF/XML
      over a store of what the pretty writer treats apart (`testdata/sparql/graphs/rdfxml`). Where it
      differs: results in JSON, XML and TSV are written as sparesults writes them (CSV as Jena does,
      since 2026-12-22) - compact, blank nodes by their stored labels - where Jena pretty-prints
      JSON and XML and labels blank nodes `b0`, `b1`, ... in each answer (`_:B` and the stored label in
      TSV, which the v7 reference answers as the v6 build did not), and compared by their terms. The
      query page is the reference's YASGUI (2026-12-14, `endpoint/page.rs`, `assets/sparql`): its files
      served as it serves them, byte for byte - `@zazuko/yasgui` 4.3.2 with BeakGraph's edits, its
      page and logo - and the bundle's licences beside them (`THIRD-PARTY-NOTICES.md`, and
      `yasgui.min.js.LICENSE.txt`, which the bundle names and the reference leaves out). `Accept: application/ld+json;profile=user-profile` frames a graph
      answer as the reference's `ProfileInterceptorFilter` does (2026-12-14): the request answered as for
      plain JSON-LD, held, and a JSON-LD answer that succeeded framed with its one constant frame, a
      `geo:FeatureCollection` with `title` and `publisher` terms, by a port of Titanium 1.7.0's
      `JsonLd.frame` (`rdf/jsonld/frame.rs`: `FramingProcessor`, `Framing`, `FrameMatcher`, `Frame`,
      `ValuePatternMatcher`, and the whole compaction - `Compaction`, `UriCompaction`, `ValueCompaction`,
      the inverse context - but for what no frame of the reference's holds: scoped contexts, `@nest`,
      reverse terms and map containers, `@reverse` frames, frame expansion). `graph_answers.rs`: the
      reference's framed answers to 12 queries over two stores of feature collections, byte for byte,
      from its own JSON-LD and through our store; `endpoint.rs`: by GET, a form and a direct POST.
      One of them, a join with `OPTIONAL`, comes in another order than Jena's: see Phase 13)
- [x] Reader pool, replaced stores reopened, result cache
      (an open store a file and base, shared by every request, reopened when its file's size or time
      changes, 64 kept; answers kept under the opening, the query spelled one way whatever its
      comments, spacing, keywords' case and variables' sigil - as the reference keys it, Jena's spelling
      of the query parsed; spargebra's names an aggregate's variable at random - the base and the
      format, never for `NOW()`,
      `RAND()`, `UUID()`, `STRUUID()`, `BNODE()` or `SERVICE`, 256 MiB in all and 32 MiB an answer by
      default, least used first; `X-BeakGraph-Cache: hit|miss|bypass`)
- [x] `-endpoint <dir>`: the directory as W3C LWS storage, every store answering SPARQL at its URL,
      `beakgraph.ttl.gz`
      (`lws.rs` and `meta.rs`, the reference's `LWSStorageServlet` and `LWSMetadataGenerator`: the model
      under its canonical base, cached gzipped and read back, refreshed when the tree's fingerprint
      differs - at start, every 30 s, and when a request names a file the snapshot lacks; hidden
      entries, the cache and names of fixed routes left out; containers in five representations and the
      LWS profile, five items a page with `Link` navigation, linksets, the storage description, ranges,
      If-Match/If-None-Match/If-(Un)Modified-Since, problem details, 405 for every write, Zarr keys,
      each store's SPARQL with its own URL as base, `/rdf` the metadata through spareval. Entity tags
      are computed as the reference computes them - SHA-256 of the same bytes - and come out equal.
      `tests/endpoint.rs`: both modes over HTTP; with `BEAKGRAPH_REF_JAR` the reference serves a copy of
      the same directory and 24 requests get the same statuses, media types, tags, links and bodies, and
      each reads the other's `beakgraph.ttl.gz` as current (by hand). Where it differs: `/rdf` withholds
      the `owl:sameAs` server paths (the defects); media types by extension are the reference's table,
      without the platform's own guesses past it. Turtle - a container's description, a resource's, the
      LWS profile, the `beakgraph.ttl.gz` cache - is the text of Jena's pretty writer, byte for byte
      (`export::write_turtle_pretty`: `TurtleWriter` on `TurtleShell`, its wide style - prefixes sorted
      and aligned, subjects in the model's `find` order, a subject's predicates `rdf:type` first, then the
      RDF and RDFS namespaces', then by IRI, literals then other objects as `,` lists, blank nodes one
      statement points at nested, lists as `( ... )`, Jena's columns - over the statements in the order
      the reference's generator adds them to its model; checked by hand against the reference serving
      the same directory, every container page, resource and the cache file the same, and by
      `tests/turtle_pretty.rs` on 8 graphs Jena's writer wrote - nested blank nodes, lists, a list two
      statements point at, a blank node none points at). A `Forwarded`
      header's `host` without a port keeps the request's port, as Jetty keeps it, where
      `X-Forwarded-Host` without one drops it)
- [x] **Gate:** the reference opens a store served by our endpoint's file routes, and ours one served
      by the reference's
      (`testdata/java/RemoteOpen.java`, the reference's `BG.getBeakGraph(URI)`, opens an HDF5 file by
      ranges and a Zarr store by keys from our endpoint and counts what ours counts; and this reader opens
      an HDF5 file and a Zarr store served by the reference's endpoint, and exports what their local
      copies export, byte for byte: `tests/endpoint.rs` and `tests/remote.rs` with `BEAKGRAPH_REF_JAR`)

## Phase 16 - Performance and hardening

- [x] Benchmarks for the read path: `select1`, run searches, `extract`, `locate`, pattern scans;
      compared with the reference's JMH figures on the same stores
      (`examples/bench.rs`, on the standard library as the fuzzer is: the operations of the reference's
      `BitPackedBufferBench`, `SelectBench`, `DictionaryBench` and `QueryBench`, on its synthetic store -
      the very file its benchmarks build can be given. Its JMH jar builds offline here, and both ran on
      one machine against that file (ns, µs or ms an operation, ours before the caches / after / the
      reference's): bit-packed random get 5.0-6.6 / 4.5-6.1 / 3.5-5.1 ns; `select1` with the directory
      105 / 90 / 56 ns, without it 58 / 50 / 3,516 ns; locate an entity 8.8 µs / 40 ns / 18 ns, a miss
      12 µs / 50 ns / 8 ns; extract an entity 901 / 65 / 72 ns; point lookup 102 / 12 / 4 µs; star join
      2.7 ms / 20 µs / 5 µs; chain join 2.3 ms / 102 µs / 52 µs; range filter 562 / 171 / 41 µs; predicate
      scan 71 / 24 / 11 ms; `GRAPH ?g` scan 16 / 5.4 / 1.3 ms; `DISTINCT ?s` 33 / 27 / 2.1 ms; full scan
      in SPARQL 242 / 145 / 50 ms, by `find` 110 / 91 / 9.8 ms. Then terms holding `Arc<str>`, the scans
      inside one guard of remote reads: `find` 80 ms (49 ms without hashing the terms), building the store
      of 5.4 M triples 10.1 s to 7.9 s. Measured since, per full scan of 600,000 terms: reading the
      quads 8 ms, decoding the terms 44 ms, making them `oxrdf`'s 36 ms, the cache of terms decoded last
      20 ms - it copied every term it kept: a term is kept now when it is asked for again, 146 to 137 ms.
      Answering the scan without spareval saved 4% more and was not kept. What is left is the terms
      going out as `oxrdf`'s, each its own `String`s, and its `DISTINCT` hashing them)
- [x] Caches of the reference where they pay: decoded FCD blocks, located terms, id to term
      (`cache.rs`, a sharded CLOCK cache bounded by weight - a term 1, and 1 a 256 bytes of text, as the
      reference weighs: each dictionary keeps 65,536 located terms and 65,536 made terms an id space, each
      front-coded dictionary 4,096 blocks of short strings where it kept 8; and the query planner's counts
      - a predicate's rows, objects and distinct subjects, which it counted per query - are kept with the
      store, as the reference keeps its `PredicateFigures`)
- [x] Fuzzing of every reader that takes bytes it did not write: HDF5, Zarr in ZIP, the primitives,
      dictionary and indexes under them, the RDF parsers, SPARQL, the endpoint's requests, the client's
      responses, URLs. A damaged store is an error, never a panic or an unbounded allocation
      (`crates/beakgraph/examples/fuzz.rs`, on the standard library alone - `cargo fuzz` builds libFuzzer
      with a C++ compiler: seeds from `testdata/`, changed a few times over - bits, edge values in bytes
      and words, runs cut, copied or spliced in from another seed, each target's tokens - given to the
      reader in the process on a deep stack; a panic's input written out, one that runs past a time
      limit too, one that takes the process down (an allocation past 2 GiB is refused, so it aborts) left
      as the input in progress. `--replay` runs one again; `testdata/fuzz/<target>/` keeps the inputs
      that once made a reader panic, run first every time. `cargo ci` runs 400 inputs a target from a
      fixed seed. Found and fixed: a rank directory whose first count is not 0 (`select1` subtracted
      below zero), an object header chunk size past what an address holds, a fractal heap row whose
      block size passes 64 bits; and by reading the parsers for the fuzzer, a request target cut inside
      a character, and a chunk size near 2^64 in the endpoint's and the client's chunked bodies)
- [x] A better zstd encoder if stores come out much larger than the reference's
      (measured: 29 MB against the reference's 25 MB on 1,000,000 quads with long literals; `ruzstd` has
      only its fastest level. `bits/zstd.rs`, a compressor for small frames: the content size in the
      header, raw, run or compressed blocks, literals raw, a run or Huffman-coded, sequences with the
      predefined tables or a run - what costs no table to describe - hash chains and lazy matching. The
      same store is 25.6 MB, as fast to build; every frame decodes with ruzstd, and the reference's own
      decoder (aircompressor) read 3,000 frames of real strings back exactly; fuzzed, compressed and
      decoded again)
- [x] zstd through Multara (D6), and `-zstd-level` (`BuildOptions::zstd_level`): on 900,000 statements
      with long literals the dictionaries are 49.3 MB where `bits/zstd.rs` made 60.4 MB (the store 65 MB,
      was 76), level 19 48.5 MB; builds take the same time on 1 to 32 threads, on Linux and Windows (no
      heap that is given back and taken again); an export, which decodes every fragment, takes half the
      time (Linux 14.7 s to 7.0 s, Windows 27 s to 11-15 s). Every level exports the same statements, with
      either decoder, and the reference's `-verify -deep` passes on stores of levels 1 and 19
- [x] JSON-LD: a property with very many values costs the square of their number (each new value is
      compared with those before it, as Titanium does: 30,000 values take 8 s here, 18 s there); and each
      IRI of each statement is parsed again as a `java.net.URI` and resolved again as Jena resolves
      (past 32 values a property's are found by a hash that agrees with JSON-LD's equality - a number
      by its digits and scale, an object's members in any order: 30,000 IRIs, 30,000 strings and 3,000
      objects 43 s to 0.97 s; and each name of a document is made a term once: 240,000 quads of
      relative IRIs 2.8 s to 1.65 s. The same stores)
- [x] `unsafe` kept to the memory mapping, and audited
      (`#![deny(unsafe_code)]` in the library, allowed on the two mappings alone - the store read,
      `io.rs`, and the blank node labels' spill file, `labels.rs`; `forbid` in the command line and
      `xtask`. A region of a store was a raw pointer into its owner, the HDF5 reader's arena of remote
      reads handed out borrows of a growing vector: an offset into the owner and an append-only chain
      of `OnceCell`s now, as fast. The fuzzer's capped allocator, an example, keeps its own)
- [ ] The OKN registry's examples where Java is still faster (`COMPARISON.md`, asked again 2026-12-15
      late at night: Rust 206 s over the 108 both answer, Java 615 s; Java faster on 2, by 0.07 s in
      all; after the JSON writer and the parallel groups, 129 s; after the streamed answers and the
      split at a fast path's rows, 82 s; after a `MINUS` looked up as a `NOT EXISTS` and concatenations on ids, 73 s; after
      joined groups made for the rows they join and blocks cut by a cross product run apart, 49 s; after a token of its own a worker, 44 s; after groups over a cross product grouped on one side, groups from few rows split a row each and `SAMPLE` on ids, 34 s, Java
      faster on 1, `prokn/alzheimers_associated_genes`, by the run's order; after term caches of 1,048,576, 33.5 s,
      Java faster on none; after joins of groups found already and first patterns of one row split past, 29.1 s; after a fast path's rows sent to workers with each term once, 28.6 s): `sockg/location` (0.15 s, Java 0.10 s: a star of five triples per location, four
      `GROUP_CONCAT(DISTINCT ...)` and `strstarts(str(?s2), ...)` a row, two thirds of it spareval's
      grouping; 0.025 s since `GroupOnIds` takes `GROUP_CONCAT` of `STR`, `DISTINCT` or not, and
      `STRSTARTS(STR(?v), c)` filters, 2026-12-15) and
      `nasa-gesdisc-kg/count-publications-use-each-dataset` (12 ms, Java 10 ms). Faster than Java now
      but with more to take: `sockg/avg_soc_stock_by_state` (2.0 s, Java 2.8 s: the samples of a unit
      looked up and then checked for a date and a type, 2 million lookups for 92,000 rows; the unit's
      run of samples is no shorter than the date's, so intersecting the sorted subject runs would save
      little); `sockg/soc_stock` and `sock_stock_for_treatmnent_id` (0.39 s, Java 0.41 s: the filter
      after the units' triples cuts the pattern there, so it begins with all 3,863 units and 288,308
      samples where the bound treatment would give one; ordered whole by the counts in a sorted query
      it takes 0.35 s, but `spoke-genelab/...-osd48` then took 17.8 s for 0.84 s - tried 2026-12-15 and
      taken out: an order of the whole that beats the pieces' needs a check of the two estimates, and
      estimates that see a reified graph's fan-outs);
      `spoke-genelab/spaceflight-vs-ground-control-60day-deg` (9.7 s, Java 12.4 s: both built the right
      side of its `MINUS`, 7 million lookups, for a left side of a few rows; 0.25 s since its `MINUS` is a
      `FILTER NOT EXISTS` checked once a row of the left, where the two have the same rows in spareval - a
      variable bound in every row of both sides, each of the left's that the right names bound by it -
      2026-12-15). Done 2026-12-15, each as the reference
      does it: a join decided before a filter is placed into its side (the sockg two, 86 s to 21 s); a read of several graphs
      only in those that hold its predicate and object (the sawgraph hydrology two, 62 s to 5 s and
      38 s to 2.6 s); `MIN` and `MAX` of dates of one kind on ids in `GroupOnIds`
      (`scales/booking-to-hearing`, 261 s to 19 s). And where the answer and its order are kept but
      the reference's way of getting them is not: a check looked up as soon as its variables are set
      (PFAS, 77 s to 46 s); a query's dates read once (`scales/jail-population`, 29 s to 16 s) and a
      triple checked for a match where only its match matters (16 s to 4 s); a join hashed where the
      answer is sorted and the counts say so (`prokn/lincs_kinase_perturbations`, 112 s to 45 s); the
      endpoint's answers written through a buffer (2.2 GB, 46 s to 33 s); a query split among workers
      (PFAS 7 s, lincs 20 s, jail-population 0.5 s), its first pattern's rows counted with the values a
      `VALUES` before it sets. And a fault: the dictionaries' cache dropped each new entry once full,
      so a small query after large ones read its blocks again every time (alzheimers 0.42 s to 0.097 s).
      Then less of the index read a lookup - a graph's first-level run kept by each thread, `select1`
      narrowed by samples of the superblock counts (soc_stock 0.51 s to 0.39 s, PFAS 6.6 s to 4.4 s) -
      and a grouped or sorted subquery before triples run once, its rows kept for the planner's looks
      and the query (avg_soc_stock_by_state 4.0 s to 2.0 s, booking-to-hearing 17 s to 13 s). A release build with fat LTO, one codegen unit
      and `x86-64-v4`, tried on 18 of the examples, was 1 to 2% faster: kept as it is. A cursor a
      thread keeps in each index, a lookup whose id is no smaller than the last one's starting where that
      one went (steps of 1, 2, 4, ... rows, a run a few rows on stepped to without `select1`), tried
      2026-12-16 on 14 of the examples: 2 to 10% faster on half of them, PFAS 4% slower, 1 to 2% in all -
      most lookups' ids do not come rising and near; not kept (`tests/lookups.rs`, which it passed, kept).
      Each worker's own cancellation token, 2026-12-16: spareval clones it at each lookup, and the workers'
      one shared token was a fifth of the sockg changes of SOC; 10 to 20% on the split queries.
- [x] Aggregates split among workers beyond `GroupOnIds`'s shapes (2026-12-15): a group that runs
      once takes its rows from workers, in one thread's order, aggregated by `spareval` on the
      thread that asked (`parallel::group`; the sockg changes of SOC 15.7 s to 5.2 s).
- [x] An answer not sorted after streamed from the workers rather than gathered whole
      (`BeakGraph::evaluate_then`: the workers write JSON, scoped to the call; the ontology answers
      15 s and 23 s to 3.4 s and 5.0 s), and a sequence after a group of many rows split at the
      group's rows (`scales/case-duration` 16 s to 3.9 s), 2026-12-15.
- [x] A grouped subquery joined on all its keys with a block that binds them: only the groups the
      block's rows join, made on ids from the values one key takes there (`group::seeded`; counts, `MIN`
      and `MAX` only, which no order of the rows changes). `scales/booking-to-hearing` 12.3 s to 3.3 s
      (91,601 of 4.4 million cases, 2.2 of 23 million rows), 2026-12-15.
- [x] A group over a cross product whose aggregates read one part, and give the same value however
      many times a row comes (`MIN`, `MAX`, `COUNT(DISTINCT ...)`): that part grouped on its own keys,
      joined with the distinct keys of the others (`sparql/product.rs`). The sockg changes of SOC 3.9 s
      to 1.2 s (2,840 samples by the irrigation of 774 treatments, 2.2 million rows for 18 groups),
      2026-12-16. Their heavy subquery, asked twice, takes 0.33 s: run once, not worth it.
- [x] A group whose first pattern has fewer than 256 rows, each of which may lead to many: run on its
      own first, for 20 ms, its groups kept where it gets through them (20,000 at the most), and
      split among workers a run each row of the first pattern where it does not (`parallel::Trial`;
      `sawgraph/samples_longchain_biota`, 15 PFAS and 334,296 observations of them on one thread, 2.6 s
      to 0.63 s), 2026-12-16. The trial before every group of fewer first rows than the runs (up to
      65,536) was tried: the sockg SOC groups, cut in runs of 32 at once before, 25 to 50% slower; not kept.
      The trial first kept the group's rows, made into terms and back: 0.3 to 0.8 ms more on the sockg
      groups of a few ms (`field_location`, `who_works_agcros`); its groups kept, and one thread
      watching every pattern run on its own for its time limit rather than a thread started for each,
      0.1 to 0.2 ms.
- [x] `SAMPLE` on ids in `GroupOnIds`: the first value in the rows' order, as stored (not with an
      `OPTIONAL`, nor in a seeded group, whose rows come in another order); and `MIN` and `MAX` of dates
      and date-times mixed, which Jena orders by their value spaces first - only two kinds of one space,
      with a timezone and without, are left to the evaluator. `sockg/avg_temp_increase` 5.4 s to 2.5 s:
      its subquery's 856 groups, aggregated on one thread from the workers' rows, 2.95 s to 0.17 s,
      2026-12-16.
- [x] Term caches of 1,048,576 rather than the reference's 65,536 (2026-12-16). Ours keeps what came
      last, the reference's admits by how often a term is asked for; a query that writes more terms than
      it holds found none kept on its next run: `prokn/list_diseases` (54,291 diseases and their labels,
      all object ids) 0.45 s to 0.17 s, `prokn/alzheimers_associated_genes` after the examples before it
      in the full run 0.22 s to 0.086 s (its filter reads every disease's label; 0.07 s on a fresh
      endpoint). The endpoint's own memory after every example once, 1.47 GB to 1.67 GB. Still decoded
      each time a term is not kept: a label of 64 bytes or more is a zstd frame of its own, and building
      its Huffman and FSE tables was half of `list_diseases`'s time.
- [x] A join of groups found already (fast paths' rows, given to every worker whole) split at the
      first pattern of its other side, where `spareval` builds the groups and probes them with that
      side, its rows in their order - its optimizer picks the sides by its own estimates, and is run
      to see (`parallel::split_in_order`, `sparopt` a dependency now); first patterns of one row each
      bound as a `VALUES` of it, the query split at the next. `scales/booking-to-hearing` 3.1 s to
      1.06 s (a `DISTINCT` over 418,618 rows joined with 95,054 groups, one thread's), and
      `sockg/avg_temp_increase` 2.5 s to 0.83 s (the one parameter labelled `air_temp_degc`, then
      132,762 measurements of it, grouped on one thread), 2026-12-16.
- [x] A fast path's rows given to workers with each term made once, not once a row (its unit, a
      count), and a group's rows counted, not made, to find the runs: `scales/case-duration` (2.2
      million groups, sent to the workers from the thread that asked) 3.7 s to 3.1 s, 2026-12-16.
      `scales/drug-demographics`, which reads no fast path, 0.54 s to 0.60 s in the same build: the
      index's word reads inlined otherwise (`Data::u64_be`, the same profile). Left: putting the
      workers' 2.2 million groups together (a quarter of that thread; reserving room in the map and
      taking the first part whole gained nothing) - split by key among threads, the order put back
      after.
- [ ] A `UNION` or `GRAPH` above the first pattern, and a group in a `GRAPH` or once a row
      (`sparql/parallel.rs` leaves them to one thread); a streamed answer in XML, CSV or TSV, and one
      with a `DISTINCT` or `OFFSET` at the top; `prokn/lincs_kinase_perturbations` (16 s; 2.2 s
      since a block cut by a cross product, the answer's order free, runs each part once, hash-joined -
      it looked its 248,928 compounds up again for each of 68 perturbations, 2026-12-15).
- [x] Build and test on Linux and Windows. 2026-12-24: the checks run on Linux (WSL), and the whole suite was run
      on Windows for the first time: 490 passed and 6 failed. Answers an endpoint gave before it had the whole
      request were lost there (below); a test wrote to a store that was still mapped, one gave a client too little
      time under load, and two wrote the same file at once (`tests/sequences.rs`, seen only when run again). Of the
      final tree 499 pass there and none fails, 503 on Linux
- [ ] Build and test on macOS, for which there is no machine here; a `wasm32` build of the read path. Tried
      2026-12-24 for `wasm32-wasip2`: it stops in Multara, whose `multara-io` has no files there (`FileSource`,
      `Folder`), which `multara-hdf5` and `multara-zarr` name whatever the target

## Phase 17 - Documentation and release

- [x] `README.md`: building, the CLI, the library API, what is and is not implemented
- [x] rustdoc for the public API, with examples that run as tests
      (every public item documented - `cargo ci doc` denies a missing doc; examples run on the
      reference's Appendix A store: reading, building, opening each container, terms, SPARQL,
      `sfIntersects`)
- [x] `docs/COMPATIBILITY.md`: the matrix of format versions and features, read and written, and how
      each line is tested against the reference
- [x] `CHANGELOG.md`
- [ ] Publish `beakgraph` and `beakgraph-cli` on crates.io
      (ready but for the publishing: `cargo package --workspace --exclude xtask --offline` packages
      both and builds each from its package - `beakgraph` 115 files, 3.4 MiB compressed (the query
      page's YASGUI most of it), without
      `tests/`, whose fixtures stay in the repository; `repository` set, so crates.io resolves the
      README's relative links; the license in each crate; docs.rs with every feature. They need Rust
      1.97 (D10). Not checked offline: whether the names are free. Waits for Multara, a dependency by its path
      here, to be published first)

## Phase 18 - What the review of 2026-12-22 found

What looked wrong on reading was tried on a release build of `7012dec`; what was read and not tried says
"by the code". In each group the items that matter most come first.

**Wrong answers**

- [x] A count or a group over a nested group counted rows that are not there (`sparql/group.rs`,
      `Block::of`, which made one flat block of both sides of a join). With `:x :p 5 . :y :q :x . :y :r 7`,
      `SELECT (COUNT(*) AS ?n) { ?x :p ?c { ?y :q ?x OPTIONAL { ?y :r ?c } } }` answered 1 and so did
      `{ ?x :p ?c { ?y :q ?x FILTER(?c < 9) } }`; both are 0, as the reference has them. 2026-12-22: each
      side of a join is a block of its own, and the plan is refused where a filter or an `OPTIONAL` of
      one names a variable that only the other binds - of the left side as of the right, which had the same
      fault (`tests/sparql_plans.rs`). A nested group that names only its own is counted on ids as before
- [x] `SEQ` of more than 64 variables gave internal terms for the first ones (`sparql/stored.rs`,
      `HOLD`): of 70, six elements were `"1"^^<urn:x-beakgraph:kept>` to `"6"^^...`, with no error.
      2026-12-22: each argument has a place of its own to keep its term in, so neither how many there are
      nor what is evaluated between two of them matters (`tests/sparql_array.rs`)
- [x] CSV: an IRI with a comma or a quote was not quoted (`sparql/results.rs`, `csv_term`):
      `http://e/Paris,_Texas` was two columns. 2026-12-22: every value is written as the reference's
      endpoint writes it, checked against its answers: a triple term as TSV spells it, in one field
      (its parts were quoted one by one), and an empty string as `""`, which an unbound value is not
- [x] `-spatial` and `-features` reported the derived quads as read: 3 quads "Converted (54 quads)".
      2026-12-22: `Converted::source_quads` is the store's `numQuads`, on both engines (`tests/spatial.rs`)
- [x] A literal written in the query is not kept as written in a `SEQ`: `SEQ("0"^^xsd:int,
      "01"^^xsd:integer, "1.50"^^xsd:decimal)` gives `"0"^^xsd:integer`, `"1"^^xsd:integer` and
      `"1.5"^^xsd:decimal`, where the reference keeps all three. Only variables are given to `KEEP`
      (`sparql/stored.rs`, `seq_arguments`); found while fixing the 64 above. 2026-12-23: a literal
      `spareval` would keep by its value is given to it as text, under a datatype of our own that says
      which, and put back where the sequence is made (`sparql/stored.rs`, `WRITTEN`); so are those in the
      branches of an `IF` or a `COALESCE`, a cast's argument and the object of a triple term, which lost
      them too. 29 of 34 such queries answer as the reference; the rest is below
- [x] A term's written form is lost elsewhere. Found 2026-12-23 beside the one above, the same before; the
      reference's answer after ours: `SELECT (+1 AS ?x)` `"1"`, `"+1"`; `-01` `"-1"`, `"-01"`; `+01.50`
      `"01.50"`, `"+01.50"` (in a `SEQ` too); `STRDT("01", xsd:integer)` `"1"`, `"01"`;
      `xsd:string("01"^^xsd:integer)` and `STR(IF(true, "01"^^xsd:integer, 1))` `"1"`, `"01"`;
      `DATATYPE(IF(true, ?x, 1))` with `?x` an `xsd:int`, and `DATATYPE(SEQ("01"^^xsd:int)[1])`,
      `xsd:integer`, `xsd:int`; `OBJECT(TRIPLE(:a, :p, "01"^^xsd:integer))` `"1"`, `"01"`. 2026-12-23:
      where the term counts and not its value - what a `BIND`, a `SELECT` or a `GROUP BY` gives, and what
      `STR`, `DATATYPE`, `xsd:string`, `sameTerm`, `SEQ`, `MIN`, `MAX`, `SAMPLE` and `SUM` are given - an
      expression is made to give a stand-in of the term it is, put back where it is read
      (`sparql/stored.rs`, `Rewriter::kept`). A sign right before a number is the number's
      (`sparql/syntax.rs`, `signed_numbers`). Found and mended on the way, each by the reference's answers:
      `MIN(?v + 0)` and `SUM(?v + 0)` gave `?v`'s own form; `STR(1e0 + 1)` was `"2"` for `"2.0e0"`;
      `STR(1/3)` and `SEQ(1/3)` had 18 digits for 24; a cast within a cast lost its form;
      `xsd:integer(1e30)` and a decimal of more digits than `spareval` holds had no value, and
      `xsd:decimal(-1.9e0)` was `-1.899999999999999911`; `xsd:boolean(" 1")` was true and
      `xsd:boolean("1"@en)` nothing; `xsd:time` of a date-time dropped the zeros of its seconds; a date
      made by `STRDT` or `NOW` was not compared by Jena's rules (false, where a timezone only one of the two
      has leaves it open). `testdata/sparql/terms.rq` (`tests/sparql.rs`): 209 queries answered as the
      reference answers them, but for 16 that say why not
- [x] A triple term made in a query with a sequence as its object, `BIND(<<( :a :t ?x )>> AS ?t)` or
      `TRIPLE(:a, :t, ?x)`, answers with an internal name, `"..."^^<urn:x-beakgraph:sequence-value>`. Found
      2026-12-23, the same before; so did `MAX` and `MIN` of sequences made in the query, or an HTTP 400.
      2026-12-23: a sequence in a triple term is spelled out in what a query binds, so that equal ones are
      one node to `DISTINCT`, `GROUP BY` and a join, and is a sequence again in an expression
      (`sparql/seq.rs`, `Values::term` and `value`). `STR` of such a triple term is Jena's, `isLiteral` of
      a sequence is false, `STR`, `LANG`, `DATATYPE` and `xsd:string` of one an error
- [x] `REGEX` and `REPLACE` read a pattern as Rust's `regex` does, the reference as Java's. Found 2026-12-23,
      the same before: `c$` before a last line end is true there and false here; `\w`, `\d` and `\s` are ASCII
      there and all of Unicode here (`é`, `٣`, a no-break space), `\b` with them; `.` takes a `\r` or a U+0085
      here only; back-references, look-ahead and `\Q...\E` work there and are errors here. 2026-12-24: decided.
      What XPath says is kept, from which SPARQL has them: `\w`, `\d` and `\b` are of all of Unicode, and `$` is
      the very end. `\s` is the white space of ASCII and `.` no line feed and no carriage return, as XPath and
      Java agree. All that Java alone has is taken as Java has it (`sparql/pattern.rs`): look-around,
      back-references, atomic groups and possessive quantifiers by `fancy-regex`, `\Q...\E`, `\h`, `\R`, `\Z`,
      `\p{Punct}` and the like made into what `regex` has, which still runs every pattern it can, as fast as
      before. 10,470 patterns, texts and flags are answered as Java answers them (`testdata/java/Regex.java`). A
      pattern that goes back more than 20 million times on one text ends the query with an error, a second or
      two
- [ ] What is left of the patterns, found with 400,000 made at random, of which 6,100 differ. All but some 750
      of them are a quantifier on something of no width, `(?=a)+`, which `fancy-regex` does not take: an error
      of the query that says so. The rest are oddities: what a group holds after a last turn that matched
      nothing, `{1,2}` with nothing before it under the flag `x`, a back-reference to a group not yet set within
      a repeated one. Found 2026-12-24
- [x] Two sequences are the same by `=` if their elements are equal in value here, if they are the same
      terms there: `SEQ(1.0) = SEQ(1)` is true here, false there. Found 2026-12-23, the same before.
      2026-12-23: only if they are the same terms, in a triple term too (`sparql/seq.rs`, `equal`). Worse, and
      found on the way: a sequence and any other value were an error to `=`, where they are unequal, so
      `FILTER(?x != 1)`, `NOT IN` and `!(?x = 1)` dropped every row whose value is a sequence. They keep
      them now
- [x] `?x IN (SEQ(1, 2, 3))`, `1 IN (?x)` with a sequence `?x`, and `IN` with a triple term that holds one are
      errors here, true or false there. Found 2026-12-23, the same before. 2026-12-23: as `=` has it, item by
      item (`sparql/array.rs`, `one_of`); in `x IN s` what cannot be compared with `x` is not equal to it
- [x] Sequences come in another order: here the store's (SPEC §7.6b), by their elements' values, there by their
      lexical forms (`NodeCmp.compareRDFTerms`): `ORDER BY`, `MIN` and `MAX` have `SEQ(9)` before `SEQ(10)`, the
      reference after it. Which is meant is the specification's to say. Found 2026-12-23. 2026-12-24: decided,
      ours stays. The reference's own design says so (`RDFARRY.md`, D3 and §3.3): two sequences compare element
      by element as terms do, and the order of the ids is the one of `ORDER BY`. The reference's `ORDER BY` is a
      defect of it, listed below
- [x] `DISTINCT` in an aggregate: over `"01"^^xsd:integer`, `1`, `"1"^^xsd:int`, `1.0` and `1.00`,
      `SUM(DISTINCT ?v)` is 2.0 here and 5.0 there, `GROUP_CONCAT(DISTINCT ?v)` `01 1 1.0 1.00` and
      `01 1 1 1.0 1.00`, `COUNT(DISTINCT STRDT(STR(?v), xsd:integer))` 3 and 4: values or strings are told
      apart here, terms there. `COUNT(DISTINCT ?v)` is the same. Found 2026-12-23, the same before.
      2026-12-23: terms are told apart, in every aggregate (`sparql/stored.rs`, `Distinct`;
      `sparql/numeric.rs`, `Total`; `sparql/group.rs`, `Once`). 300,000 rows of 100,000 numbers take 0.3 s
      for 0.2 s in `SUM(DISTINCT ?v)`
- [x] `COUNT(expr)` had no value when `expr` was an error in one row of the group, where the reference counts
      the others: `COUNT(1/?x)` with a 0 among them. It was held a known difference (`sq.rq`). Found
      2026-12-23, the same before; so is it now
- [x] Casts the reference has and this does not: to the types derived from `xsd:integer` (`xsd:int("01")`,
      `xsd:long(?x)`), refused, 400; and from one duration type to another where something is lost
      (`xsd:dayTimeDuration("P1Y2M3DT4H"^^xsd:duration)` is `P3DT4H` there, no value here) or by its form
      (`PT60M` stays, `PT1H` here). Of a date-time, `xsd:date` has `-00:00` as `Z`, and `24:00:00` on the
      next day, there on the same. Found 2026-12-23, the same before. 2026-12-23: as there, but for `xsd:anyURI`
      (below) and four kept on purpose (`testdata/sparql/values.rq`, `terms.rq`): NaN is false to `xsd:boolean`;
      true is no `xsd:negativeInteger`; an `xsd:dateTimeStamp` made an `xsd:dateTime` is one; a year before the
      first has four digits. `xsd:boolean(" 1")` was true in a `FILTER`, and is an error
- [x] Numbers past what `spareval` holds, an integer of 64 bits and a decimal of 18 digits after its point and
      some 20 before: `+`, `-`, `*`, `<`, `>`, `<=`, `>=`, `=` with another number, unary `-` and `ABS` of one have
      no value, `isNumeric` is false, a `FILTER` on one is an error; so has a result past 64 bits,
      `9223372036854775807 + 1` and `3000000000 * 4000000000`; and `CEIL`, `FLOOR` and `ROUND` of such a decimal.
      The reference has them all; `/`, `STR`, the same term, and `CEIL` and the like of an integer are right here.
      `0.1234567890123456789012 > 0` is such a comparison: a decimal need not be large. `ADD` and the like of
      `sparql/numeric.rs` are Jena's and do it, where a division is in the expression; everywhere, they must cost
      nothing where the native ones have a value and not hide `?v > 5` from the fast paths. Found 2026-12-23, the
      same before; 2026-12-24: this much, tried. 2026-12-24: as there (`sparql/wide.rs`,
      `testdata/sparql/wide.rq`): an operation is `spareval`'s where that has a value, and computed again by
      `numeric.rs` where it has none; a comparison of variables only once one such number was met. A stored
      decimal past 18 digits was rounded to them, so that `0.1234567890123456789012 =
      0.123456789012345679` was true of a stored one: no more, nor is a quotient, `1/3 >
      0.333333333333333333`. With it: `:a IN ()` and `"2020-01-01"^^xsd:date IN ()` are false and had no
      value; a stored `"300"^^xsd:byte` is no number; of a number and NaN `<`, `<=`, `>` and `>=` are false, as in
      XPath, and had no value (there NaN is greater than any). 990 expressions made at random over 27 such
      values, 302,000 answers, are the reference's, but for one it fails on, dividing by a zero it takes for
      none. Not taken over: `ROUND` of a double past a Java long, there the greatest long, and of a float past a
      Java int, there `2.1474836E9`; `SUBSTR` from a
      position past 64 bits, there an overflow. A product or a quotient of more than a million digits has no
      value: squared again and again, a number would fill the memory. An operator is evaluated in up to six for
      one, by what is wanted of it, and `sparql/depth.rs` counts it so
- [x] A constant out of the range of its datatype, `"300"^^xsd:byte` written in a query, is a number:
      `isNumeric` is true, `+ 1` is 301. A stored one is none, as in the reference (`numeric::read`); a constant
      goes to `spareval` without passing there. Found 2026-12-24, the same before. 2026-12-24: such a constant
      is read as a stored one is, and so is one `STRDT` makes (`sparql/wide.rs`): no number to `+`, `<`,
      `isNumeric`, `SUM` or a condition, still the term it is to `=`, `sameTerm`, `STR` and the casts
- [x] `xsd:double` of a float is one number where it is compared or computed with and another where it is given:
      `xsd:double("0.1"^^xsd:float)` is `"0.1"^^xsd:double`, as in the reference, which casts by the lexical
      form, but `= 0.1e0` is false of it, `spareval`'s cast being by the value (`stored.rs`, `cast_by_value`).
      To cast each `xsd:double(?v)` of a filter by the form would cost where no float is; only once one was met,
      as `wide::notice` does, would not. Found 2026-12-24, the same before. 2026-12-24: the cast is by the form
      wherever a float may be, which the store tells before the query runs (`Dictionary::may_hold`), so that a
      store without one pays nothing. The same fault, found on the way: `xsd:decimal(0.1e0) = 0.1` was false. A
      cast of a stored double to a decimal takes a microsecond more, 1.0 s for 0.7 s over 300,000 of them
- [x] TSV spells a number in a sequence in full, `("1"^^<http://www.w3.org/2001/XMLSchema#integer> ...)`,
      where it writes it `1` elsewhere and the reference `( 1 2 3 )`; CSV does so in a triple term's
      sequence. The same terms. Found 2026-12-23. 2026-12-23: both are the reference's, byte for byte, and
      so are the escapes within a sequence's strings in CSV (`sparql/results.rs`)
- [x] The fields of a date-time at `24:00:00` are the next day's: `DAY("2020-01-31T24:00:00"^^xsd:dateTime)`
      is 1 here, 31 there. Found 2026-12-23, the same before. 2026-12-24: kept on purpose. SPARQL has these
      functions from XPath, where 24:00:00 is 00:00:00 of the day after (F&O 3.1 §9.2). The cast
      `xsd:date("2020-01-31T24:00:00"^^xsd:dateTime)` is of the 31st, as there
- [x] `xsd:anyURI(?x)` is refused, 400; the reference casts to it. Found 2026-12-23, the same before.
      2026-12-24: as there, by Xerces' rules of a URI (`sparql/stored.rs`, `valid_uri`)
- [x] `YEAR` to `TZ` have no value of a `gYear`, `gYearMonth`, `gMonthDay`, `gDay`, `gMonth` or a duration,
      where the reference has their fields. Found 2026-12-24, the same before, and as there since
      (`sparql/stored.rs`, `field`). A date-time's cost what they did; `?s ?p ?v FILTER(YEAR(?v) = 2020)` over
      1.2 M values, most without a year, 1.0 s for 0.75 s. `TZ`, `TIMEZONE` and `SECONDS` of an IRI are HTTP
      500 there, no value here
- [x] To decide: a field is written as its number is, `MONTH` `5` and `SECONDS` `30.0`, where the reference
      gives the literal's own digits, `"05"^^xsd:integer` and `"30"^^xsd:decimal`. The same values, but
      `CONCAT(STR(YEAR(?d)), "-", STR(MONTH(?d)))` is `2020-5` here, `2020-05` there. Found 2026-12-24.
      2026-12-24: decided, it stays `5`, the number, as XPath has it
- [x] Durations and times computed otherwise than there, none of it SPARQL's to say: a sum is in its least form,
      `PT2H` for `PT1H60M`, and one date-time less another a `dayTimeDuration`, there an `xsd:duration`,
      `P1DT1H0M0.000S` - the same values; a duration times or over a number, and a time and a
      `yearMonthDuration`, have no value here; many sums of two signs or of years and hours, and `-` of a
      duration, have none there. Found 2026-12-24. 2026-12-24: decided, the spelling and the datatypes stay. A
      `dayTimeDuration` times a number, a duration over a number and one duration over another have a value now,
      as there, but exact and in the datatype the duration had: `"P1D"^^xsd:dayTimeDuration * 0.5` is `PT12H`, a
      `dayTimeDuration`, there `P0DT12H`, an `xsd:duration`. The reference answers HTTP 500 where a quotient
      does not end (`/ 3`), a number is 0, INF or NaN, or half a month is left, leaves out the sign and the
      parts of a second of what one duration is of another, and has no value for a float. How a duration is
      spelled matters to it: it has `"P1Y2D"^^xsd:duration` greater than its own `P0Y0D`, and undecided against
      `PT0S`, as here
- [x] `"a" + "b"` of two strings is `"ab"` there and has no value here. SPARQL 1.1 has no such `+`. Found
      2026-12-24, the same before. 2026-12-24: decided, `"ab"`, as there: SPARQL 1.1 §17.3.1 lets an
      implementation add an operator where there would be a type error. What is compared with it, `IN` and a
      condition too (`sparql/wide.rs`, `joins`; `sparql/numeric.rs`, `joined`). Two tests of the W3C's suite,
      `plus-1-corrected` and `plus-2-corrected`, want no value, and passed before
- [x] The effective boolean value of a string with a language, `FILTER("a"@en)` and `!"a"@en`, is an error here
      and that of the string there. SPARQL 1.1 §17.2.2 means the string: a plain literal had a language or not.
      Found 2026-12-24, the same before. 2026-12-24: that of the string, for a constant, a stored value and what
      a function gives, in a filter, `!`, `&&`, `||`, `IF`, `HAVING` and an `OPTIONAL`'s condition
      (`sparql/wide.rs`, `Rewriter::condition`). 104 expressions of these two were asked of the reference, and
      102 are answered as it answers; the two others are a literal of `rdf:langString` without a language and an
      `xsd:normalizedString`, strings to it and none here. The draft of SPARQL 1.2 (§17.2.3, 2026-12-22) makes
      it an error, and so wants a test of its suite, `not-not`, which passed before
- [x] A pattern of `REGEX` or `REPLACE` that is none, `"("`, written in the query, is HTTP 400 there, and an
      error of the expression here, as the function has it: no value, a filter's row left out. Found 2026-12-24,
      the same before. 2026-12-24: decided, HTTP 400 for a pattern or flags written in the query, evaluated or
      not, so that a slip is told (`sparql/steps.rs`, `check`). One that is stored or computed is an error of
      the expression, as before; the reference refuses a query for one it computes from constants, too
- [x] The reference's `REPLACE` reads its replacement as XPath says, since Jena 6.4.0. Found 2026-12-24, asking a
      new jar. 2026-12-24: so does ours (`sparql/steps.rs`, `read`): a group there is none of is nothing, not an
      error; a `\` before anything but `\` and `$` is an error, and so is `${name}`, whether something matches or
      not; with the flag `q` the replacement stands for itself

**One request ends or stops the server**

- [x] A query cancelled, timed out or failing while its rows come from workers never returns
      (`sparql/parallel.rs`, `InOrder::next_chunk`). `-timeout 1`: 14 of 14 `COUNT`s and `SUM`s over a
      cross product of 60,000 by 60,000 rows had no answer, 17 threads left waiting for each; as each
      keeps its connection's place too, 512 of them leave a server that only says 503 (by the code).
      The library alone does it: cancelled after 1 s, one thread answers at 1.1 s, split it had not at
      12 s. So does a remote store whose reads begin to fail: a split `SELECT` and a split `GROUP BY`
      hung where the server said 404 late in the query. Why, for a group: a worker that fails sends its error
      and takes the next run, its own never marked done; `spareval`'s `GROUP BY` keeps an error and asks
      for the next row; `next_chunk` then waits in `recv` for that run, and the workers in `moved` for it
      to pass. A worker that unwinds leaves its run open too. 2026-12-22: after an error `next_chunk`
      gives `None`, the workers stopped and woken, `stop` set under the lock they wait with; a run that
      fails is its worker's last, and a worker's panic goes on in the thread that asked. The workers
      watch the switch as they compute, not only as they read: an `ORDER BY` over a product, split, ran
      on after it was cancelled, its join keeping each read's error and going on. Cancelled
      midway (`tests/sparql.rs`) and with a store that stops being served after each number of requests
      (`tests/remote.rs`), a group, a stream and a sorted answer all end, with the error
- [x] A query nested deep ends the process (`endpoint/http.rs`: a connection's thread has the 2 MiB a
      thread has by default). 1,000 `(` around an expression, 2 KB of query, or 1,000 `{`, `OPTIONAL {` or
      `[ ?p`, or 5,000 `!` or `(` in a path: "has overflowed its stack", abort (500 of each answered,
      2,000 of the last two). Nothing catches it: every client is cut off. 2026-12-22: flat queries did
      it too: some 950 `UNION`s, `OPTIONAL`s, `BIND`s or keys of an `ORDER BY` one after the other, 1,300
      triple patterns, 2,200 `||`. So a query is measured against the stack it has (`sparql/depth.rs`):
      its text before a parser reads it, its algebra before anything goes down it, each level at what it
      was measured to take and a third more; one that may need more is an error, 400.
      `BeakGraph::set_query_stack` says how much there is: 2 MiB unless told; a connection's thread
      has 16 MiB, the command line's 64, a split query's workers what the store was told.
      `tests/sparql_depth.rs` takes 68 shapes to the deepest let through, on a quarter less than that.
      A build without optimization keeps up to fifty times as much in a frame, so a debug build has costs
      of its own and lets through an eighth of it: 77 triple patterns in 2 MiB, for 650
- [x] The same by other ways: a WKT constant of `sfIntersects` with 50,000 nested `GEOMETRYCOLLECTION(`
      (`spatial/wkt.rs`, `collection`; `-spatial` aborts on such a literal too), and an RDF/XML answer
      that is a chain of 1,000 blank nodes (`export/rdfxml.rs`; 600 answered; JSON-LD and Turtle write
      30,000). By the code JSON-LD framing (`rdf/jsonld/frame.rs`, `framing`) recurses a node at a time.
      2026-12-23: what is in a collection in a collection is read as in the outermost, which means the
      same to all that reads one, so nothing nests: a million of them (`spatial/wkt.rs`). RDF/XML is
      written from a list of what is left to write, not by calls (`export/rdfxml.rs`, `Step`): 30,000
      nodes in 0.3 s, where the reference fails (500) before 3,000. JSON-LD, whose text grows as the
      square of its depth, is made on a thread with a stack for it and is an error past 5,000 levels
      (`rdf/jsonld/mod.rs`, `DEEPEST`): a chain of 3,000 nodes framed, 36 MB; the reference fails
      before 1,000. Framing copied all that is within a node once for each level. What the reference
      answers is the same, byte for byte (`tests/endpoint.rs`, `tests/sparql_limits.rs`)
- [x] A handler that panics never gives its connection back (`endpoint/http.rs:488`: `fetch_sub` comes
      after `serve_connection`, with no guard). `Accept` with many ranges, some `;q=NaN`, panics the sort
      of `error_page` (`endpoint/service.rs:100`, `partial_cmp(..).unwrap_or(Equal)`, no total order):
      after 518 such requests every client had 503 until a restart. 2026-12-22: `total_cmp`, and a `q`
      that is not finite taken as none; the count taken down in a `Drop`; a panic answered 500, or its
      connection closed if the answer had begun, the request named on standard error; a lock that a
      panic left is taken all the same, in the endpoint, the caches and the remote reads
- [x] Queries that hold or compute without limit between two looks at the switch (`sparql/limits.rs`:
      every `LOOK`, 64, terms copied). Found 2026-12-22 while Halcyon bounded the memory of its queries, and
      tried with `-endpoint -timeout 1` on a debug build of 2026-12-20, a store of one triple:
      - `BIND(CONCAT(?a, ?a) AS ?b) BIND(CONCAT(?b, ?b) AS ?c) ...` doubles a string at every second copy,
        so up to 32 times before a look. 25 of them, 919 bytes: 5.2 GB, and no answer in 25 s. An
        allocation that fails ends the process. A look at each copy, or a copy counted by its length
      - one `REPLACE` is no step at all, and grows text by replacement: 30,000 `x` each made 30,000 `y`,
        60 KB, took 870 MB and was answered, 200. An evaluator's own `REPLACE` that stops past a bound,
        as Halcyon's (`halcyon-query/src/steps.rs`, `replace`), or a way for who evaluates to give one
      - solutions that bind nothing copy no term, so no switch stops them: `COUNT(*)` over four
        `VALUES ?v { UNDEF ... }` of 300 rows was still running 25 s after a limit of 1 s. So by the code are
        `{} UNION {}` joined many times and sub-selects of a variable never bound. Halcyon binds a hidden
        variable in each (`steps.rs`, `with_steps`)
      And no bound on what a query holds but `Cancellation::after`'s steps: a caller that counts memory
      can only throw the switch from another thread. A check of its own, asked at each step, would do.
      Halcyon's security review has the first two as its finding 47, open until they are fixed here.
      2026-12-23: a term's text is a step for each 64 bytes of it, and no text a query makes is longer
      than the 256 MiB a store's term may be: past it the query is an error. `REPLACE` is this crate's own
      (`sparql/steps.rs`), counted and stopped as it writes. Where both sides of a join may give many
      solutions that bind nothing, one side binds a hidden variable, seen in no answer. The query of
      triples in memory, a directory's `/rdf`, is evaluated under the same watch (`sparql/plain.rs`).
      `Cancellation::with_check` is the check of the caller's own, asked on every thread at each look.
      `tests/sparql_limits.rs`: thirteen such queries stopped within 5 s of the switch, `REPLACE` and
      the joins answering as before
- [x] Short queries that plan or write without limit, `-timeout` not looked at:
      - comparisons in one another, `((?a = ?p) = ?p) ...`: each made three copies of
        (`sparql/temporal.rs`, `rewrite`; `sparql/array.rs`, `Equal`, with RDF-array on). 14 deep, 138
        bytes, took 5.6 GB and had not answered after 16 s of a 3 s limit. A comparison's operand that
        is a comparison is never a date: leave it
      - `SELECT (?a+?a AS ?b) (?b+?b AS ?c) ...` that does not parse: `sparql/syntax.rs`, `reuse`, writes
        each expression into the next, twice as long each time. 20 of them, 406 bytes: 7.7 s, 723 MB; 23:
        2.6 GB and no answer in 14 s. Give up past a length
      - `CONSTRUCT { <urn:a> rdf:_40000000 1 }` as RDF/XML: 6.4 GB for one triple (`export/rdfxml.rs:767`,
        a table as long as the number). Keep the ordinals sorted instead
      - sub-selects with a `GROUP BY` in one another: each level takes twice as long to plan. 20 of them
        1.5 s over a store of 23 quads, 22 past a limit of 3 s (found with `tests/sparql_depth.rs`)
      - a query that is wrong within `!(` in one another, `FILTER(!(!(!(...`: `spargebra` reads what is in
        each twice, its rule for `!` trying `!!` first. 18 deep, 65 bytes, 13.7 s with `-timeout 1`, which
        starts after the parsing (found with `tests/sparql_depth.rs`)
      - 25 `GRAPH ?g {` in one another over a store of 23 quads: more than 7 GB, and its end 48 s after it
        was asked with `-timeout 20`
      - `0.000...1 / 1` with 160,000 zeros: 13.3 s (`sparql/numeric.rs`, factors taken out one at a time)
      - a sequence pattern with gaps against 120 elements: 4 gaps 0.3 s, 5 gaps 6.7 s, 6 more than 30 s
        (`sparql/seq.rs`, `solve`; no `limits::step`)
      2026-12-23, in the same order (`tests/sparql_limits.rs`, `a_short_query_is_planned_in_a_short_time`):
      an operand that is a comparison, or what a function gives that gives no date, is not compared as
      one; within an `IF`, where it may be, up to a million expressions are copied and past that the query
      is refused. `reuse` gives up past 256 KB. The ordinals are kept sorted. Groups in one another past
      17 levels, a third of a second to plan, are refused (`sparql/depth.rs`, `optimizing`). A query with
      many `!(` in one another is read first with a `-` for each, which is as wrong where it is wrong
      (`sparql/syntax.rs`, `signed`). What is the same in every graph, a `GRAPH` in a `GRAPH ?g` first of
      all, is made once and joined, once they come to 4,096 patterns, and past 524,288 patterns the query
      is refused (`sparql/scope.rs`, `apart`). Factors are divided out by powers. A step for each place
      a gap may end
- [x] `DESCRIBE` is quadratic in what it describes, and outruns `-timeout` (`sparql.rs`, `describe`):
      `described.contains(term)` for each solution. 15,000, 30,000 and 60,000 resources: 0.8, 2.7 and
      11.5 s; with `-timeout 3` its 503 came after 12.1 s. `held.insert` already says whether a term is new.
      The loop over the described never looks at the switch: a `limits::step` in it. 2026-12-23: both;
      60,000 resources in 0.6 s, from 11.1 s
- [x] A query at an endpoint, or of the command line, has a time limit and none on what it holds. Found
      2026-12-23, by the code: many rows of long texts, a `CONCAT` of many long arguments, a `GROUP_CONCAT`,
      an `ORDER BY` over a product: each looks at the switch, and until its time is up may fill memory.
      `Cancellation::with_check` lets one who meters its allocator stop it, as Halcyon does
      (`halcyon-query/src/memory.rs`); the endpoint and the command line could, with an option for how much.
      2026-12-23: `-memoryMB`, 4,096 a query at an endpoint unless told (`Config::memory_bytes`), none for
      `-query`; past it a 503 that says so. The binary's allocator counts (`memory::Metered`, which any
      other program can make its own), a thread adding to its query's meter every 64 KiB, all the threads
      of a query to one (`Cancellation::with_memory`). It is looked at where the time is, and where a
      query grew without a look: a sort's rows, a table of counts, the groups found put into the query.
      What the caches keep is not the query's: they have bounds of their own. With a limit of 200 MB,
      products, sorts, groups and `DISTINCT` stopped with the process at 200 to 550 MB, some 250 of them
      the caches (`tests/memory.rs`). It costs 1 to 9 percent more processor time, most in a sort of
      1.6 million rows, whether there is a limit or not. `-explain` stops where it computes now, and tells
      the plan alone where that is before the first row
- [x] `REPLACE` reads its replacement as Rust's `regex` does, the reference as Java's. Found 2026-12-23, the
      same before: of `REPLACE("abab", "(a)", ...)`, `"$1x"` is `axbaxb` there and `bb` here (a group named
      `1x`), `"$12"` `a2ba2b` and `bb`, `"\\$1x"` `$1xb$1xb` and `\b\b`; `"$2x"`, `"$$x"`, `"x$"` and
      `"${1}x"` are errors there and text here. A pattern that matches nothing, `"z*"` by `"-"`: `-abab`
      there, `-a-b-a-b-` here. `sparql/steps.rs`, `replace`, is ours now and can do as Java does.
      2026-12-23: it does: 5,814 of them answer as Jena's own code (`testdata/java/Replace.java`)
- [x] A graph answer with many values on one subject and predicate is quadratic, after the time limit has ended:
      10,000 and 20,000 values 2.3 and 6.2 s as RDF/XML (`export/rdfxml.rs`, `next_property`, `infinite`), 8.4 s
      and more than 18 s as JSON-LD (`export/jsonld.rs:745`), 0.3 s as N-Triples. 2026-12-23: the time limit now
      stops these two too; quadratic they are still. 2026-12-24: neither is, in any of 26 shapes tried - values,
      hubs, cycles, lists whole and broken, namespaces: 32,000 values take 0.4 s either way. The bytes are those
      they were, for these and for 144,000 graphs made at random under 65 sets of prefixes. A query's prefixes
      cost JSON-LD their number for each IRI and value, 8,000 of each 11 s, now 0.1 s; so did a JSON-LD source
      with a large context (`rdf/jsonld/expand.rs`)
- [x] JSON-LD is quadratic in the nodes of its lists too: each is taken out of the graph by moving those after
      it (`export/jsonld.rs`, `into_json_ld`, `shift_remove`). 30,000 lists in one another took 4 s, only to be
      refused as too deep. Found 2026-12-23, the same before. 2026-12-24: they are marked, and taken out at once
      (`tests/graph_answers.rs`)
- [x] By the code, no limit looked at or none there: a grouped count off the index (`sparql/fast.rs`,
      `Tally`); a `SELECT` asked for with the user profile, held whole (`endpoint/mod.rs`, `framed`).
      2026-12-23, with the limit on memory: a step each 4,096 rows counted and each new value; an answer
      held whole counts for its query, and framing it has the query's limits again

**Data lost**

- [x] `-query ... -dest` naming the store it reads destroys it (`beakgraph-cli/src/main.rs:500`,
      `File::create(dest)`): the mapped file is cut to 0 bytes and the process dies of SIGBUS (exit 135).
      Written in place, it also leaves half an answer over the old file when a query fails midway (by the
      code). 2026-12-22: the store, or a file in it, is refused; an answer is written beside its file and
      renamed once whole, as `-export` does, through a link, the file's permissions kept; a device or a
      pipe is written as it is (`beakgraph-cli/tests/files.rs`, the tool's first tests of its own)
- [x] One source converted onto a `-dest` that exists replaces it without `-force`
      (`beakgraph-cli/src/main.rs:934`, the check is made for a directory only): `-src a.nt -dest a.nt`
      leaves a store where the source was. The reference passes over it, "exists (use -force to
      rebuild)", for one file too (seen with 0.20.0). 2026-12-22: so do we, exit 0; the source itself as
      the destination is refused, with `-force` too and among `-merge`'s sources
- [x] A finished store is deleted when only its last move fails (`container/write.rs`, `commit`: `abort`
      after any error of `finish`), just after saying "it is kept as mv.h5.tmp". Hours of building, on
      Windows for a destination another program has open. 2026-12-22: no `abort` once the store is
      whole: it is there, under the name the error gives, in all three containers
      (`tests/container_writers.rs`)
- [x] `-export` of a directory holding `a.h5` and `a.zarr` writes both to `a.nt`, the second over the
      first, both told as exported, exit 0. Converting refuses the second (`taken`): do so here. An export
      also replaces a source of that name beside the store (`data.h5` as TTL, `data.ttl`): say so, or refuse.
      2026-12-22: the second is told as failed, exit 2. A file that is there is replaced, as the
      reference replaces it, so that its scripts run here, with a warning before
- [x] A Zarr store is replaced by removing it, then renaming the new one (`container/zarr/writer.rs:243`):
      stopped between the two, there is none at its place, only the `.tmp` (by the code). Rename the old one
      aside, the new one in, then remove the old. 2026-12-23: so (`replace_directory`), and the old one put
      back where the new one cannot be moved. Stopped between the two renames, a moment and no longer the
      time a store takes to remove, both are there, `.old` and `.tmp`. What came to be there during the
      build and is no Zarr store is left, the new store kept as `.tmp`: before, it was removed
- [x] Two builds with the disk engine can share a workspace (`writer/spill.rs`, `Workspace::create`: named
      by process id and a count, `create_dir_all` content with one that is there): two containers, the
      tool process 1 in each, on one mounted directory (by the code). `create_dir`, and the next name if
      one is taken. 2026-12-23: so

**The endpoint, otherwise**

- [x] A client's `Host` opens a store again for each value it takes, up to 64 (`endpoint/service.rs`,
      `Stores`, by path and base), each with caches of its own: 20 requests under one name left 58 MiB,
      under 20 names 679 MiB, for a store of 2.8 MB. The base belongs to the answer, not to the store:
      share the open store and its caches among bases. 2026-12-23: a clone of a `BeakGraph` is the same
      open store under a base of its own, and an endpoint opens a store once
- [x] The 30 s a client may "take to send a request" (`READ_TIMEOUT`) is allowed for each read: a byte every
      9 s held a connection past 45 s, and 512 of those hold the server. A limit for the whole head and body;
      a limit too on the empty lines before a request and on a chunked body's trailers. 2026-12-23: 60 s for
      the whole of a request from its first byte, 30 s for a connection to begin one (`endpoint/http.rs`,
      `Patience`), then 408 and the connection closed; 16 empty lines, 400; trailers within a head's
      bounds, 431
- [x] By the code, a client that reads its answer a little at a time holds its connection: `WRITE_TIMEOUT`
      (120 s) is for each write. Try it first. Found 2026-12-23 beside the one above. 2026-12-24: tried: one that
      took 2 KB every 40 s of a file held its connection, and its thread, for the 418 s it was watched, and so
      did one that took 2 KB every 5 s. A client has 120 s of waiting for an answer in all, and a second more for
      each KiB it takes, never more than 120 at once: the two are let go after 132 s and 258 s, and what takes a
      KiB a second is served to the end, however long (`endpoint/http.rs`, `Paced`)
- [x] A request whose length can be read two ways is answered: two `Content-Length`s that differ,
      `Content-Length` with `Transfer-Encoding`, `Content-Length: +18` (each 200). RFC 9112 §6.3 asks for
      400: behind a proxy that reads the other one, a request can be hidden in a body. 2026-12-23: 400 for
      each, the connection closed (`endpoint/http.rs`, `framing`), and for a header folded over a line or
      with a space before its colon, a lone CR, a transfer coding that is not `chunked` once and last, and
      a chunk's length with a sign. Of thirteen such requests twelve are answered as the reference answers
      them; two `Content-Length`s that agree, which RFC 9110 §8.6 allows, are one here and 400 there
- [x] A `Host` that is no host (`a b<>`) is answered 500; it is the client's mistake, 400. 2026-12-24: 400
      (`endpoint/http.rs`, `host_and_port`), and so are, answered 200 before, an empty one, `u@h`, `h/p`, a
      port of 0 or past 65535, two `Host`s, and none beside a whole URL in the request's line; and what a proxy's
      `Forwarded` or `X-Forwarded-*` gives that is no host, port or scheme (`endpoint/lws.rs`,
      `requested_base`). Of 83 such requests asked of the reference too, these are answered with another
      status: `Host: h:`, which RFC 3986 has, and an empty `X-Forwarded-Port` are 400 there; `::1` without its
      brackets is taken there; a whole URL is refused there where its host is not the `Host`, which RFC 9112
      §3.2.2 says to ignore; and with a scheme that is none it answers, IRIs resolved against its own working
      directory
- [x] A file new in a served directory is 404 until the next scan, 30 s, where its disk's clock is behind the
      server's: a request for it scans only if the file is newer than the last scan (`endpoint/meta.rs`,
      `refresh_on_demand`). Found 2026-12-23 on a Windows disk under WSL, half a second behind, where
      `a_directory_is_linked_web_storage` failed once in some ten runs. 2026-12-24: up to 1.1 s behind, and it
      failed in three of eight. So was one moved there or copied with its date, on any disk, as in the
      reference. 2026-12-24: dates are not asked: a request for a file a scan would list and the last did not
      has one made; after one in vain - for a name in another case, on a disk that takes any - only a file
      newer than that has another in the next 5 s (`endpoint/meta.rs`, `refresh_on_demand`, `lists`)
- [x] `the_reference_answers_as_ours_does`, with `BEAKGRAPH_REF_JAR` set, fails on such a disk at the first
      `ETag`: `cp -p` keeps whole seconds there, and the tags are made of the times. Found 2026-12-24, and the
      copy's times taken for ours since
- [x] It fails there too with the jar at hand, of 2026-12-18 11:31: that types HDF files `application/x-hdf5`,
      as the reference did until its `f26edcf` two days later. With the three classes of that commit put in a
      copy of the jar it passes. A new jar is of a reference on stock Jena 6.4.0: every recorded answer is to be
      asked of it again. Found 2026-12-24. 2026-12-24: a jar built of a copy of `f26edcf`, and all of it asked
      again: the test passes, and of the 1,284 answers to the queries of `testdata/sparql` 13 are others - three
      of `REPLACE` (above), one `DESCRIBE` that no longer fails, and nine of a sequence in a triple term, which
      it now refuses ("Defects found in the reference"). The same as before: the 602 answers to the W3C suites'
      queries, with rdf-array on and off, the 155 graph answers and the 8 of pretty Turtle, byte for byte, the
      order of the 217,470 pairs of literals, the list of functions, the 10,470 patterns, what becomes of the
      3,628 documents of the syntax suites, with rdf-array on and off, and of the 489 probes. 15 stores of
      `testdata/` built again hold the same statements, seven of them byte for byte, the others but for the
      format's version (6 without a sequence, where the older jar wrote 7), the strings' zstd frames and the
      numbers of VoID's blank nodes
- [x] A client on Windows can lose the answer to a request it has not sent the end of - 400, 408, 413, 431: the
      connection was closed with bytes unread or still to come, which resets it, and Windows then drops what
      the client has not read. Found 2026-12-24, by the first run of the tests on Windows. 2026-12-24: the answer
      is ended, and the client heard for up to a second more, before the connection is closed (`endpoint/http.rs`,
      `let_go`; RFC 9112 §9.6)
- [x] The same of the 503 of an endpoint with as many connections as it serves at once: it is written where
      connections are accepted, which cannot wait for a client. Found 2026-12-24, by the code. 2026-12-24: what
      the client sends is heard on a small thread of its own, for up to a second, by no more than 64 at once; one
      more is closed as before (`endpoint/http.rs`, `turn_away`)
- [x] With rdf-array on, a filter loses rows whose variable an empty slot left unbound and a later pattern binds. Of
      `:x :p ( 1 undef 3 ) ; :w 5`, `?s :p (?a ?b ?c) . ?s :w ?b` gives the row with `?b` 5, and none with
      `FILTER(?b = 5)`, `FILTER(BOUND(?b))`, `FILTER(?b > ?c)` or `FILTER(COALESCE(?b, 0) = 5)`; the same after
      `UNNEST(?l AS ?m AT ?i) ?t :w ?m`. The filter is applied where the sequence pattern ends, not after the
      group. The reference on stock Jena 6.4.0 gives the rows. Found 2026-12-24 (seen first on 2026-12-18, and
      not written down here). 2026-12-24: a filter that reads such a variable, where another part of the group
      binds it too, waits for the whole group (`reorder.rs`, `bound_late`); any other is applied as early as before
- [x] With rdf-array on, `VALUES ?m { 3 } ?s :p ?l UNNEST(?l AS ?m AT ?i)`, whose variable has a value already, is
      refused as a syntax error; the reference gives the elements that are 3. Found 2026-12-24. 2026-12-24: it is
      joined with the value, an empty slot with any. One the parser took was wrong as well:
      `?s :p ?l UNNEST(?l AS ?m) ?s :w 3 . VALUES ?m { 1 3 }` gave members that are neither. 18,000 random groups
      of sequence patterns, `UNNEST`, `OPTIONAL`, `UNION`, `MINUS`, `EXISTS`, `VALUES` and filters were asked here
      and of the reference; ten answers are others, one right here, and nine by the two items below
- [x] A filter that equates a variable with an IRI or a string gives rows that are none where an `OPTIONAL` or one
      side of a `UNION` has bound the variable to something else. Of `:y :w 3 ; :q :z . :x :w 5`,
      `?b :w 3 OPTIONAL { ?b :q ?t } ?t :w ?a FILTER(?t = :x)` gives a row with `?t` `:x`, and there is none. The
      planner sets the term in the triples and binds the variable to it after them, whatever the row has for it
      (`reorder.rs`, `chain` and `order`: `outer` holds only what every row binds). Found 2026-12-24.
      2026-12-24: a variable the row may have a value for is joined with the term. The same of a disjunction,
      which is a `VALUES` of its terms: `{ ?b :w 3 } UNION { ?t :w 3 } FILTER(?t IN (:x, :y))` gave the rows of
      the first side each term, and `IN (:x, :x)` each row twice. It is one now only of a variable that every row
      binds (`settable`), with each term once. The reference has the rows of the disjunction too, and none for the
      equality alone: the definition's answer is taken for both
- [x] `VALUES ?b { UNDEF 5 } ?b :w ?a FILTER(BOUND(?b))` gives no row, and by the definition one for each `:w`: the
      filter is applied after the `VALUES`, where `?b` may have no value yet. Written after the triple the `VALUES`
      loses none. The reference gives none for this one either, so decide: the definition's answer, or the
      reference's. Found 2026-12-24. 2026-12-24: decided, the definition's: the filter waits for the whole group,
      as after an empty slot of a sequence. 20,100 random groups, without sequences, were held to an evaluator
      written from SPARQL 1.1 §18: five answers are others, by the two items below
- [x] A `MINUS` in an `OPTIONAL` whose sides share no variable takes every row away: `?b :r :x OPTIONAL { ?b :w ?n
      MINUS { ?x :r ?y } }` gives no `?n`, where the reference and the definition give the `OPTIONAL`'s rows. The
      `OPTIONAL` runs once a row of what is before it, and the values of that row are on both sides of the
      `MINUS`, which then share one. Found 2026-12-24. 2026-12-24: such a `MINUS` is taken out before the query is
      planned, and one that may share nothing in some rows is not run once a row
- [x] An `OPTIONAL` that begins a group is given the values of what the group is joined with, before it or, of a
      `VALUES` that is run first, after it: `VALUES ?s { :z } { OPTIONAL { ?s :q ?t } ?s :w ?n }`, of a store where
      `:z` has no `:q` and others have, gives `:z`'s row, and by the definition none: the group on its own has no
      row of it. The reference gives the row too, so decide. Found 2026-12-24. 2026-12-24: decided, the
      definition's: a group is run once a row only where that gives the rows it has on its own (`takes`). So as not
      to read all the `OPTIONAL` matches for a few rows, one without a filter is asked for its first row, and is its
      pattern when it has one, nothing when it has none (`Planner::open`); four of a query at most, and none in a
      `GRAPH ?g`. One with a filter is read whole and hashed: 0.14 s for 25 ms on a store of 670,667 triples
- [x] `GRAPH ?g { ?s :q ?t { ?t :w ?n } UNION { ?s :r ?n } }` gives no `?g`, and each row once for every graph the
      other side has it in: a join that is hashed, each side run on its own, did not show the graph its rows are
      of. A `UNION` of patterns that do not share a variable, a group in braces and an `OPTIONAL` in an `OPTIONAL`
      are hashed. Found and fixed 2026-12-24
- [x] `?s :w ?a { SELECT ?a { ?x :w ?a . ?s :q ?x FILTER(?s != :y) } }` gives no row: the `?s` of the subquery, which
      it does not select, is another than the one outside, and `sparopt` takes it for bound where the subquery is
      run once a row, so that the filter is applied before the pattern that binds it. Such a variable is given a
      name of its own (`scope::subqueries`), as Jena gives it. Found and fixed 2026-12-24
- [x] A filter on the variable of a `BIND` whose expression has no value is applied before a later pattern binds it:
      `BIND(1/0 AS ?a) ?t :w ?a FILTER(?a = 5)` gives no row, and by the definition one. The reference gives none
      either. To wait for the group, as after an `UNDEF`, would look up more for the many filters on a `BIND` that
      has a value. Found 2026-12-24. The same with a variable a subquery selects or groups by and leaves without a
      value: `{ SELECT ?t (COUNT(*) AS ?c) { ?s :w ?n } GROUP BY ?t } ?s :q ?t FILTER(?t = :x)`. 2026-12-24: the
      filter is of the whole group where another part of it may bind the variable. Where Jena applies it, it
      leaves out the rows that have a value it is not true of, so that no more is looked up for those
- [x] `VALUES ?s { :t } { BIND(:y AS ?s) ?t :q ?s }` gives a row, and by the definition and the reference none: a
      `BIND` in a group, an `OPTIONAL` or a side of a `UNION` that is run once a row set its variable whatever the
      row had for it. Such a group is matched on its own (`takes`). Found and fixed 2026-12-24. Decided with it: a
      `BIND` before the pattern of its group that binds what it reads, `?s :r ?n OPTIONAL { BIND(COALESCE(?s, :t) AS
      ?b) ?s :w ?a }`, does not read the row's `?s`, as it does in the reference
- [x] A query with hundreds of `OPTIONAL`s that each bind a variable of their own is slow before its first row.
      `?s :r ?u OPTIONAL { ?s :nope ?t0 } OPTIONAL { ?s :nope ?t1 }` and so on took 0.3 s for 200 of them,
      2.5 s for 400, 8.1 s for 600 and 22 s for 800 (a store of a few triples), and as long with `LIMIT 0` or
      where no row matches. Found 2026-12-24. The same day: it was `sparopt`, which finds the types of all the
      variables on the left of each `LATERAL` anew, and copies them at each `OPTIONAL` there: the cube of their
      number. A chain of more than 32 is now nested as a balanced tree (`sparql/chain.rs`): 0.04 s, 0.15 s,
      0.3 s and 0.6 s. With a `BIND` after each, 300 took 4.8 s and take 0.2 s. The rows are the same, in the
      same order but for the sides of a `UNION`, which `sparopt` orders by a hash of what is in them. A shorter
      chain is planned as before
- [ ] `OPTIONAL`s within one another, hundreds deep, are as slow as they were, for the same reason: 1.3 s for
      200, 4.8 s for 300. They are no chain that can be nested another way. No query met has them
- [x] Smaller, by the code: `accept` failing (no file descriptors left) is tried again at once, a busy
      loop (`http.rs:476`); `?page=` near 2^63 overflows `(page - 1) * PAGE_SIZE` (`lws.rs:787`), a panic
      in a debug build; an `Endpoint` dropped without `stop()` leaves its `lws-metadata-refresh` thread
      scanning; the time limit starts after the store is opened and the query parsed. 2026-12-24: it took a
      whole processor; it waits 100 ms, and a connection is one file, not two. Page 3,689,348,814,741,910,325
      had an item in a release build; it is 404. Dropping an `Endpoint` ends the scans. The limit counts from
      the request; opening and parsing are not cut short, but what follows them past the limit is 503
- [x] A directory's file whose name is not UTF-8 is listed, as `a%EF%BF%BD.txt` for the bytes `a\xff.txt`, and
      is 404 by that name and by `a%FF.txt` (`endpoint/meta.rs:295`, `to_string_lossy`). List it by its bytes
      and find it by them, or leave it out. Found 2026-12-24, by hand. 2026-12-24: it is `a%FF.txt`, listed,
      served and queried by its bytes, beside an `a%FE.txt` and an `a%EF%BF%BD.txt` (`endpoint/names.rs`). In
      the directory's metadata a byte that is not UTF-8 is a character for private use, `U+10FF00` and the byte

**Damaged or hostile files**

- [x] A Zarr array whose `zarr.json` says 2^62 bytes in chunks of 1 panics on reading, "capacity overflow"
      (`container/zarr/reader.rs`, `chunks`); by the code a chunk not stored is made as zeros of
      whatever length is declared. Bound both, as the HDF5 reader does the count. 2026-12-23: a store has at
      most 2^20 chunks that only its metadata speaks of, those not stored and over HTTP all; one not
      stored is no longer than the 1 GiB of the largest a writer makes, and all of them together no
      longer than what is stored, or that; they share one run of zeros. A directory of chunks is listed
      once, not asked for each (`tests/containers.rs`, `tests/remote.rs`)
- [x] RDF/XML: a parameter entity that names itself (`<!ENTITY % a "&#37;a;"> %a;`) overflows the stack
      and aborts, a directory's conversion with it (`rdf/xml.rs`, `subset`). Refuse it, as
      `attribute_value` does "recursive entity reference". 2026-12-23: it is that error, through however many
      others, and what an entity holds is read from a list, not by calls: 100,000 in one another are taken
- [x] A literal longer than 256 MiB is written and not read: 283 MB converted, reported done, and then
      "declares 283115520 bytes, more than the 268435456 a term may take", with every query that meets its
      block. The writer is to refuse what the reader does (`bits/fcd.rs`, `MAX_FRAGMENT_BYTES`; the
      reference's reader has the same limit, `beakgraph.fcd.maxFragmentBytes`). 2026-12-23: a conversion
      with one fails, by either engine, and says which text it is; the reference still writes it
- [x] `Data::bytes` of an empty range at the end of an array in chunks panics when the last chunk is full
      (`io.rs:301`, index out of bounds; seen with two chunks of 8 bytes and `16..16`). A sound store
      does not ask for it; a damaged one can (`bits/fcd.rs`, a block said to start at the buffer's end).
      2026-12-24: nothing is read for an empty range
- [x] By the code, in a store that is damaged or made to harm:
      - an unstored chunk of a typed array in HDF5 is made whole, however many rows it declares
        (`container/typed.rs`, `chunk`)
      - sequences that each hold the one before twice are written out in full, 2^40 elements from 40
        (`dict.rs`, `extract`: the depth is limited, not the size)
      - the element index's three columns are not held to agree in length (`dict.rs:905`)
      - a class's `mask` is not held to the shape of its `values`, nor its `starts` to int64
        (`arrays/read.rs`, `PackedClass::open`), and `-verify` reads `shape[1]` of a tensor before looking
        at its dimensions, so it panics where it is to say FAIL
      - a count near 2^63 overflows `blocks * DIR_ENTRY` (`bits/blocked.rs`)

      2026-12-24: each is an error, and `-verify` says FAIL (`tests/damaged.rs`). A chunk not stored is made
      as long as the rows it has, and all of them are no longer than the file, or 1 GiB; Zarr's typed arrays
      are held to the same. A term holds no more elements than the store has, and 2^22 more for what repeats

**The library and remote stores**

- [x] The cache of terms counts every sequence and triple term as 512 bytes (`dict.rs`, `term_weight`), so it
      keeps some 350,000 of them whatever they hold: vectors of 1,536 doubles would fill memory (by the
      code). Weigh a sequence by its elements. 2026-12-23: it is, since a limit on a query's memory
      leaves the caches out
- [x] A server that redirects `GET` and answers `HEAD` itself is not read (`remote/mod.rs:480`, `follow`
      false once `HEAD` was answered): "HTTP 302 reading bytes". 2026-12-24: it is, and the version pinned is
      then that of the place the reads go to; one that has moved the store since is followed too
- [x] A server that sends an interim response first is not read (`remote/http.rs`): `103 Early Hints` fails
      with "HTTP 103 asking its size". Pass over every 1xx. 2026-12-24: up to 16 before one answer, but for
      101, which is no interim one
- [x] A failed remote read panics where an error is promised: from `BeakGraph::graphs`,
      `Dictionary::entity`, `predicate` and `object`, which are not within `remote::caught`, and from a job
      of `par::run_all`, whose scope loses what the thread unwound with (by the code; eight failures in
      split counts all came back as errors). 2026-12-23: a job's failure is now that of the thread that
      waits for it; the four others are as they were. 2026-12-24: those give the error too
- [x] Remote reads, by the code: the second try may take another kept connection the server has closed
      (`Client::once`; a new one was meant); a redirect from `https` to `http` is followed without a word; a
      user and password in a URL are dropped without a word; a response's lines are not limited in
      number, and one past 64 KiB is cut, its rest read as the next. 2026-12-24: the second try is on a new
      connection; the redirect is refused with an error (for a store: a JSON-LD context is fetched as the
      reference does); the user and password go to the URL's own server as `Authorization: Basic`, not where
      it redirects to, and are in no message; a head is up to 256 KiB, a line of it 64, past which it is an
      error
- [x] On a Windows disk under WSL a finished Zarr directory is now and then not moved to its place,
      "Permission denied": no directory is renamed there while a file in it is open, and another program,
      it seems, reads what was just written. The store is kept beside, as the error says. Try again for some
      seconds (`container/zarr/writer.rs`, `replace_directory`). Found 2026-12-24, once each in `disk_engine`
      and `parallel` with every other suite running. 2026-12-24: tried again for 5 s, the old store put back
      meanwhile; so is the move of a finished file, which Windows refuses for the same reason

**The command line and the checks**

- [x] An argument that is not UTF-8 panics (`main.rs:308`, `std::env::args`; exit 101): a file name on Linux
      need not be. `args_os`, the paths kept as they are. 2026-12-24: they are, and so are the names of the
      stores and exports made of such files: two that differ only there were written to one store. An
      option's value that is to be text and is not is an error, exit 1
- [x] `cargo ci readers` runs `target/debug/beakgraph` wherever the build went (`xtask/src/main.rs:306`):
      with `CARGO_TARGET_DIR` set, as `cargo ci --linux` sets it, that is another binary or none (by the
      code). 2026-12-24: cargo is asked where it put it
- [x] The doc comments of `store_stem` and `find_sources` (`beakgraph-cli/src/main.rs`) stand above
      `run_query` and `Tally`. 2026-12-24: moved

---

## Defects found in the reference

Found while testing against BeakGraph 0.20.0 (2026-12-11): the first two with the term order, the
others with the parsers - of Turtle, RDF/XML and JSON-LD in turn - and with SPARQL. The first two make "the same
as the reference" undefined for some inputs, so each needs a decision in the format, not only here; the others
are the reference's, or its Jena's, to fix. `docs/reference-patches` holds patches with tests for four of them
(against the reference's `master`, each failing before its fix and passing after), issue texts for two of
Jena's, and the spec text of the first, a format v9 whose order puts these kinds on a timeline.

- [x] **The order is not transitive for timezoned `xsd:time`, `gMonth`, `gMonthDay` and `gDay`.**
      Jena's calendar class compares two values with the *same* timezone field by field as they stand,
      and two with *different* timezones after normalizing both to UTC, where a value without a date
      wraps around (a time around midnight, a gDay around the month, a gMonth around the year). So
      `"01:00:00+02:00" < "23:00:00+02:00"` (same zone), `"23:00:00+02:00" < "22:00:00Z"` (21:00 UTC)
      and `"22:00:00Z" < "01:00:00+02:00"` (23:00 UTC, the day before, wrapped): a cycle. The reference
      builds a store from those three literals whose dictionary is not in its own order, and on larger
      mixes fails with `Cannot resolve Object (not in dictionary)`. `date`, `gYear` and `gYearMonth` are
      not affected (a shift by a timezone keeps their order), nor are values that all have one timezone,
      or none and `Z`. `xsd:dateTime` is, in two rare cases found 2026-12-24: hour 24 at the turn of a year
      whose text sorts late (9999, those before 0000), and second 60 with a fraction.
      *Here:* each pair was compared exactly as the reference compares it, and a build was to fail with an
      error where the order is none, by a check of each term against the next. The disk engine mostly did. The
      in-memory engine did not: its merge sort leaves each term before the next whatever the comparison, so the
      store was written and missed some of its terms - 6 of 16 stores of nine random times of five timezones,
      and all 32 of 300 or 1,000, up to 82 of 300. 2026-12-24: such a store is format v9, in which these kinds
      and `dateTime` are compared by their points on the timeline (`order::TermOrder`), and every term is found
      (`tests/timezones.rs`). Only a store that holds three literals in a cycle is v9 (`order/zones.rs`), so
      that all others are the reference's as before (`tests/reference_pairs.rs`). *For the reference:* the
      same, by the text in `docs/reference-patches/spec-order-timeline.md`; until then it refuses a v9 store
- [ ] **The writers and the reader classify some literals differently.** The writers' sort keys ask
      Jena `isWellFormed()` first (`NodeValues.of`), and Jena's own date/time parser, run on what its
      validator accepted, throws `NumberFormatException` where a number does not fit an `int`: a
      fraction of a second of more than about nine digits (`"...T03:04:05.12345678912Z"`), a duration's
      seconds past 2^31, or seconds written `.5S`. The writers then order the literal as unparseable;
      the reader's comparator (`NodeValue.makeNode`) reads it as a value. `-method 0` fails on a store
      with one such `xsd:dateTime` and three other literals (`Cannot resolve Object`); methods 1 and 3
      write a store the reader cannot search for that literal.
      *Here:* such a literal is unparseable for every comparison (`Calendar::valued`,
      `Duration::valued`), which is what the reference's own comment says it intends, and what its
      writers do. *For the reference:* classify once, in one place, for writer and reader.
- [ ] **Jena's N-Triples writer escapes control characters in an IRI only below 20, decimal** (`c < 20`
      in `QuotedURI.isControlChar`, where `0x20` was meant): U+0014 to U+001F go out raw. Harmless, and
      reproduced here so that an export is the reference's byte for byte; one for Jena's tracker.
- [ ] **On Java 24 and later the reference refuses RDF/XML that Java 23 took.** JDK 24 lowered the
      limits of its XML parser (JAXP), and Jena's RDF/XML reader runs under them: a document with more
      than 2,500 entity references (`JAXP00010001 ... "jdk.xml.entityExpansionLimit"`), an element more
      than 100 deep, more than 200 attributes on an element, a name of more than 1,000 characters or
      an entity of more than 100,000 is `Failed while parsing/processing RDF source`. The first is not
      rare: ontologies written with `&xsd;`, `&owl;` and `&rdfs;` use an entity in most attributes.
      *Here:* no such limit; only a bound on what entities may expand to in all, a gigabyte
      (`tests/syntax_suites.rs`, `REFUSED_BY_THE_RUNTIME`: five probes). *For the reference:* raise the
      limits on its own `XMLReader`, or say in its documentation to run it with
      `-Djdk.xml.entityExpansionLimit=0` and its like.
- [ ] **A source whose name has a `#` in it is read as Turtle**, whatever its extension. The reference
      asks Jena `RDFLanguages.filenameToLang`, which takes a file name for a URI, cuts it at the `#`,
      and finds no extension in what is left: `run#3.nq` is read as Turtle and its quads are syntax
      errors; `run#3.rdf` is not XML to it. *Here:* the same (`rdf::Syntax::of`), so that a store is
      the reference's. *For the reference:* take the extension itself, as `RdfSources.isSupported` does.
- [ ] **Jena's RDF/XML parser ("RRX") is not the specification's in these ways,** each reproduced here
      (`rdf/rdfxml.rs`, whose head lists them) and each one for Jena's tracker:
      a property attribute written after `rdf:type` on the same element is dropped
      (`outputPropertyAttributes` returns at `rdf:type`); `its:dir` is not taken back at the end of
      its element, and holds for the rest of the document (`popParserFrame` restores the language, not
      the direction); `rdf:parseType="Resource"` counts its `rdf:li` on with the enclosing node's;
      `about`, `ID`, `resource`, `parseType` and `type` without a prefix are property attributes whose
      property is the bare name, a relative IRI (`attributeToIRI` works out the RDF namespace and then
      does not use it); an `rdf:parseType` it does not know is an error, where the specification says
      a literal; `isSyntaxAttribute` asks for the RDF syntax attributes in the XML namespace.
- [ ] **Smaller ones in Jena, met on the way,** reproduced where a store depends on them: its parser
      of language tags takes any subtag of four characters for a variant (`ch >= '0' || ch <= '9'`,
      always true: `en-Latn-Cyrl` becomes `en-Latn-cyrl`); its check of an IPv6 literal forgets a
      `::` at the next one (`http://[2001:db8::1::2]/` is an IRI to it); an `http:` IRI whose port
      does not fit an `int` is a `NumberFormatException` out of `IRI3986`, and the document fails (not
      reproduced: converted here); a ZIP entry named `.rt` or `.trdf` is read as RDF Thrift whatever
      it holds, and text read so gives an empty store without an error (not reproduced: refused here).
- [ ] **Jena's Turtle writer writes some literals bare that Turtle cannot read back.** Its test for a bare
      `xsd:integer` takes a sign alone (`"+"^^xsd:integer` is written `+`), and its test for a bare
      `xsd:double` asks for mantissa digits only when there is a `.` (`"e5"^^xsd:double` is written `e5`,
      which reads as a prefixed name). Such a store's `-export TTL|TRIG` is not a Turtle document.
      *Here:* the same (`export/turtle.rs`), so that an export is the reference's byte for byte.
      *For Jena:* `NodeFormatterTTL.validInteger` and `validDouble`.
- [ ] **JSON-LD: what `java.net.URI` does not take is dropped without a word.** Titanium asks
      `java.net.URI` whether a string is an IRI, and takes its parts decoded when it resolves one. So a
      subject, object or datatype IRI with a character RFC 2396 has no place for - `|`, `{`, `}`, a
      backslash, a space - loses its statements silently, where the same IRI in Turtle is stored with a
      warning; a relative IRI with an escape in it is resolved to one without (`caf%C3%A9` to `café`),
      and `a%20b` to one with a space, which is then no IRI and is dropped too; a relative reference
      that is no URI at all resolves to the base, and the statement is made about the document.
      *Here:* the same, by an implementation of `java.net.URI`'s grammar and of Titanium's resolver
      (`rdf/jsonld/uri.rs`). *For the reference:* at least a count of what was dropped.
- [ ] **JSON-LD: a number in an `rdf:JSON` literal is not written as JSON canonicalization writes it.**
      Titanium's canonicalizer writes zero as `0`, a number from 10^21 on as ONE digit and an exponent
      (`2e+308` for the largest double), a number from 10^-21 down the same way - and its test for that
      (`compareTo(10^-21) <= 0`) is true of every negative number: `-1.5` is `-2e00`, `-123456` is
      `-1e05`. Anything between keeps seven digits of its fraction. Two documents with different
      negative numbers in a JSON literal can so give one literal. *Here:* reproduced
      (`Number::titanium_canonical`), since the literal's lexical form is what the store holds. *For
      Titanium:* RFC 8785 says how a number is written.
- [ ] **JSON-LD: smaller ones in Titanium,** reproduced: a base direction (`@direction`) is not stated
      at all (the reference sets no `rdfDirection`); a language tag Titanium's own parser does not take
      (`sgn-be-fr`, `en_US`) drops its value; a term that another term's definition needs is defined on
      the way without the context's `@protected`; a context loaded from a file has no URL, so a
      relative context reference inside it fails; a second `@index` on one node is an error even when
      it is the same; the reference's JSON parser reads one value and does not ask whether the document
      ends there (`{...} anything` is taken); half a surrogate pair in a string is stored as `?`. And
      one that is not: a document nested deeper than a few thousand arrays overflows the stack of the
      thread Jena parses on (`StackOverflowError` at 5,000, not at 1,100); here the processor runs on
      a stack of its own and takes 20,000.
- [x] **SPARQL: `DESCRIBE` fails on a resource with statements in a graph named by a blank node.**
      Jena's `DescribeBNodeClosure` takes each graph's name as a URI (`getURI()`), which is null for a
      blank node, and asks the dataset for the graph named null: `ARQException: null for graph name`,
      HTTP 500. *Here:* the resource is described in that graph too. *For Jena:* the handler would
      take the graph by its node. *Fixed in the reference* on stock Jena 6.4.0, which has a handler of its own
      (`GraphAnswers`; 2026-12-24).
- [ ] **SPARQL-array: a sequence in a triple term fails where it is written or ordered.** On stock Jena 6.4.0
      `STR(TRIPLE(:a, :t, SEQ(1)))` is HTTP 400, `Unknown node type`, and so are `ORDER BY`, `MIN` and `MAX` of
      such terms, `Compare: ...`; the reference on Jena's `rdf-array` fork answered them, and does so here. An
      error of the expression would be SPARQL's, and no reason to refuse the query. Found 2026-12-24.
- [x] **SPARQL: a triple pattern with more than four variables fails.** A nested triple-term pattern,
      `?r ex:says <<( ?s ex:says <<( ?a ?b ?c )>> )>>`, binds five in one pattern; the main line's
      `BindingNodeId` holds four (`IllegalStateException`, HTTP 500). *Fixed in the v7 reference*, which
      answers it as we do (`testdata/sparql/sq.rq`, 2026-12-14).
- [ ] **SPARQL: where Jena does not answer as the W3C suites say** (`testdata/sparql-suites/expected.txt`; 6.3.0
      and 6.4.0). `HAVING (COUNT(*) > 1) (COUNT(*) < 3)` applies the first condition only
      (`agg-multiple-having`; ours both). `MINUTES`, `HOURS`, `DAY`, `MONTH`, `SECONDS` keep the digits the
      dateTime has, `"02"^^xsd:integer` - the right value, not the canonical form (ours `2`). Two more are ways of
      its own, taken here too since 2026-12-24: `"1" + "2"` is `"12"` (ARQ's string `+`, `plus-1-corrected` and
      `plus-2-corrected`), and `!!"a"@en` is `true` (`not-not`, after the draft of SPARQL 1.2). (Jena 6.2.0 also
      made a triple term with a literal or a triple term as its subject in `TRIPLE()`, and refused a `VALUES`
      variable in the `SELECT` of a grouped query: 6.3.0 does neither.) *For Jena:* each a test of rdf-tests to
      run.
- [ ] **The directory endpoint's `/rdf` tells every client where the server keeps its files.** The
      metadata model links each resource to its file with `owl:sameAs <file:///C:/...>`, and the servlet
      withholds those - "server-local URIs must never leave the server" - but `/rdf` serves the same model
      to SPARQL whole: `SELECT ?f { ?r owl:sameAs ?f }` lists the absolute paths. Ours leaves those
      statements out of `/rdf`. *For BeakGraph:* filter them there too.
- [ ] **SPARQL-array: `ORDER BY` sorts sequences by the lexical forms of their elements.** By
      `NodeCmp.compareRDFTerms` `SEQ(10)` is before `SEQ(9)`, for `MIN` and `MAX` too. The design says
      element by element, as terms, so that the order of a store's ids is the one of `ORDER BY`
      (`RDFARRY.md`, D3 and §3.3); it is not. *Here:* by value, as the ids are.
- [ ] **SPARQL: `BNODE(str)` is a new node in each expression of a solution.** SPARQL gives one node
      for one string within a solution; Jena's `E_BNode` keys its map on the identity of the binding
      it is given, and each expression of `SELECT (BNODE(?s) AS ?a) (BNODE(?s) AS ?b)` is given another.
      The W3C suite's `bnode01` fails in the reference; here it passes.
- [ ] **SPARQL: a zero-length path between a term and itself needs the term in a triple.**
      `ASK { ex:nobody ex:knows* ex:nobody }` is false in Jena where `ex:nobody` is in no triple, though
      `ex:nobody ex:knows* ?x` gives it (SPARQL 1.1 §18.4: the term is in its own ALP). True here.
- [ ] **JSON-LD export fails on a list whose element is a list that ends at once.** Titanium's
      `fromRdf` turns each `rdf:nil` it meets into the end of a list, one after the other; a list taken
      into an outer list first has its nodes removed, and the next `rdf:nil` asks a removed node for its
      `@id`: a `NullPointerException`, and `-export JSON-LD` fails (`( () )`, `( (1) () )`; 20 of the
      suites' stores). *Here:* the same failure, so that what is exported is what the reference exports.
      *For Titanium:* skip a usage whose subject is gone.
- [ ] **Not a defect, but a trap:** Jena does not use the JDK's `XMLGregorianCalendar`. It has its own
      older copy of Xerces' JAXP classes, in which hour 24 stays 24 (so `24:00:00` sorts after
      `23:59:59` in its own timezone), year 0000 is a year, and `--MM--` is a gMonth. SPEC §6.2 says
      "compare as instants"; an implementer who reads that with the JDK, or with XSD 1.1, in mind
      writes a different order. Worth a paragraph in the specification.

## How to check against the reference

```
# build a store with the reference, in each container
java -jar BeakGraph-0.20.0.jar -src data.trig -dest data.h5
java -jar BeakGraph-0.20.0.jar -src data.trig -dest data.zarr
java -jar BeakGraph-0.20.0.jar -src data.trig -dest data.zarr.zip
# with rdf-array on (-rdfarray true), format v7; without, v6 (a jar from before 2026-12-18 has no such
# option: rdf-array is always on in it, or not there)
java -jar BeakGraph-0.20.0.jar -rdfarray true -src data.trig -dest data.h5

# the two oracles for a store written here
java -jar BeakGraph-0.20.0.jar -verify ours.h5 -deep
java -jar BeakGraph-0.20.0.jar -src ours.h5 -export NQ
```

`BEAKGRAPH_REF_JAR` names the jar for the tests that run it; without it they are skipped and say so.

SPARQL answers come from the reference's endpoint, `java -jar BeakGraph-0.20.0.jar -endpoint data.h5
-port 18431`, at `http://localhost:18431/rdf/query`: JSON, XML or CSV results (no TSV), N-Triples for a
graph. It caches answers by the parsed query, so a timing must change the query (a `LIMIT` that cuts
nothing), not only a comment. `testdata/sparql/make_expected.py` records a query set's answers.

Building the reference: BeakGraph 0.20.0's `master` branch, `github.com/ebremer/BeakGraph`, on stock Jena
(6.4.0 since 2026-12-18), with Falcon 0.3.0 (`github.com/ebremer/falcon`, tag `0.3.0`: `mvn install -pl
core,hdf5,zarr -am`). It writes v6, or v7 and v8 with `-rdfarray true`. Before 2026-12-18 format v7 was the
`rdfarray` branch's, on a build of Jena's `rdf-array` branch (`6.3.0-array-SNAPSHOT`), and `master` wrote
v6 with no sequences, as `testdata/export/` uses it.

On this machine (2026-12-20) the jar at hand is `master`'s of 2026-12-18, on Jena 6.4.0. With rdf-array on
it does with the suites, the probes and the W3C SPARQL queries what the one before it was recorded doing;
with it off, what `testdata/suites/expected-off.txt` and `testdata/sparql-suites/reference-off.json` say.

Before that (2026-12-14) the jar at hand is the v7 reference, formats v7 and v8: built from the
`rdfarray` branch on 2026-11-25, after its format-v8 work (`-arrays-only`, sequence patterns matched by
term), with the Jena fork inside it (`jena-arq` 6.3.0-array-SNAPSHOT, installed in the local Maven
repository). Some fixtures and answers were recorded with a v6 build of the main line before this was
noticed; each says which reference made it.

## Out of scope

- Writing stores in format versions below 7, or the legacy spatial entries.
- A Jena binding: the Java reference is the Jena implementation.
- SPARQL Update: a store is read-only.
- Bit parity of zstd frames, of HDF5 metadata bytes, and of the Java2D-dependent shape features.
