# BeakGraph-rs

[BeakGraph](https://github.com/ebremer/BeakGraph) in pure Rust: read-only, indexed RDF datasets -
[RDF HDT](https://www.rdfhdt.org/)-style succinct structures, sorted term dictionaries and
bitmap-plus-sequence quad indexes - kept in an [HDF5](https://www.hdfgroup.org/solutions/hdf5/) file
or, the same store, in a [Zarr](https://zarr.dev/) v3 directory or ZIP archive.

The file format is BeakGraph's, unchanged (its `SPECIFICATIONS.md`, format v6, or v7 with RDF-array
sequences, which are off unless [turned on](#rdf-array)). Stores written by the
Java reference are read here, and stores written here are read by the Java reference: its
`-verify -deep` passes on them and its `-export` gives the source back. One kind of store is an
exception, [format v9](https://github.com/ebremer/BeakGraph-rs/blob/main/docs/COMPATIBILITY.md#format-versions):
it holds dates or times of several timezones that no version before can order. There is no C library
underneath: HDF5 and Zarr (Multara's `multara-hdf5` and `multara-zarr`), ZIP and zstd are all Rust.

The project's site, with the compatibility matrix and the performance against the Java reference, is
<https://ebremer.github.io/BeakGraph-rs/> (from [`docs/`](https://github.com/ebremer/BeakGraph-rs/tree/main/docs)).

**Status: early.** Reading is complete for the canonical format; writing works from every syntax the
reference takes: Turtle, TriG, N-Triples, N-Quads, RDF/XML and JSON-LD. SPARQL 1.1 and 1.2 queries,
SPARQL-array among them when it is turned on, run on the store's ids, from the command line or the endpoint, which serves
one store or a whole directory as Linked Web Storage; a store is read locally or in place over HTTP;
builds write the VoID statistics and the spatial index on request, in memory on every processor or
sorting on disk with bounded memory; export writes every syntax the reference does. Native arrays are
not written yet. [`TODO.md`](https://github.com/ebremer/BeakGraph-rs/blob/main/TODO.md) is the plan and the
state of it, step by step.

## What works

| | |
|---|---|
| Containers | HDF5, Zarr v3 directory store, Zarr in one ZIP archive: read and written. A Zarr tree or archive written here is the reference's byte for byte; an HDF5 file written here is read by the reference and by libhdf5, its raw typed arrays the reference's bytes. HDF5 and Zarr are read and written by Multara's libraries, which read every layout and index HDF5 writes, and HDF5's own filters, and every Zarr codec but Blosc and LZ4 |
| Reading | every dictionary row (IRIs, blank nodes, literals of every kind, RDF 1.2 triple terms, RDF-array sequences), both indexes, every pattern shape on ids or on terms, counts off the index, relative IRIs against the URL a store is served from; a store at an `http://` or `https://` URL read in place by range requests, as the reference reads one (an HDF5 file by its ranges, a Zarr store by its keys; TLS by [rustls](https://crates.io/crates/rustls) on a pure-Rust provider, the `https` feature, on x86-64 and AArch64), a failed read an error at every level, ids included |
| Term order | the format's total order on terms (ids are ranks in it), checked against the reference pair by pair |
| Parsing | Turtle and TriG (RDF 1.2: triple terms, reified triples, annotations, base directions; a collection is an `rdf:first`/`rdf:rest` list, or with `-rdfarray true` one sequence term, as in the reference), N-Triples and N-Quads, RDF/XML (RDF 1.2, on an XML reader of its own), JSON-LD 1.1 (contexts by reference from the tree of sources, and from the network with `-jsonLdRemote`, as the reference loads them); Turtle, TriG and RDF/XML read as streams; each also `.gz`, or the one document of a `.zip` |
| Writing | the reference's datasets, to the byte: in memory on every processor (`-cores`; the same bytes on any number of threads), or sorting on disk with bounded memory (`-method 1/4/5`, `-workdir`, `-spillMB`, ...), the same store again |
| Export | N-Triples, N-Quads, Turtle, TriG and JSON-LD, each the bytes of the reference's export of the same store |
| SPARQL | 1.1 and 1.2 (triple terms), evaluated by [spareval](https://crates.io/crates/spareval) on the store's ids, over the reference's dataset: its default graph, `urn:x-arq:UnionGraph`, `FROM` and `FROM NAMED` merged as it merges them, Jena's `DESCRIBE`; answers ordered as Jena orders them (its comparisons of dates, times and durations, its sort's), its casts and `MIN`/`MAX`; results in JSON, XML, CSV and TSV. Planned as the reference plans: counts, groups and `DISTINCT` off the index, numeric range filters as ranges of ids, joins by index lookups in the order the store's counts favour. With `-rdfarray true`, SPARQL-array over RDF-array sequences: sequence patterns with gaps and slots matched on ids, `UNNEST`, `SEQ`, `SEQLEN`, `isSEQ`, indexes and slices, sequences in every results format |
| Statistics | the VoID / SPARQL service description graph of `-void` (exact) and `-voidsketch` (HyperLogLog past 65,536 nodes a counter, its estimates the reference's to the unit), `-voidbase` |
| Spatial | `-spatial`: the Hilbert cells of each `geo:wktLiteral`'s parts, the reference's cell for cell, and its viewer's pyramid and grid tiles (all but the levels it repairs); `-features`: each polygon's 2-D shape features, those measured on the polygon the reference's to the bit, those on its pixels close; `geof:sfIntersects`, exact and seeded from the cells, answering as the reference's |
| Endpoint | `-endpoint`: one store as a SPARQL 1.1 Protocol endpoint at `/rdf`, or a directory as read-only W3C Linked Web Storage - listings, linksets, the storage description, ranges, conditional requests, every store answering SPARQL at its own URL, the metadata at `/rdf` and cached as `beakgraph.ttl.gz` - with the reference's time limit, result cache and answers, and a limit on the memory of a query, graphs written as Jena's pretty Turtle and RDF/XML writers write them; the reference's query page, YASGUI, at `/sparql/`. HTTP on the standard library |
| Commands | `-rdfarray true\|false` for all of them; convert (per file, `-threads` at once, `-merge`, `-seqindex`, `-void`, `-voidsketch`, `-spatial`, `-features`, `-cores`, `-method`, `-status`), `-export NT\|NQ\|TTL\|TRIG\|JSON-LD`, `-query`, `-endpoint`, `-verify` and `-verify -deep`; `-src http://...` for `-query` and `-export` |

## Building

The command line from crates.io: `cargo install beakgraph-cli` (the program is `beakgraph`). The library
is the crate `beakgraph`. From source:

```
cargo build --release          # target/release/beakgraph
cargo test                     # reads the reference-built stores under testdata/
cargo ci                       # every check, offline: fmt, clippy, rustdoc, the tests, what h5py and
                               # zarr-python read of our stores, a fuzz run, cargo deny
```

`cargo ci` (`xtask/`) is the project's CI, run on this machine; there is no hosted CI. `cargo ci --help`
lists its steps and options: `--ref <jar>` runs the reference too, `--fetch` fetches the locked crates
and the advisory database first (the only step that needs the network), `--linux` runs the same steps
in WSL's Linux. Its `fuzz` step is a short run of the fuzzer over every reader that takes bytes (stores,
each RDF syntax, SPARQL, HTTP requests and responses, URLs); longer runs, and replays of the inputs it
saves, are `cargo run --release -p beakgraph --features endpoint --example fuzz -- --help`. The read path's
benchmarks, the operations of the reference's JMH benchmarks on its synthetic store, are
`cargo run --release -p beakgraph --features sparql --example bench -- --help`.

Rust 1.97 or later, which Multara's libraries ask for; they are found in a checkout of
[Multara](https://github.com/ebremer/Multara) beside this one (`../../projects/Multara` from the
workspace), until it is published. With `BEAKGRAPH_REF_JAR` set to the reference's jar (and Java 25 on the path) the
tests also run the reference over every store they write:

```
BEAKGRAPH_REF_JAR=/path/to/BeakGraph-0.20.0.jar cargo test
```

## Command line

The options are the reference tool's, so a script written for one runs with the other.

```
beakgraph -src data.ttl -dest data.h5           # one HDF5 file
beakgraph -src data.ttl -dest data.zarr         # a Zarr v3 directory store
beakgraph -src data.ttl -dest data.zarr.zip     # that Zarr store in one ZIP archive
beakgraph -src tree/ -dest out/                 # one store a source, mirroring the tree (-zarr, -zip)
beakgraph -src tree/ -dest all.h5 -merge        # one store from all of them
beakgraph -src data.ttl -dest data.h5 -force -void   # again, with the VoID statistics graph (urn:x-beakgraph:void)

beakgraph -src data.h5 -export NQ               # -> data.nq, in the index's order
beakgraph -src data.h5 -export TTL              # -> data.ttl, or data.trig if it has named graphs
beakgraph -src data.h5 -export JSON-LD          # -> data.jsonld
beakgraph -verify stores/ -deep                 # OK / FAIL a store; exit code 2 if any is damaged

beakgraph -src data.h5 -query 'SELECT * WHERE { ?s ?p ?o } LIMIT 10'   # TSV on standard output
beakgraph -src data.h5 -query q.rq -results JSON -dest out.srj          # JSON, XML, CSV or TSV
beakgraph -src data.h5 -query q.rq -explain     # the plan, each step with its rows and time
beakgraph -src data.h5 -query q.rq -plain       # spareval's plan alone, for comparison
beakgraph -src http://host/data.h5 -query q.rq  # a store read in place over HTTP

beakgraph -endpoint data.h5 -port 8888          # SPARQL at http://localhost:8888/rdf
beakgraph -endpoint stores/ -timeout 60         # the directory as storage: every store at its URL
beakgraph -endpoint data.h5 -memoryMB 8192      # a query may hold 8 GB, not 4; past it, 503
```

A store that is there already is passed over unless `-force` says to rebuild it, for one source as for a
tree of them, as the reference does; `-merge` always writes its store, and `-export` its file.

`-query` is this tool's own (the reference answers SPARQL only from its endpoint, `-endpoint`).

### RDF-array

RDF-array makes a collection, `( 1 2 )`, one term - a sequence - instead of a list of triples. It is off
unless `-rdfarray true` turns it on, as in the reference:

```
beakgraph -rdfarray true -src data.ttl -dest data.h5                    # sequences, format v7
beakgraph -rdfarray true -src data.ttl -dest data.h5 -force -arrays -seqindex  # again, with the native arrays, the element index
beakgraph -rdfarray true -src data.h5 -query 'SELECT * { ?s ?p ( 1 ?x ... ) }'
beakgraph -rdfarray true -endpoint data.h5
```

| | Off, the default | `-rdfarray true` |
|---|---|---|
| Turtle, TriG | a collection is an `rdf:first`/`rdf:rest` list, `()` is `rdf:nil` | a collection is one sequence term, `undef` in it an empty slot |
| N-Triples, N-Quads | `( ... )` is an error | `( ... )` is a sequence |
| SPARQL | a collection is a list; the rest of SPARQL-array (`UNNEST`, `SEQ`, gaps, `s[i]`, ...) is an error | SPARQL-array |
| Stores | format v6, which builds before v7 read | format v7; v8 with `-arrays-only` |
| `-seqindex`, `-arrays`, `-arrays-only` | an error | written |

RDF/XML's and JSON-LD's lists are lists either way. So is what is read of a store: the sequences it holds
are found, exported and given in query results with RDF-array off too; only a query cannot spell one. A
store of lists is therefore to be queried with it off, and a store of sequences with it on.

## In your code

```rust
use beakgraph::BeakGraph;

let bg = BeakGraph::open("data.h5")?;           // or a .zarr directory, or a .zarr.zip archive
for graph in bg.graph_ids() {
    // every quad of the graph, as ids, in GSPO order; bind positions to narrow it
    for ids in bg.quad_ids(graph, None, None, None) {
        let quad = bg.quad(ids)?;
        println!("{} {} {} {}", quad.subject, quad.predicate, quad.object, quad.graph);
    }
}

// a term's id is its rank in the format's term order: found by binary search
let id = bg.dictionary().locate(beakgraph::dict::IdSpace::Entity, &beakgraph::Term::iri("http://example.org/s"))?;

// by terms: None is a variable; counts come off the index without a scan
let s = beakgraph::Term::iri("http://example.org/s");
for quad in bg.quads_matching(None, Some(&s), None, None)? {
    println!("{}", quad?);                      // an N-Quads line
}
let n = bg.count(None, Some(&s), None, None)?;

// served from a URL: relative IRIs go out resolved, and are found by their absolute form
let bg = BeakGraph::open("data.h5")?.with_base("https://example.org/data/data.h5")?;

// or read from where it is served, by range requests (its URL is then its base)
let bg = BeakGraph::open("http://example.org/data/data.h5")?;
```

With the `oxrdf` feature, `Term::to_oxrdf` / `Term::from_oxrdf` and `Quad::to_oxrdf` / `Quad::from_oxrdf`
convert to and from [oxrdf](https://crates.io/crates/oxrdf)'s model (which has no RDF-array sequences
and no relative IRIs: give the store a base).

With the `sparql` feature (the command line has it):

```rust
use beakgraph::sparql::{QueryOptions, QueryResultsFormat, write_results};

let results = bg.query("SELECT ?g (COUNT(*) AS ?n) WHERE { GRAPH ?g { ?s ?p ?o } } GROUP BY ?g")?;
write_results(results, QueryResultsFormat::Json, std::io::stdout().lock())?;

// the protocol's default-graph-uri and named-graph-uri replace the query's FROM and FROM NAMED
let query = bg.parse_query("SELECT * WHERE { ?s ?p ?o }")?;
let mut options = QueryOptions::default();
options.default_graphs = vec!["http://example.org/g1".into()];
let results = bg.evaluate(&query, &options)?;
```

RDF-array is off in the library too, and turned on each place on its own: `BuildOptions::rdf_array` for a
build, `BeakGraph::set_rdf_array` for an open store's queries, `Config::rdf_array` for an endpoint,
`ReadOptions::rdf_array` for a document read on its own.

Writing: `beakgraph::convert::convert(&[source], None, dest, None)` (`convert_with` and `BuildOptions`
for RDF-array, `-seqindex`, the statistics, the spatial index and its features, the threads, building on disk),
or a `beakgraph::writer::StoreBuilder` fed with quads normalized by `beakgraph::ingest::Normalizer`.
The API docs (`cargo doc --open`) have examples that run as tests.

With the `endpoint` feature (the command line has it), `beakgraph::endpoint::Endpoint::start(Config::new(path))`
serves a store or a directory as `-endpoint` does.

## Compatibility is tested, not assumed

[`docs/COMPATIBILITY.md`](https://github.com/ebremer/BeakGraph-rs/blob/main/docs/COMPATIBILITY.md) is the matrix: each format version, container and part
of a store, read and written, and the test that holds it to the reference. [`CHANGELOG.md`](https://github.com/ebremer/BeakGraph-rs/blob/main/CHANGELOG.md)
records what each stage added. `testdata/` holds stores built by the Java reference, and the tests
compare against them:

- the N-Quads written from our reader are the bytes of the reference's own export, from each container,
  and so are the Turtle and the TriG;
- a store built here from a source equals the reference's store from the same source, dataset for
  dataset and attribute for attribute (the Zarr tree file for file where no zstd frame is involved,
  since SPEC §5.4 leaves a frame's bytes to the encoder), and libhdf5 and zarr-python read it as they
  read the reference's;
- every Turtle, TriG, N-Triples, N-Quads and RDF/XML document of the W3C RDF 1.1 and 1.2 suites, of
  the rdf-array suite, and every JSON-LD document of the W3C JSON-LD API suite - 3,628 in all - is
  refused or stored exactly as the reference refuses or stores it, blank node order included, with
  RDF-array on and with it off; so are
  489 probes of our own, but for seven the reference refuses for reasons of its Java runtime
  (`TODO.md`, the defects);
- of 239 SPARQL queries of our own (`testdata/sparql`), 238 get the reference endpoint's answers - two
  of them where the reference fails and the answer is ours - and one differs, named there: a
  zero-length path, where Jena is not SPARQL; the endpoint's `CONSTRUCT` and `DESCRIBE` answers to 41 more are the reference's bytes
  in N-Triples and Turtle, and in JSON-LD but where Jena's random blank node labels order it
  (`testdata/sparql/graphs`); 47 more give the reference's rows in the reference's order, over a store
  without VoID statistics and one with them, but for one whose `UNION` spareval reorders; and on 384
  more, the store's own planning - counts off the index, range filters as ranges of ids, its join
  order - gives what spareval's plan alone gives;
- the rdf-array contrib suite's 197 SPARQL tests (`testdata/sparql-array`) - sequence patterns,
  slots, `UNNEST`, the functions, the results formats - pass over stores built here, as they pass over
  the reference's; every stored sequence is found again by its elements' ids, and the element index
  of `-seqindex` is the transpose of the sequences it indexes;
- the W3C SPARQL 1.0, 1.1 and 1.2 query suites (`testdata/sparql-suites`) run over stores built here
  from their datasets: 1,079 of 1,090 tests pass (1,078 with RDF-array on), and the reference endpoint, over its own stores of
  the same datasets, answers 595 of their 602 queries as we do. Each other test is listed with the
  reason: the store keeps some numbers by value, a collection is a sequence, or Jena's ways;
- the VoID statistics graph is the reference's, blank nodes aside, for a source of every kind of term
  and for one past the sketch's limit, where the HyperLogLog estimates are equal to the unit
  (`testdata/void`);
- the endpoint answers as the reference's does, request for request: statuses, media types, entity
  tags, `Link` headers and listings of a directory served by both, and the reference's reader opens
  stores over HTTP from ours, an HDF5 file by its ranges and a Zarr store by its keys
  (`tests/endpoint.rs`, with `BEAKGRAPH_REF_JAR`);
- `-export JSON-LD` writes the reference's bytes: on its fixtures, and on the 2,969 stores the reference
  builds from the suites - the same 2,789 files, the same 180 refused (`testdata/export/jsonld`);
- the 2,969 stores the reference builds from the suites' documents are built here the same, dataset for
  dataset, with RDF-array off, and so are the 2,967 it builds with it on (`tests/suite_stores.rs`); a composite literal is refused, or stored, as the reference has it;
- our reader opens stores over HTTP from the reference's endpoint, and its reader opens them from ours,
  and both read what the local copies hold;
- the term order agrees with the reference's comparator on 217,470 pairs of deliberately awkward literals;
- numbers print as `Double.toString` prints them, on 8,700 values printed by a JVM.

That testing found two defects in the reference's term order (timezoned `xsd:time` and friends are
not ordered transitively, which format v9 is for; some literals are classified differently by its writers
and its reader). They are written up in [`TODO.md`](https://github.com/ebremer/BeakGraph-rs/blob/main/TODO.md), "Defects found in the reference".

## License

MIT - see [`LICENSE`](https://github.com/ebremer/BeakGraph-rs/blob/main/LICENSE). (The Java reference is Apache-2.0; this is an independent
implementation of its file format.) The test suites under `testdata/suites/`,
`testdata/sparql-suites/` and `testdata/sparql-array/` are W3C's and rdf-array's, under the W3C
test-suite license: see the `LICENSE.md` in each. The parsers follow
those of Apache Jena and of Titanium JSON-LD (both Apache-2.0), which the reference reads its sources
with: their behaviour, not their code. The query page under `crates/beakgraph/assets/sparql/` is
the reference's: YASGUI (MIT) and the packages bundled with it, each under its own licence - see
`THIRD-PARTY-NOTICES.md` there.
