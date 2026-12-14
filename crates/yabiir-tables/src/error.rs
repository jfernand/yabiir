use std::fmt;

/// Errors of the table layer.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum Error {
    /// Bytes that aren't the encoding of a key of the expected type: cut
    /// short, badly escaped, not UTF-8 where a string was expected, or with
    /// bytes left over.
    KeyDecode(&'static str),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::KeyDecode(why) => write!(f, "not a valid key: {why}"),
        }
    }
}

impl std::error::Error for Error {}

pub type Result<T> = std::result::Result<T, Error>;
