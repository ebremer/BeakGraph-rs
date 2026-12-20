//! The integration tests of the `beakgraph` library, under `tests/`: its stores, exports, SPARQL and
//! endpoint against the fixtures of `testdata/` and, with `BEAKGRAPH_REF_JAR` set, the Java reference.
//! A crate of its own, never published, so that the library's package holds no tests it cannot run.

use beakgraph::convert::BuildOptions;
use beakgraph::rdf::ReadOptions;

/// The default build but for rdf-array, which is on: how the reference's v7 fixtures were built.
pub fn with_sequences() -> BuildOptions {
    let mut o = BuildOptions::default();
    o.rdf_array = true;
    o
}

/// A document read with rdf-array on: a collection is one sequence term.
pub fn reading_sequences() -> ReadOptions {
    let mut o = ReadOptions::default();
    o.rdf_array = true;
    o
}
