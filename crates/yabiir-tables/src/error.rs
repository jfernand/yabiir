use std::fmt;

/// Errors of the table layer.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum Error {
    /// Bytes that aren't the encoding of a key of the expected type: cut
    /// short, badly escaped, not UTF-8 where a string was expected, or with
    /// bytes left over.
    KeyDecode(&'static str),
    /// A value its format couldn't serialize (a JSON map with non-string
    /// keys, say).
    ValueEncode(String),
    /// Stored bytes that aren't a value of the expected type: a damaged
    /// header, a corrupt lz4 block, or a payload the format rejects.
    ValueDecode(String),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::KeyDecode(why) => write!(f, "not a valid key: {why}"),
            Error::ValueEncode(why) => write!(f, "can't encode the value: {why}"),
            Error::ValueDecode(why) => write!(f, "not a valid value: {why}"),
        }
    }
}

impl std::error::Error for Error {}

pub type Result<T> = std::result::Result<T, Error>;
