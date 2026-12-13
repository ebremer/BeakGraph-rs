//! BeakGraph in pure Rust.
//!
//! A BeakGraph store is a read-only, indexed RDF dataset: sorted term
//! dictionaries and two bitmap-plus-sequence quad indexes (`GSPO`, `GPOS`),
//! kept as named byte arrays with integer attributes in an HDF5 file or in a
//! Zarr v3 hierarchy. The format is that of the Java reference
//! implementation, <https://github.com/ebremer/BeakGraph>; its
//! `SPECIFICATIONS.md` is cited throughout as "SPEC §n".

pub mod alloc;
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
