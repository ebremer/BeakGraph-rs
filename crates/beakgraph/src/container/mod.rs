//! The containers a store is kept in: an HDF5 file (SPEC §3), a Zarr v3
//! directory store, or that Zarr store in one ZIP archive (SPEC §3a).
//!
//! A store is a tree of groups, named byte arrays and integer attributes, and
//! it is the same tree in each container. [`Store::open`] reads it into a
//! [`Group`] of [`Array`]s whose bytes stay where they lie; nothing above this
//! module knows which container it has.

pub mod hdf5;
pub mod typed;
pub mod write;
pub mod zarr;
pub mod zip;

pub use typed::{ElementType, TypedArray, TypedSpec, TypedValues};
pub use write::{AttrValue, StoreWriter, TypedArrayWriter, copy_store, integer_attr};

use std::collections::BTreeMap;
use std::path::Path;

use crate::io::{Data, Mapped};
use crate::{Error, Result};

/// The name of the group that holds a store, in the container's root.
pub const STORE_GROUP: &str = ".BG";

/// Which container a store is kept in.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum Container {
    /// One HDF5 file.
    Hdf5,
    /// A Zarr v3 directory store.
    Zarr,
    /// A Zarr v3 store in one ZIP archive, nothing compressed.
    ZarrZip,
}

impl Container {
    /// The container a path names by its suffix, as the writers choose it:
    /// `*.zip` an archive, `*.zarr` a directory store, anything else HDF5.
    pub fn for_destination(path: &Path) -> Container {
        let name = path.file_name().map(|n| n.to_string_lossy().to_ascii_lowercase()).unwrap_or_default();
        if name.ends_with(".zip") {
            Container::ZarrZip
        } else if name.ends_with(".zarr") {
            Container::Zarr
        } else {
            Container::Hdf5
        }
    }

    /// The suffix the writers give a store they name themselves.
    pub fn suffix(self) -> &'static str {
        match self {
            Container::Hdf5 => ".h5",
            Container::Zarr => ".zarr",
            Container::ZarrZip => ".zarr.zip",
        }
    }
}

impl std::fmt::Display for Container {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Container::Hdf5 => "HDF5",
            Container::Zarr => "ZARR",
            Container::ZarrZip => "ZARR_ZIP",
        })
    }
}

/// An attribute's value.
#[derive(Clone, Debug, PartialEq)]
pub enum Attr {
    /// An integer of any stored width.
    Int(i64),
    /// A string.
    Str(String),
    /// Anything else, described for error messages.
    Other(String),
}

/// The attributes of a node, by name.
pub type Attrs = BTreeMap<String, Attr>;

fn int_attr(attrs: &Attrs, name: &str, path: &str) -> Result<i64> {
    match attrs.get(name) {
        Some(Attr::Int(v)) => Ok(*v),
        Some(other) => Err(Error::format(format!(
            "Attribute '{name}' on '{path}' must be a scalar integer (SPECIFICATIONS.md §3, item 4); found {other:?}"
        ))),
        None => Err(Error::format(format!("Missing attribute '{name}' on '{path}' (SPECIFICATIONS.md §3, item 4)"))),
    }
}

/// A group: named child groups and arrays, and attributes.
#[derive(Clone, Debug, Default)]
pub struct Group {
    pub(crate) path: String,
    pub(crate) attrs: Attrs,
    pub(crate) groups: BTreeMap<String, Group>,
    pub(crate) arrays: BTreeMap<String, Array>,
}

impl Group {
    /// The group's path from the container's root, `/.BG/dictionary` for instance.
    pub fn path(&self) -> &str {
        &self.path
    }

    /// The child group `name`, if there is one.
    pub fn group(&self, name: &str) -> Option<&Group> {
        self.groups.get(name)
    }

    /// The child array `name`, if there is one.
    pub fn array(&self, name: &str) -> Option<&Array> {
        self.arrays.get(name)
    }

    /// The child groups, by name.
    pub fn groups(&self) -> impl Iterator<Item = (&str, &Group)> {
        self.groups.iter().map(|(k, v)| (k.as_str(), v))
    }

    /// The child arrays, by name.
    pub fn arrays(&self) -> impl Iterator<Item = (&str, &Array)> {
        self.arrays.iter().map(|(k, v)| (k.as_str(), v))
    }

    /// The group's attributes.
    pub fn attrs(&self) -> &Attrs {
        &self.attrs
    }

    /// Whether the group has the attribute `name`.
    pub fn has_attr(&self, name: &str) -> bool {
        self.attrs.contains_key(name)
    }

    /// The integer attribute `name`; an error that names it when it is missing or not an integer.
    pub fn int_attr(&self, name: &str) -> Result<i64> {
        int_attr(&self.attrs, name, &self.path)
    }

    /// The string attribute `name`, if the group has one.
    pub fn str_attr(&self, name: &str) -> Option<&str> {
        match self.attrs.get(name) {
            Some(Attr::Str(s)) => Some(s),
            _ => None,
        }
    }
}

/// An array: bytes and attributes.
#[derive(Clone, Debug)]
pub struct Array {
    pub(crate) path: String,
    pub(crate) attrs: Attrs,
    /// The array's bytes, or why it is not one the byte profile reads.
    pub(crate) bytes: std::result::Result<Data, String>,
    /// The array as a typed array of `/.BG/arrays` (SPEC §7.6c), or why it is not one.
    pub(crate) typed: std::result::Result<TypedArray, String>,
}

impl Array {
    /// The array's path from the container's root.
    pub fn path(&self) -> &str {
        &self.path
    }

    /// The array's bytes. An error naming the array and the profile rule when
    /// it is not a plain byte array (chunked or filtered in HDF5; of another
    /// shape, type or codec in Zarr).
    pub fn data(&self) -> Result<Data> {
        self.bytes.clone().map_err(Error::Format)
    }

    /// The array's attributes.
    pub fn attrs(&self) -> &Attrs {
        &self.attrs
    }

    /// The array as a typed array (SPEC §7.6c): one of the element types of
    /// `/.BG/arrays`, in any layout and codec the container writes them in.
    /// `None` for a byte array, or an array of another type.
    pub fn typed_array(&self) -> Option<&TypedArray> {
        self.typed.as_ref().ok()
    }

    /// The array as a typed array; an error naming it and saying why when it is not one.
    pub fn typed(&self) -> Result<&TypedArray> {
        self.typed.as_ref().map_err(|why| Error::format(why.clone()))
    }

    /// The string attribute `name`, if the array has one.
    pub fn str_attr(&self, name: &str) -> Option<&str> {
        match self.attrs.get(name) {
            Some(Attr::Str(s)) => Some(s),
            _ => None,
        }
    }

    /// Whether the array has the attribute `name`.
    pub fn has_attr(&self, name: &str) -> bool {
        self.attrs.contains_key(name)
    }

    /// The integer attribute `name`; an error that names it when it is missing or not an integer.
    pub fn int_attr(&self, name: &str) -> Result<i64> {
        int_attr(&self.attrs, name, &self.path)
    }
}

/// A store's container, opened: the tree below its root.
#[derive(Debug)]
pub struct Store {
    container: Container,
    root: Group,
}

impl Store {
    /// Opens the store at `path` by what is there, whatever it is called: a
    /// directory is a Zarr store, a file that begins with a ZIP local file
    /// header a Zarr archive, any other file HDF5 (SPEC §3a, item 8).
    pub fn open(path: &Path) -> Result<Store> {
        if let Some(url) = path.to_str().filter(|p| crate::remote::is_url(p)) {
            return Store::open_url(url);
        }
        let meta = std::fs::metadata(path)
            .map_err(|e| Error::Io(std::io::Error::new(e.kind(), format!("Cannot open {}: {e}", path.display()))))?;
        if meta.is_dir() {
            let root = zarr::read_tree(&zarr::DirKeys::new(path))?;
            return Ok(Store { container: Container::Zarr, root });
        }
        let mapped = Mapped::open(path)?;
        if mapped.bytes().starts_with(b"PK\x03\x04") {
            let keys = zip::ZipKeys::open(mapped, &path.display().to_string())?;
            let root = zarr::read_tree(&keys)?;
            return Ok(Store { container: Container::ZarrZip, root });
        }
        let root = hdf5::read_tree(mapped, &path.display().to_string())?;
        Ok(Store { container: Container::Hdf5, root })
    }

    /// Opens a store held in memory: a Zarr ZIP archive when `bytes` begin
    /// with a ZIP local file header, else an HDF5 file. `name` is for messages.
    pub fn from_bytes(bytes: Vec<u8>, name: &str) -> Result<Store> {
        let mapped = Mapped::from_vec(bytes);
        if mapped.bytes().starts_with(b"PK\x03\x04") {
            let keys = zip::ZipKeys::open(mapped, name)?;
            let root = zarr::read_tree(&keys)?;
            return Ok(Store { container: Container::ZarrZip, root });
        }
        let root = hdf5::read_tree(mapped, name)?;
        Ok(Store { container: Container::Hdf5, root })
    }

    /// Opens the store at an `http:` URL, read in place by range requests
    /// (see [`crate::remote`]): a URL whose path ends in `.zarr` is a Zarr
    /// directory store, one ending in `.zip` is refused (an archive is read
    /// from a local file), any other an HDF5 file.
    pub fn open_url(url: &str) -> Result<Store> {
        use crate::remote::{RemoteFile, RemoteKeys, Session, http::Url};
        let parsed = Url::parse(url).ok_or_else(|| Error::invalid(format!("not an http(s) URL: {url}")))?;
        let display = parsed.without_query();
        let path = parsed.target.split('?').next().unwrap_or("").to_ascii_lowercase();
        let session = Session::new();
        if path.ends_with(".zip") {
            return Err(Error::unsupported(format!(
                "A Zarr store in a ZIP archive is read from a local file, not over HTTP: serve the store as a directory (.zarr) or as an HDF5 file. Got: {display}"
            )));
        }
        if path.trim_end_matches('/').ends_with(".zarr") {
            let keys = RemoteKeys::new(&session, url)?;
            let root = zarr::read_tree(&keys)?;
            return Ok(Store { container: Container::Zarr, root });
        }
        let file = RemoteFile::open(&session, url)?;
        let root = hdf5::read_tree_remote(file, &display)?;
        Ok(Store { container: Container::Hdf5, root })
    }

    /// Opens the HDF5 store whose bytes `blocks` gives (see [`crate::remote::Blocks`]).
    pub fn open_blocks(blocks: std::sync::Arc<dyn crate::remote::Blocks>, name: &str) -> Result<Store> {
        let file = crate::remote::RemoteFile::from_blocks(blocks, name)?;
        Ok(Store { container: Container::Hdf5, root: hdf5::read_tree_remote(file, name)? })
    }

    /// Which container the store is kept in.
    pub fn container(&self) -> Container {
        self.container
    }

    /// The container's root group. Only the `.BG` group below it is read;
    /// anything else in the container is ignored (SPEC §3, item 6).
    pub fn root(&self) -> &Group {
        &self.root
    }

    /// The `.BG` group; an error when the container holds none.
    pub fn store_group(&self) -> Result<&Group> {
        self.root
            .group(STORE_GROUP)
            .ok_or_else(|| Error::format(format!("no '{STORE_GROUP}' group: not a BeakGraph store (SPECIFICATIONS.md §4)")))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn destinations_choose_their_container_by_suffix() {
        for (name, c) in [
            ("a.h5", Container::Hdf5),
            ("a.hdf5", Container::Hdf5),
            ("a", Container::Hdf5),
            ("a.zarr", Container::Zarr),
            ("a.ZARR", Container::Zarr),
            ("a.zarr.zip", Container::ZarrZip),
            ("a.zip", Container::ZarrZip),
        ] {
            assert_eq!(Container::for_destination(Path::new(name)), c, "{name}");
        }
    }
}
