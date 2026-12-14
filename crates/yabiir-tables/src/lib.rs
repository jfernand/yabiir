//! Typed tables over one yabiir store.
//!
//! This crate is being built bottom up. What is here so far:
//!
//! - [`key`]: the [`Key`] trait, an encoding of integers, strings, byte
//!   strings and tuples of them whose byte order is their logical order, so
//!   a sorted yabiir store scans keys in the order the types compare; and
//!   [`KeyPrefix`] / [`prefix!`], the range of every key that starts with
//!   given leading components.
//! - [`codec`]: how values are stored: a header byte, then the value as
//!   JSON, postcard or raw bytes (`Json`, `Postcard`, [`Raw`]), lz4
//!   compressed above a size when that pays ([`Compress`]).
//!
//! Cargo features: `json` and `lz4` (both default), `postcard`.
//!
//! ```
//! use yabiir_tables::{Key, prefix};
//!
//! let a = ("inbox".to_string(), 7u32);
//! let b = ("inbox".to_string(), 300u32);
//! assert!(a.to_bytes() < b.to_bytes());
//! assert_eq!(<(String, u32)>::from_bytes(&b.to_bytes()), Ok(b.clone()));
//! assert!(prefix!("inbox").matches(&b.to_bytes()));
//! assert!(!prefix!("inbox\0").matches(&b.to_bytes()));
//! ```

pub mod codec;
mod error;
pub mod key;

#[cfg(feature = "json")]
pub use codec::Json;
#[cfg(feature = "postcard")]
pub use codec::Postcard;
pub use codec::{Codec, Compress, Format, FormatId, Raw, Serde, ValueCodec};
pub use error::{Error, Result};
pub use key::{Key, KeyPart, KeyPrefix};
