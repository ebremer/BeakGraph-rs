BeakGraph-rs is [BeakGraph](https://github.com/ebremer/BeakGraph) in pure Rust: read-only, indexed RDF
datasets - [RDF HDT](https://www.rdfhdt.org/)-style succinct structures, sorted term dictionaries and
bitmap-plus-sequence quad indexes - kept in an [HDF5](https://www.hdfgroup.org/solutions/hdf5/) file or,
the same store, in a [Zarr](https://zarr.dev/) v3 directory or ZIP archive.

The file format is BeakGraph's, unchanged. Stores written by the Java reference are read here, and
stores written here are read by the Java reference: its `-verify -deep` passes on them and its
`-export` gives the source back. There is no C library underneath: HDF5, Zarr, ZIP and zstd are all
Rust.

[Source on GitHub](https://github.com/ebremer/BeakGraph-rs) ·
[Compatibility](COMPATIBILITY.md) ·
[Performance](performance.md) ·
[Defects found in the reference](reference-patches/) ·
[Changelog](https://github.com/ebremer/BeakGraph-rs/blob/main/CHANGELOG.md) ·
[Plan](https://github.com/ebremer/BeakGraph-rs/blob/main/TODO.md)

## What it does

- **Reads** every part of a store, locally or in place over `http:` and `https:` by range requests:
  every kind of term (IRIs, blank nodes, literals, RDF 1.2 triple terms, RDF-array sequences), both
  indexes, every pattern shape on ids or on terms, counts off the index.
- **Writes** the reference's stores, dataset for dataset, from Turtle, TriG, N-Triples, N-Quads,
  RDF/XML and JSON-LD: in memory on every processor, or sorting on disk with bounded memory; with the
  VoID statistics and the spatial index on request.
- **Exports** N-Triples, N-Quads, Turtle, TriG and JSON-LD, each the bytes of the reference's export.
- **Answers SPARQL** 1.1 and 1.2, and SPARQL-array when it is turned on, on the store's ids, as the reference answers:
  from the command line, from your code, or from an endpoint that serves one store, or a whole
  directory as W3C Linked Web Storage, with the reference's query page.

RDF-array sequences - a collection `( 1 2 )` as one term - are off unless `-rdfarray true` turns them on,
as in the reference: off, a collection is an `rdf:first`/`rdf:rest` list and stores are format v6.

**Status: early.** Nothing is released yet: the crates are at 0.1.0 and not on crates.io, and the
library's API may still change. Reading is complete for the canonical format.

## Getting it

From source, with Rust 1.97 or later, and a checkout of [Multara](https://github.com/ebremer/Multara) beside it:

```
git clone https://github.com/ebremer/BeakGraph-rs
cd BeakGraph-rs
cargo build --release          # target/release/beakgraph
```

## The command line

The options are the reference tool's, so a script written for one runs with the other.

```
beakgraph -src data.ttl -dest data.h5           # one HDF5 file (.zarr, .zarr.zip: Zarr)
beakgraph -src data.ttl -dest data.h5 -force -void   # again, with the VoID statistics, which the planner uses
beakgraph -src data.h5 -export NQ               # -> data.nq
beakgraph -verify stores/ -deep                 # OK / FAIL each store

beakgraph -src data.h5 -query 'SELECT * WHERE { ?s ?p ?o } LIMIT 10'
beakgraph -src data.h5 -query q.rq -results JSON -dest out.srj
beakgraph -src http://host/data.h5 -query q.rq  # a store read in place over HTTP

beakgraph -endpoint data.h5 -port 8888          # SPARQL at http://localhost:8888/rdf
```

## In your code

The library is the crate `beakgraph` (the command line is `beakgraph-cli`).

```rust
use beakgraph::{BeakGraph, Term};

let bg = BeakGraph::open("data.h5")?;   // or .zarr, .zarr.zip, an http: URL (https: with the feature)
let s = Term::iri("http://example.org/s");
// None is a variable; a count comes off the index, without a scan.
let n = bg.count(None, Some(&s), None, None)?;
for quad in bg.quads_matching(None, Some(&s), None, None)? {
    println!("{}", quad?);              // an N-Quads line
}
```

With the `sparql` feature:

```rust
use beakgraph::sparql::{QueryResultsFormat, write_results};

let results = bg.query("SELECT ?g (COUNT(*) AS ?n) WHERE { GRAPH ?g { ?s ?p ?o } } GROUP BY ?g")?;
write_results(results, QueryResultsFormat::Json, std::io::stdout().lock())?;
```

The API documentation, with examples that run as tests, is `cargo doc --open` until the crates are on
docs.rs.

## Held to the reference

Compatibility is tested, not assumed. Stores built by the Java reference are the test data, and the
tests compare against them: the bytes of its exports, its stores dataset for dataset, what libhdf5 and
zarr-python read of ours, 3,628 documents of the W3C RDF and JSON-LD suites, the W3C SPARQL query
suites (1,082 of 1,090 tests pass), the rdf-array suite, and the reference endpoint's answers, request
for request. [Compatibility](COMPATIBILITY.md) is the matrix, test by test.

That testing also found defects in the reference and in Jena; [the patches and issue
texts](reference-patches/) are here.

## Speed

On the 108 example queries of the OKN registry that both answer, over the same 684 GB store of OKN's
graphs and Wikidata on the same machine, BeakGraph-rs takes 28.6 s where the Java reference takes 615 s:
faster on 100 queries, within 10% on the other 8. [Performance](performance.md) has the details and how they were
measured.

## License

MIT. The Java reference is Apache-2.0; this is an independent implementation of its file format. See
[`LICENSE`](https://github.com/ebremer/BeakGraph-rs/blob/main/LICENSE) and, for the test suites and the
bundled query page, the
[README](https://github.com/ebremer/BeakGraph-rs/blob/main/README.md#license).
