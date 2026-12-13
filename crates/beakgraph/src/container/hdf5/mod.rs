//! The HDF5 container (SPEC §3): groups, 1-dimensional datasets of 8-bit
//! integers in contiguous layout and without filters, and scalar integer
//! attributes. Written here in pure Rust, for that profile; the bytes of a
//! dataset are read where they lie in the file.

mod checksum;
mod reader;
mod writer;

pub use reader::{read_tree, read_tree_remote};
pub(crate) use writer::Hdf5Sink;

/// The eight bytes every HDF5 superblock starts with.
pub const SIGNATURE: [u8; 8] = *b"\x89HDF\r\n\x1a\n";

/// The "undefined address": all bits set.
pub const UNDEFINED: u64 = u64::MAX;
