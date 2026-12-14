//! Typed tables over one yabiir store.
//!
//! A [`Db`] is one yabiir store, opened with a sorted keydir, holding any
//! number of tables. A table is declared in code as a [`TableDef`]: a fixed
//! `u16` id, a name, a version, a key type, a value type and a codec. Every
//! physical key is the table's id (big-endian) then the [`Key`] encoding of
//! the key, so each table is one contiguous range, scanned in the order its
//! keys compare. One schema record per store (under id 0) lists the tables
//! it was written with; [`Db::open`] compares it with the declared
//! [`Schema`] and reports any [`Mismatch`] for the caller to resolve.
//!
//! - [`key`]: the [`Key`] trait, an order-preserving encoding of integers,
//!   strings, byte strings and tuples of them, and [`KeyPrefix`] /
//!   [`prefix!`], the range of keys with given leading components.
//! - [`codec`]: how values are stored: a header byte, then the value as
//!   JSON, postcard or raw bytes (`Json`, `Postcard`, [`Raw`]), lz4
//!   compressed above a size when that pays ([`Compress`]).
//! - [`schema`]: the declared [`Schema`], the stored record, and how they
//!   are compared.
//! - [`Db`], [`Table`], [`Query`] and [`Batch`]: reads, writes, range scans
//!   and atomic multi-table writes.
//!
//! Like yabiir, everything is synchronous; async callers wrap calls in
//! `spawn_blocking`. Cargo features: `json` and `lz4` (both default),
//! `postcard`.
//!
//! ```
//! # #[cfg(all(feature = "json", feature = "lz4"))]
//! # fn main() -> Result<(), yabiir_tables::Error> {
//! use yabiir_tables::{Codec, Compress, Db, Json, Raw, Schema, TableDef, prefix};
//!
//! // Keyed by (account, mailbox, uid); ids are fixed forever.
//! const SUBJECTS: TableDef<(String, String, u32), String, Json> =
//!     TableDef::new(1, "subjects", 1, Codec::new(Compress::Lz4 { min_size: 512 }));
//! const BODIES: TableDef<(String, String, u32), Vec<u8>, Raw> =
//!     TableDef::new(2, "bodies", 1, Codec::new(Compress::None));
//! const SCHEMA: Schema = Schema::new(&[SUBJECTS.info(), BODIES.info()]);
//!
//! # let dir = std::env::temp_dir().join(format!("yabiir-tables-doc-{}", std::process::id()));
//! let db = Db::open(&dir, Default::default(), &SCHEMA)?;
//! let subjects = db.table(&SUBJECTS)?;
//! for uid in 1..=5u32 {
//!     let key = ("me".to_string(), "INBOX".to_string(), uid);
//!     subjects.put(&key, &format!("message {uid}"))?;
//! }
//!
//! // The newest two in INBOX, newest first.
//! let newest = subjects
//!     .prefix(&prefix!("me", "INBOX"))
//!     .reverse()
//!     .limit(2)
//!     .entries()?;
//! assert_eq!(newest[0].1, "message 5");
//! assert_eq!(newest[1].0.2, 4);
//!
//! // Remove a message from both tables atomically.
//! let key = ("me".to_string(), "INBOX".to_string(), 5);
//! let mut batch = db.batch();
//! batch.delete(&SUBJECTS, &key)?.delete(&BODIES, &key)?;
//! batch.commit()?;
//! assert_eq!(subjects.get(&key)?, None);
//! # drop(db);
//! # std::fs::remove_dir_all(&dir).unwrap();
//! # Ok(())
//! # }
//! # #[cfg(not(all(feature = "json", feature = "lz4")))]
//! # fn main() {}
//! ```

pub mod codec;
mod db;
mod error;
pub mod key;
pub mod schema;
mod table;

#[cfg(feature = "json")]
pub use codec::Json;
#[cfg(feature = "postcard")]
pub use codec::Postcard;
pub use codec::{Codec, Compress, Format, FormatId, Raw, Serde, ValueCodec, payload};
pub use db::{Batch, Db};
pub use error::{Error, Result};
pub use key::{Key, KeyPart, KeyPrefix};
pub use schema::{Mismatch, Schema, StoredSchema, StoredTable, TableInfo};
pub use table::{Iter, Query, Table, TableDef};
/// The underlying store, re-exported so callers need no direct dependency
/// on it: [`Options`] to open a [`Db`] with, [`Cond`] for [`Batch::check`].
pub use yabiir;
pub use yabiir::{Cond, Options};
