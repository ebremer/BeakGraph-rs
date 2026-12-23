//! A container file's bytes as Multara reads them: lent from the mapped
//! file, or read over HTTP block by block. Shared by the HDF5 container and
//! the Zarr archive.

use std::sync::Mutex;

use multara_core::ErrorKind;
use multara_io::ReadAt;

use crate::io::{Data, Mapped};
use crate::remote::RemoteFile;
use crate::{Error, Result};

/// Where a file's bytes are, as BeakGraph holds them.
pub(crate) enum Bytes {
    /// A file in memory (mapped), whose structures Multara reads where they lie.
    Local(Mapped),
    /// A file read over HTTP, block by block, through the session's cache.
    Remote(std::sync::Arc<RemoteFile>),
}

/// A file's bytes, given to Multara: what it reads them through, and the
/// error of the last read that failed, which is the store's error.
pub(crate) struct Source {
    bytes: Bytes,
    pub(crate) name: String,
    failure: Mutex<Option<Error>>,
}

/// Multara's error as this crate's, about `name`.
pub(crate) fn error_of(name: &str, e: &multara_core::Error) -> Error {
    let message = format!("{name}: {}", e.message());
    match e.kind() {
        ErrorKind::Io => Error::Io(std::io::Error::other(message)),
        ErrorKind::Unsupported => Error::unsupported(message),
        ErrorKind::InvalidArgument | ErrorKind::OutOfBounds => Error::invalid(message),
        _ => Error::format(message),
    }
}

impl Source {
    /// The file `bytes`; `name` is for messages.
    pub(crate) fn new(bytes: Bytes, name: &str) -> Source {
        Source { bytes, name: name.to_owned(), failure: Mutex::new(None) }
    }

    pub(crate) fn len(&self) -> u64 {
        match &self.bytes {
            Bytes::Local(mapped) => mapped.len(),
            Bytes::Remote(file) => file.len(),
        }
    }

    /// `len` bytes from `offset` of the file, as a dataset of its own.
    pub(crate) fn region(&self, offset: u64, len: u64, path: &str) -> Result<Data> {
        let end = offset.checked_add(len).ok_or_else(|| self.outside(offset, len, path))?;
        let data = match &self.bytes {
            Bytes::Local(mapped) => mapped.slice(offset..end),
            Bytes::Remote(file) => Data::remote_range(file.clone(), offset..end),
        };
        data.map_err(|_| self.outside(offset, len, path))
    }

    fn outside(&self, offset: u64, len: u64, path: &str) -> Error {
        Error::format(format!("{}: '{path}' has data at bytes {offset}..+{len} of a file of {} bytes (truncated?)", self.name, self.len()))
    }

    /// The elements of a dataset that was never written: zeros, its fill
    /// value; no more of them than the file has bytes, as a store's datasets
    /// are written.
    pub(crate) fn zeros(&self, len: u64, path: &str) -> Result<Data> {
        if len == 0 {
            return Ok(Data::empty());
        }
        if len > self.len() {
            return Err(Error::format(format!(
                "{}: '{path}' was never written, and its {len} bytes are more than the file has (damaged file)",
                self.name
            )));
        }
        Ok(Data::from_vec(vec![0; len as usize]))
    }

    /// Multara's error as this crate's: a read that failed is the store's own error.
    pub(crate) fn error(&self, e: multara_core::Error) -> Error {
        if e.kind() == ErrorKind::Io
            && let Some(failure) = self.failure.lock().unwrap_or_else(|e| e.into_inner()).take()
        {
            return failure;
        }
        error_of(&self.name, &e)
    }
}

impl ReadAt for Source {
    fn len(&self) -> u64 {
        Source::len(self)
    }

    fn read_exact_at(&self, buf: &mut [u8], offset: u64) -> std::io::Result<()> {
        if let Some(bytes) = self.bytes_at(offset, buf.len()) {
            buf.copy_from_slice(bytes);
            return Ok(());
        }
        let end = offset.checked_add(buf.len() as u64).filter(|&end| end <= self.len());
        let (Some(end), Bytes::Remote(file)) = (end, &self.bytes) else {
            return Err(std::io::ErrorKind::UnexpectedEof.into());
        };
        match file.read(offset, end) {
            Ok(bytes) => {
                buf.copy_from_slice(&bytes);
                Ok(())
            }
            Err(e) => {
                let message = e.to_string();
                *self.failure.lock().unwrap_or_else(|e| e.into_inner()) = Some(e);
                Err(std::io::Error::other(message))
            }
        }
    }

    fn bytes_at(&self, offset: u64, len: usize) -> Option<&[u8]> {
        let Bytes::Local(mapped) = &self.bytes else {
            return None;
        };
        let start = usize::try_from(offset).ok()?;
        mapped.bytes().get(start..start.checked_add(len)?)
    }
}
