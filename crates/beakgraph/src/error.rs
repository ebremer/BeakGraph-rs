//! The crate's error type.

use std::fmt;

/// What can go wrong reading or writing a store.
#[derive(Debug)]
#[non_exhaustive]
pub enum Error {
    /// The operating system refused a read or a write.
    Io(std::io::Error),
    /// The bytes are not a store this format describes: the message names the
    /// dataset or attribute and the rule it breaks.
    Format(String),
    /// A valid store or request this build does not handle (a newer format
    /// version, a feature not implemented yet).
    Unsupported(String),
    /// The caller's input is not acceptable: a malformed term, a bad option.
    Invalid(String),
    /// A SPARQL query that does not parse, or whose evaluation failed.
    Query(String),
}

/// `Result` with this crate's [`Error`].
pub type Result<T> = std::result::Result<T, Error>;

impl Error {
    /// A format violation; see [`Error::Format`].
    pub fn format(msg: impl Into<String>) -> Self {
        Error::Format(msg.into())
    }

    /// See [`Error::Unsupported`].
    pub fn unsupported(msg: impl Into<String>) -> Self {
        Error::Unsupported(msg.into())
    }

    /// See [`Error::Invalid`].
    pub fn invalid(msg: impl Into<String>) -> Self {
        Error::Invalid(msg.into())
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::Io(e) => write!(f, "{e}"),
            Error::Format(m) | Error::Unsupported(m) | Error::Invalid(m) | Error::Query(m) => f.write_str(m),
        }
    }
}

impl std::error::Error for Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Error::Io(e) => Some(e),
            _ => None,
        }
    }
}

impl From<std::io::Error> for Error {
    fn from(e: std::io::Error) -> Self {
        Error::Io(e)
    }
}

/// `return Err(Error::Format(format!(...)))`.
#[macro_export]
#[doc(hidden)]
macro_rules! bail_format {
    ($($arg:tt)*) => {
        return Err($crate::Error::Format(format!($($arg)*)))
    };
}
