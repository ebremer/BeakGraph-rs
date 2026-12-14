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
// `unsafe` is for the two memory mappings alone: the store read (`io.rs`) and
// the blank node labels spilled to a file (`labels.rs`), each allowed where it is.
#![deny(unsafe_code)]
// Every public item documented: `cargo ci` turns the warning into an error.
#![warn(missing_docs)]

pub mod arrays;
pub mod bits;
mod cache;
pub mod cdt;
pub mod container;
pub mod convert;
pub mod dict;
#[cfg(feature = "endpoint")]
pub mod endpoint;
pub mod error;
pub mod export;
pub mod find;
pub mod index;
pub mod ingest;
#[cfg(feature = "oxrdf")]
pub mod interop;
pub mod io;
pub mod iri;
pub mod javafmt;
mod labels;
pub mod order;
pub mod par;
pub mod rdf;
pub mod remote;
#[cfg(feature = "sparql")]
pub mod sparql;
pub mod spatial;
pub mod store;
pub mod term;
pub mod verify;
pub mod void;
pub mod writer;

pub use error::{Error, Result};
pub use find::QuadsMatching;
pub use store::{BeakGraph, Checked, QuadIds};
pub use term::{Direction, Literal, Quad, Term, TripleTerm};
