//! The HDF5 container (SPEC §3): groups, 1-dimensional datasets of 8-bit
//! integers in contiguous layout and without filters, scalar integer and
//! string attributes, and the typed arrays of `/.BG/arrays`. Read and written
//! by Multara's HDF5 library (`multara-hdf5`), in pure Rust: every file that
//! HDF5 writes is read, and the bytes of a dataset where they lie in the file.

mod reader;
mod writer;

pub(crate) use reader::Elements;
pub use reader::{read_tree, read_tree_remote};
pub(crate) use writer::Hdf5Sink;
