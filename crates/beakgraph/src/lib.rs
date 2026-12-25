//! BeakGraph in pure Rust.
//!
//! A BeakGraph store is a read-only, indexed RDF dataset: sorted term
//! dictionaries and two bitmap-plus-sequence quad indexes (`GSPO`, `GPOS`),
//! kept as named byte arrays with integer attributes in an HDF5 file or in a
//! Zarr v3 hierarchy. The format is that of the Java reference
//! implementation, <https://github.com/ebremer/BeakGraph>; its
//! `SPECIFICATIONS.md` is cited throughout as "SPEC §n".
//!
//! # Reading a store
//!
//! ```
//! use beakgraph::{BeakGraph, Term};
//!
//! // The worked example of the specification's Appendix A, as the reference wrote it.
//! let bg = BeakGraph::open("../../testdata/appendix_a/appendixA.h5")?;
//! let s1 = Term::iri("http://ex/s1");
//! // `None` is a variable; a count comes off the index, without a scan.
//! assert_eq!(bg.count(None, Some(&s1), None, None)?, 18);
//! for quad in bg.quads_matching(None, Some(&s1), Some(&Term::iri("http://ex/lang")), None)? {
//!     println!("{}", quad?); // an N-Quads line
//! }
//! # Ok::<_, beakgraph::Error>(())
//! ```
//!
//! # Building one
//!
//! ```
//! use beakgraph::BeakGraph;
//! use beakgraph::convert::{BuildOptions, convert_with};
//!
//! let dir = std::env::temp_dir().join(format!("beakgraph-doc-{}", std::process::id()));
//! std::fs::create_dir_all(&dir)?;
//! let source = dir.join("data.ttl");
//! std::fs::write(&source, "<http://ex/s> <http://ex/p> \"o\", 42 .\n")?;
//! // In memory, on every processor; `BuildOptions` has the statistics, the spatial index,
//! // building on disk with bounded memory. The container is told by the name: .h5, .zarr, .zarr.zip.
//! let dest = dir.join("data.h5");
//! convert_with(&[source.as_path()], None, &dest, None, &BuildOptions::default())?;
//! assert_eq!(BeakGraph::open(&dest)?.num_quads(), 2);
//! # std::fs::remove_dir_all(&dir)?;
//! # Ok::<_, Box<dyn std::error::Error>>(())
//! ```
//!
//! # RDF-array
//!
//! A Turtle or TriG collection, `( 1 2 )`, is an `rdf:first` / `rdf:rest` list, as in RDF 1.2, and
//! stores are format v6. RDF-array makes it one term, a sequence, adds SPARQL-array to SPARQL, and
//! makes stores format v7. It is off until it is turned on, each place on its own:
//! [`convert::BuildOptions::rdf_array`] for a build, [`BeakGraph::set_rdf_array`] for the queries
//! of an open store, `endpoint::Config::rdf_array` for an endpoint, [`rdf::ReadOptions::rdf_array`]
//! for a document read on its own. The sequences of a store that holds some are read either way.
//!
//! # API
//!
//! The API is what this documentation shows: the crate root's types, and the
//! modules listed below it - building ([`convert`], [`writer`], [`ingest`],
//! [`rdf`], [`void`]), exporting ([`export`]), checking ([`verify`]), the
//! dictionary by ids ([`dict`]), the count of what a query holds ([`memory`]),
//! and with their features SPARQL (`sparql`), the endpoint (`endpoint`) and
//! oxrdf's model (`interop`). Until 1.0 a
//! release that changes it is a new minor version (0.2 after 0.1). What the
//! documentation does not show - modules and items marked hidden, which this
//! workspace's command line and tests use - is no part of it and may change in
//! any release. Errors, the public enums and the option structs are
//! `#[non_exhaustive]`: match them with a wildcard, and make an option struct
//! from its `Default`, then set its fields.
// `unsafe` is for the two memory mappings - the store read (`io.rs`) and the
// blank node labels spilled to a file (`labels.rs`) - and for the allocator that
// counts what a query holds (`memory.rs`), each allowed where it is.
#![deny(unsafe_code)]
// Every public item documented: `cargo ci` turns the warning into an error.
#![warn(missing_docs)]

// The API: what these modules and the re-exports below make public, but for
// what the documentation hides.
pub mod convert;
pub mod dict;
#[cfg(feature = "endpoint")]
pub mod endpoint;
pub mod export;
pub mod ingest;
#[cfg(feature = "oxrdf")]
pub mod interop;
pub mod memory;
pub mod rdf;
#[cfg(feature = "sparql")]
pub mod sparql;
pub mod term;
pub mod verify;
pub mod void;
pub mod writer;

// The implementation: public for this workspace's command line, tests and
// tools, hidden from the documentation, and no part of the API (see "API").
#[doc(hidden)]
pub mod arrays;
#[doc(hidden)]
pub mod bits;
mod cache;
#[doc(hidden)]
pub mod cdt;
#[doc(hidden)]
pub mod container;
#[doc(hidden)]
pub mod error;
#[doc(hidden)]
pub mod find;
#[doc(hidden)]
pub mod index;
#[doc(hidden)]
pub mod io;
#[doc(hidden)]
pub mod iri;
#[doc(hidden)]
pub mod javafmt;
mod labels;
#[doc(hidden)]
pub mod order;
#[doc(hidden)]
pub mod par;
#[doc(hidden)]
pub mod remote;
#[doc(hidden)]
pub mod spatial;
#[doc(hidden)]
pub mod store;

pub use container::Container;
pub use error::{Error, Result};
pub use find::QuadsMatching;
pub use remote::Blocks;
pub use store::{
    ARRAYS_ONLY_FORMAT_VERSION, BeakGraph, Checked, FORMAT_VERSION, MAX_FORMAT_VERSION, NO_RDF_ARRAY_FORMAT_VERSION, QuadIdIter, QuadIds,
    TIMELINE_FORMAT_VERSION, UnionQuadIds,
};
pub use term::{Direction, Literal, Quad, Term, TripleTerm};
