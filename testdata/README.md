# Test data

Stores built by the **reference implementation** (BeakGraph 0.20.0 on Falcon 0.3.0, `java -jar
BeakGraph-0.20.0.jar`), and what they were built from. The tests read them as the oracle: a
round trip through our own reader proves little (TODO.md, ground rule 3).

| Directory | Source | Built by the reference | What it is for |
|---|---|---|---|
| `appendix_a/` | `appendixA.trig`, the worked example of SPECIFICATIONS.md Appendix A | `.h5`, `.zarr`, `.zarr.zip`, and its `-export NQ -base http://example.org/base/doc` | every container; the bytes the specification prints |
| `rich/` | `rich.trig`: value-typed numbers and their Java spellings, every value space, triple terms, sequences, base directions, relative IRIs, fragments of 64 bytes and more | `.h5`, `.zarr`, `.zarr.zip`, `-export NQ -base http://example.org/base/dir/doc.trig` | extraction of every kind of row |
| `gen/` | `gen.src.nq.gz`, 40,000 quads in 12 graphs (`make_gen.py`, seeded) | `gen.h5`, `gen.zarr`, `gen.nq.gz` (its export) | several blocks in every id sequence, several superblocks in every bitmap; writer parity |
| `stress/` | `stress.nt.gz`, 5,780 literals on the edges of every value space, and `stress_tz.nt.gz`, the kinds that wrap around in one timezone (`gen_stress.py`, seeded) | `stress.h5`, `stress_tz.h5` | the term order: a dictionary is the reference's sort of its terms |
| `order/` | `pairs.nt`, 660 literals | `pairs.out`: the reference's own comparator on every pair, and its value space for each (`Oracle.java`, run with the reference jar on the class path) | the term order, pair by pair, where no sorted dictionary can show it |
| `write/` | `appendixA.src.nq`, `rich.src.nq` (the reference's exports above), `stress/stress.nt.gz`, an empty source | `*.zarr` built from those line-based sources; `rich-seqindex.zarr` from `rich.src.nq` with `-seqindex` (2026-12-14) | writer parity: our store from a source against the reference's from the same source |
| `suites/` | 3,628 documents: the W3C RDF 1.1 and 1.2 suites for Turtle, TriG, N-Triples, N-Quads and RDF/XML, the rdf-array suite, and the JSON-LD documents of the W3C JSON-LD API suite (its own README) | `expected.txt`: refused, or the store's export, for each | the parsers |
| `probes/` | 489 small sources written by `probes/make_probes.py`, each to ask the reference one question the suites do not: 306 RDF/XML documents (entities, encodings, the document type declaration, Jena's parser, IRIs, language tags), 144 JSON-LD documents (numbers, JSON itself, contexts from files, IRIs, language tags, the order of blank nodes) and 39 sources by name (a `#` in a file name, IRIs that are none, ZIP archives) | `expected.txt`, as for the suites | the parsers, the choice of a syntax, archives |
| `export/` | four small sources (`src/`): triples, quads, named graphs only, nothing | `.h5` stores and their `-export TTL` and `-export TRIG`, with and without `-base`; the TriG of `gen` | Turtle and TriG export, byte for byte. Built by the reference's main line (format v6): see `export/README.md` |
| `sparql/` | `src.trig`: typed numbers, tags in mixed case, triple terms, named graphs that share triples; and two query sets, 235 queries; `graphs/`, 41 `CONSTRUCT` and `DESCRIBE` queries | `sq.h5`; its SPARQL endpoint's answer to each query (`make_expected.py`), and to 16 over `export/quads.h5` served under a base; `graphs/`, its N-Triples, Turtle, JSON-LD and RDF/XML bytes, and `graphs/rdfxml/`, 15 more for RDF/XML over `rx.h5` | SPARQL: the dataset, the terms that go out, triple terms, `DESCRIBE`, stored terms, `GRAPH` scoping; graph answers' order, Turtle, JSON-LD and RDF/XML. Built by the reference's main line (format v6): see `sparql/README.md`. `sparql/frame/`: two stores of feature collections, 12 queries, and the v7 reference's plain and `user-profile` JSON-LD answers to each (`sparql/frame/README.md`) |
| `java/` | `Gen.java`; `RemoteOpen.java`, run by `tests/endpoint.rs` with the reference jar on the class path; `ListFunctions.java`, which lists the functions the reference's SPARQL engine has (`crates/beakgraph/src/sparql/jena-functions.txt`, checked by `tests/sparql.rs`); `Replace.java`, which asks Jena's own code for `REPLACE` | `double_to_string.txt`, `float_to_string.txt`: `Double.toString` / `Float.toString` of some 8,700 values; `RemoteOpen` opens a store over HTTP with the reference's reader; `replace.txt`: 5,814 `REPLACE`s and what each gives, or that it is an error | the lexical forms of numbers stored by value (SPEC §7.7); stores served by our endpoint, read by the reference; how a replacement is read (`sparql/steps.rs`) |
| `export/jsonld/` | 13 sources (`src/`): literals of every kind, lists, `rdf:JSON`, many named graphs, relative IRIs | their `.h5` stores and `-export JSON-LD` of each (with `-base` in `base/`) | JSON-LD export, byte for byte (see its README) |
| `void/` | `void.trig`, and 140,000 quads the test writes | the statistics graph of its `-void`, `-void -voidbase`, `-voidsketch` stores (`*.reference.nt`, see `void/README.md`) | the VoID statistics, the sketch's estimates |
| `v3-v5/` | the reference's stores of `gen`, `appendix_a` and `sparql` | every id sequence decoded and written again single-width, at a v5 writer's widths, and stamped 3, 4 and 5 as their features allow (`make.py`, h5py) | the layout of format versions 3 to 5, which the reference reads as it reads the originals (`tests/older_versions.rs`) |
| `libhdf5/` | the reference's stores of `appendix_a` and `rich` | copied object for object by libhdf5 through h5py (`make.py`): its oldest layout (superblock 0, object headers 1, symbol-table groups), its newest (superblock 3, object headers 2, dense link storage), and attributes of every integer width and both byte orders, and strings | HDF5 layouts Falcon does not write (`tests/libhdf5.rs`) |
| `spatial/` | `geo.trig`: 35 geometries of every kind, the ones JTS refuses among them; `sf.rq`, 15 `geof:sfIntersects` queries | `geo.h5`, built with `-spatial`; its endpoint's answers, `sf.expected.json` (see its README) | the Hilbert cell index and `geof:sfIntersects` (`tests/spatial.rs`) |
| `turtle-pretty/` | 8 small graphs in N-Triples, their prefixes in `# prefix` lines: nested blank nodes, lists (nested, of blank nodes, linked twice, ill-formed), a blank node no statement points at, long subjects and predicates, the predicate order | `NN.ttl`: Jena's pretty Turtle writer (`RDFFormat.TURTLE_PRETTY`, which the reference's directory endpoint writes) over a default model of each, by `Pretty.java` with the reference jar on the class path | the endpoint's Turtle, byte for byte (`tests/turtle_pretty.rs`) |
| `fuzz/` | inputs the fuzzer once failed on, one directory a target (`examples/fuzz.rs`) | - | replayed before every fuzz run: each stays fixed |
| `tls/` | a throwaway certificate authority and a server certificate for `localhost`, `127.0.0.1` and `::1` (its README) | - | HTTPS, refused then trusted (`tests/https.rs`) |

To rebuild a store: `java -jar BeakGraph-0.20.0.jar -src <source> -dest <name>.h5` (or `.zarr`,
`.zarr.zip`). The stores of format v7 and v8 were built with rdf-array on: a jar of 2026-12-18 or later
needs `-rdfarray true` for them, and writes v6 without it. The reference writes the same bytes for the same source on one platform, but for the
zstd frames inside string dictionaries, which differ between its native and its Java codec
(SPECIFICATIONS.md §5.4); these stores were built on Windows, with the Java codec.

The reference cannot build a store from some inputs these generators were first written with:
see TODO.md, "Defects found in the reference".

`make_expected.py` writes an `expected.txt` from a run of the reference over a copy of the tree: its
head says how.
