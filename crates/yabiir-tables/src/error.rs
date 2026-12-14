use std::fmt;

use crate::schema::Mismatch;

/// Errors of the table layer.
#[derive(Debug)]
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
    /// Another read-write handle, in this process or another, has the
    /// store's directory open. Kept apart from [`Error::Store`] so a caller
    /// can fall back (to working without a cache, say).
    AlreadyLocked,
    /// Any other error of the underlying yabiir store.
    Store(yabiir::Error),
    /// The tables declared to [`Db::open`](crate::Db::open) don't match the
    /// ones the store was written with. Every difference is listed, and
    /// nothing was written. The caller decides: wipe and rebuild, or migrate
    /// (see [`Db::open_unchecked`](crate::Db::open_unchecked)).
    SchemaMismatch(Vec<Mismatch>),
    /// A [`Schema`](crate::Schema) that can't be right whatever is on disk:
    /// table id 0, two tables with one id or one name, an empty name, or a
    /// declared id that is also retired.
    InvalidSchema(String),
    /// The store's schema record is damaged, or written by a newer version
    /// of this crate.
    CorruptSchema(String),
    /// A table used through a [`Db`](crate::Db) whose schema doesn't declare
    /// it, or declares it differently.
    UndeclaredTable { id: u16, name: &'static str },
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::KeyDecode(why) => write!(f, "not a valid key: {why}"),
            Error::ValueEncode(why) => write!(f, "can't encode the value: {why}"),
            Error::ValueDecode(why) => write!(f, "not a valid value: {why}"),
            Error::AlreadyLocked => write!(f, "the store is already open for writing elsewhere"),
            Error::Store(e) => write!(f, "store: {e}"),
            Error::SchemaMismatch(found) => {
                write!(f, "the store's tables don't match the declared ones:")?;
                for (i, m) in found
                    .iter()
                    .enumerate()
                {
                    write!(f, "{} {m}", if i == 0 { "" } else { ";" })?;
                }
                Ok(())
            }
            Error::InvalidSchema(why) => write!(f, "invalid schema: {why}"),
            Error::CorruptSchema(why) => write!(f, "the schema record is damaged: {why}"),
            Error::UndeclaredTable { id, name } => {
                write!(
                    f,
                    "table {name} (id {id}) isn't declared in this store's schema"
                )
            }
        }
    }
}

impl std::error::Error for Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Error::Store(e) => Some(e),
            _ => None,
        }
    }
}

impl From<yabiir::Error> for Error {
    fn from(e: yabiir::Error) -> Self {
        match e {
            yabiir::Error::AlreadyLocked => Error::AlreadyLocked,
            e => Error::Store(e),
        }
    }
}

pub type Result<T> = std::result::Result<T, Error>;
