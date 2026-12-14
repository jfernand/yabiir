//! What a store holds: the tables declared in code ([`Schema`]), the record
//! of them kept in the store, and how the two are compared.
//!
//! Tables are identified by fixed `u16` ids chosen in code, not assigned at
//! run time. Id 0 is reserved: its range holds the store's one schema
//! record, at the physical key `00 00`:
//!
//! ```text
//! header          00 (a plain value, as the codecs write it)
//! layout          u32: 1
//! tables          u32 count, then per table:
//!                   u16 id, string name, u32 version,
//!                   u8 format (0 JSON, 1 postcard, 2 raw),
//!                   u8 compression (0 none, 1 lz4), u64 lz4 min_size
//! retired         u32 count, then a u16 id each
//! ```
//!
//! Every field is in the [key encoding](crate::key), so the record needs no
//! serde feature. A *retired* id belonged to a table that is gone: it is
//! never declared again, so data left under it could never be read as
//! another table's.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

use crate::codec::{Compress, Serde, ValueCodec};
use crate::error::{Error, Result};
use crate::key::{Key, KeyPart};

/// The physical key of the schema record: id 0, key `()`.
pub(crate) const RECORD_KEY: [u8; 2] = [0, 0];

/// The record layout this version writes and reads.
const LAYOUT: u32 = 1;

/// One table as a schema declares it: what the store records about it, and
/// compares on open. [`TableDef::info`](crate::TableDef::info) builds one in
/// a `const`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct TableInfo {
    /// The table's id, its keys' first two bytes: 1 to `u16::MAX`.
    pub id: u16,
    /// Its name, unique in a store: for error messages and the CLI.
    pub name: &'static str,
    /// Its version: bump it whenever the key or value types change in a way
    /// the old data can't be read as.
    pub version: u32,
    /// How its values are stored.
    pub codec: ValueCodec,
}

/// One table as the schema record lists it: a [`TableInfo`] read back.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct StoredTable {
    pub id: u16,
    pub name: String,
    pub version: u32,
    pub codec: ValueCodec,
}

impl From<&TableInfo> for StoredTable {
    fn from(t: &TableInfo) -> Self {
        Self {
            id: t.id,
            name: t
                .name
                .to_string(),
            version: t.version,
            codec: t.codec,
        }
    }
}

/// The tables a store should hold, declared in code: the tables, and the ids
/// of tables that are gone and whose ids must not be used again.
///
/// ```
/// use yabiir_tables::{Codec, Compress, Raw, Schema, TableDef};
///
/// const BODIES: TableDef<u32, Vec<u8>, Raw> =
///     TableDef::new(1, "bodies", 1, Codec::new(Compress::None));
/// const SCHEMA: Schema = Schema::new(&[BODIES.info()]).retired(&[2]);
/// # let _ = SCHEMA;
/// ```
#[derive(Clone, Copy, Debug)]
pub struct Schema<'a> {
    /// The tables.
    pub tables: &'a [TableInfo],
    /// Ids of dropped tables: never to be declared again. Their data, if any
    /// is left, is deleted when the store opens for writing.
    pub retired: &'a [u16],
}

impl<'a> Schema<'a> {
    /// A schema of `tables`, with no retired ids.
    pub const fn new(tables: &'a [TableInfo]) -> Self {
        Self {
            tables,
            retired: &[],
        }
    }

    /// This schema, with `ids` retired.
    pub const fn retired(self, ids: &'a [u16]) -> Self {
        Self {
            tables: self.tables,
            retired: ids,
        }
    }

    /// Check what can be checked without the store: ids are non-zero and
    /// unique, names non-empty and unique, no declared id retired.
    pub fn validate(&self) -> Result<()> {
        let invalid = |why: String| Err(Error::InvalidSchema(why));
        let mut ids = BTreeSet::new();
        let mut names = BTreeSet::new();
        for t in self.tables {
            if t.id == 0 {
                return invalid(format!("table {} has id 0, which is reserved", t.name));
            }
            if t.name
                .is_empty()
            {
                return invalid(format!("table {} has an empty name", t.id));
            }
            if !ids.insert(t.id) {
                return invalid(format!("two tables have id {}", t.id));
            }
            if !names.insert(t.name) {
                return invalid(format!("two tables are named {}", t.name));
            }
        }
        for &id in self.retired {
            if ids.contains(&id) {
                return invalid(format!("id {id} is both declared and retired"));
            }
            if id == 0 {
                return invalid("id 0 can't be retired".into());
            }
        }
        Ok(())
    }
}

/// The schema record as read from a store.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct StoredSchema {
    /// The tables, by id.
    pub tables: Vec<StoredTable>,
    /// Retired ids, ascending.
    pub retired: Vec<u16>,
}

impl StoredSchema {
    /// The table recorded under `id`.
    pub fn table(&self, id: u16) -> Option<&StoredTable> {
        self.tables
            .iter()
            .find(|t| t.id == id)
    }

    /// The table recorded under `name`.
    pub fn table_named(&self, name: &str) -> Option<&StoredTable> {
        self.tables
            .iter()
            .find(|t| t.name == name)
    }

    /// The record's bytes, as stored.
    pub(crate) fn encode(&self) -> Vec<u8> {
        let mut out = vec![0];
        LAYOUT.encode(&mut out);
        (self
            .tables
            .len() as u32)
            .encode(&mut out);
        for t in &self.tables {
            t.id.encode(&mut out);
            t.name
                .encode(&mut out);
            t.version
                .encode(&mut out);
            let serde: u8 = match t
                .codec
                .serde
            {
                Serde::Json => 0,
                Serde::Postcard => 1,
                Serde::Raw => 2,
            };
            serde.encode(&mut out);
            let (compress, min_size): (u8, u64) = match t
                .codec
                .compress
            {
                Compress::None => (0, 0),
                #[cfg(feature = "lz4")]
                Compress::Lz4 { min_size } => (1, min_size as u64),
            };
            compress.encode(&mut out);
            min_size.encode(&mut out);
        }
        (self
            .retired
            .len() as u32)
            .encode(&mut out);
        for id in &self.retired {
            id.encode(&mut out);
        }
        out
    }

    /// The record in `stored`.
    pub(crate) fn decode(stored: &[u8]) -> Result<Self> {
        let corrupt = |why: &str| Error::CorruptSchema(why.into());
        let damaged = |e: Error| Error::CorruptSchema(e.to_string());
        let payload = crate::codec::payload(stored).map_err(damaged)?;
        let mut input = &payload[..];
        let layout = u32::decode(&mut input).map_err(damaged)?;
        if layout != LAYOUT {
            return Err(Error::CorruptSchema(format!(
                "layout {layout} is unknown to this version, which reads {LAYOUT}"
            )));
        }
        let count = u32::decode(&mut input).map_err(damaged)?;
        let mut tables = Vec::new();
        for _ in 0..count {
            let id = u16::decode(&mut input).map_err(damaged)?;
            let name = String::decode(&mut input).map_err(damaged)?;
            let version = u32::decode(&mut input).map_err(damaged)?;
            let serde = match u8::decode(&mut input).map_err(damaged)? {
                0 => Serde::Json,
                1 => Serde::Postcard,
                2 => Serde::Raw,
                _ => return Err(corrupt("an unknown value format")),
            };
            let compress = u8::decode(&mut input).map_err(damaged)?;
            let min_size = u64::decode(&mut input).map_err(damaged)?;
            let compress = match compress {
                0 => Compress::None,
                #[cfg(feature = "lz4")]
                1 => Compress::Lz4 {
                    min_size: usize::try_from(min_size).unwrap_or(usize::MAX),
                },
                #[cfg(not(feature = "lz4"))]
                1 => {
                    let _ = min_size;
                    return Err(corrupt(
                        "a table is lz4-compressed, and the lz4 feature is off",
                    ));
                }
                _ => return Err(corrupt("an unknown compression")),
            };
            tables.push(StoredTable {
                id,
                name,
                version,
                codec: ValueCodec { serde, compress },
            });
        }
        let count = u32::decode(&mut input).map_err(damaged)?;
        let mut retired = Vec::new();
        for _ in 0..count {
            retired.push(u16::decode(&mut input).map_err(damaged)?);
        }
        if !input.is_empty() {
            return Err(corrupt("bytes left over after the record"));
        }
        Ok(Self { tables, retired })
    }
}

/// One way a store differs from the [`Schema`] it was opened with.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum Mismatch {
    /// A declared table is recorded with another name, version or value
    /// format. (A change of compression alone is not a mismatch: every value
    /// says whether it is compressed.)
    Changed {
        stored: StoredTable,
        declared: TableInfo,
    },
    /// A recorded table is neither declared nor retired. Retire its id to
    /// drop it.
    Undeclared(StoredTable),
    /// A declared table's id is retired in the store.
    Reused(TableInfo),
    /// A declared table has data, but the record doesn't describe it (it
    /// was written by [`Db::open_unchecked`](crate::Db::open_unchecked), or
    /// the record was lost), so its format is unknown.
    Unrecorded(TableInfo),
    /// There is data under an id that nothing declares, records or retires.
    Unknown { id: u16 },
    /// There are keys too short to start with a table id: not written
    /// through this crate.
    Foreign,
}

impl Mismatch {
    /// The id of the table concerned, if one is.
    pub fn id(&self) -> Option<u16> {
        match self {
            Mismatch::Changed { declared: t, .. }
            | Mismatch::Reused(t)
            | Mismatch::Unrecorded(t) => Some(t.id),
            Mismatch::Undeclared(t) => Some(t.id),
            Mismatch::Unknown { id } => Some(*id),
            Mismatch::Foreign => None,
        }
    }
}

impl fmt::Display for Mismatch {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Mismatch::Changed { stored, declared } => write!(
                f,
                "table {} (id {}) is stored as {} v{} {:?} and declared as {} v{} {:?}",
                declared.name,
                declared.id,
                stored.name,
                stored.version,
                stored
                    .codec
                    .serde,
                declared.name,
                declared.version,
                declared
                    .codec
                    .serde,
            ),
            Mismatch::Undeclared(t) => {
                write!(
                    f,
                    "table {} (id {}) is stored but not declared",
                    t.name, t.id
                )
            }
            Mismatch::Reused(t) => write!(
                f,
                "table {} uses id {}, which the store has retired",
                t.name, t.id
            ),
            Mismatch::Unrecorded(t) => write!(
                f,
                "table {} (id {}) has data the schema record doesn't describe",
                t.name, t.id
            ),
            Mismatch::Unknown { id } => {
                write!(f, "there is data under id {id}, which nothing names")
            }
            Mismatch::Foreign => write!(f, "there are keys not written by yabiir-tables"),
        }
    }
}

/// What the store holds, as far as the schema check is concerned.
pub(crate) struct OnDisk<'a> {
    pub record: Option<&'a StoredSchema>,
    /// Every non-zero id with at least one key.
    pub ids_with_data: &'a BTreeSet<u16>,
    /// Whether some key is too short to hold an id.
    pub foreign: bool,
}

/// Every way `disk` differs from `schema`.
pub(crate) fn compare(schema: &Schema, disk: &OnDisk) -> Vec<Mismatch> {
    let empty = StoredSchema::default();
    let record = disk
        .record
        .unwrap_or(&empty);
    let stored: BTreeMap<u16, &StoredTable> = record
        .tables
        .iter()
        .map(|t| (t.id, t))
        .collect();
    let declared: BTreeMap<u16, &TableInfo> = schema
        .tables
        .iter()
        .map(|t| (t.id, t))
        .collect();
    let retired = |id: u16| {
        schema
            .retired
            .contains(&id)
            || record
                .retired
                .contains(&id)
    };
    let mut found = Vec::new();
    if disk.foreign {
        found.push(Mismatch::Foreign);
    }
    for t in declared.values() {
        if record
            .retired
            .contains(&t.id)
        {
            found.push(Mismatch::Reused(**t));
        } else if let Some(s) = stored.get(&t.id) {
            if s.name != t.name
                || s.version != t.version
                || s.codec
                    .serde
                    != t.codec
                        .serde
            {
                found.push(Mismatch::Changed {
                    stored: (*s).clone(),
                    declared: **t,
                });
            }
        } else if disk
            .ids_with_data
            .contains(&t.id)
        {
            found.push(Mismatch::Unrecorded(**t));
        }
    }
    for s in stored.values() {
        if !declared.contains_key(&s.id) && !retired(s.id) {
            found.push(Mismatch::Undeclared((*s).clone()));
        }
    }
    for &id in disk.ids_with_data {
        if !declared.contains_key(&id) && !stored.contains_key(&id) && !retired(id) {
            found.push(Mismatch::Unknown { id });
        }
    }
    found
}

/// The record to write for `schema`, over the one stored: the declared
/// tables, and every id retired before, retired now, or recorded and no
/// longer declared.
pub(crate) fn next_record(schema: &Schema, stored: Option<&StoredSchema>) -> StoredSchema {
    let mut retired: BTreeSet<u16> = schema
        .retired
        .iter()
        .copied()
        .collect();
    if let Some(stored) = stored {
        retired.extend(&stored.retired);
        retired.extend(
            stored
                .tables
                .iter()
                .map(|t| t.id)
                .filter(|id| {
                    !schema
                        .tables
                        .iter()
                        .any(|t| t.id == *id)
                }),
        );
    }
    let mut tables: Vec<StoredTable> = schema
        .tables
        .iter()
        .map(StoredTable::from)
        .collect();
    tables.sort_by_key(|t| t.id);
    StoredSchema {
        tables,
        retired: retired
            .into_iter()
            .collect(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn info(id: u16, name: &'static str, version: u32, serde: Serde) -> TableInfo {
        TableInfo {
            id,
            name,
            version,
            codec: ValueCodec {
                serde,
                compress: Compress::None,
            },
        }
    }

    #[test]
    fn the_record_round_trips() {
        let record = StoredSchema {
            tables: vec![
                (&info(1, "a\0b", 3, Serde::Json)).into(),
                (&info(0xffff, "z", u32::MAX, Serde::Raw)).into(),
            ],
            retired: vec![2, 0x100],
        };
        let bytes = record.encode();
        assert_eq!(bytes[0], 0);
        assert_eq!(StoredSchema::decode(&bytes).unwrap(), record);
        for cut in 0..bytes.len() {
            assert!(StoredSchema::decode(&bytes[..cut]).is_err());
        }
        let mut longer = bytes.clone();
        longer.push(0);
        assert!(StoredSchema::decode(&longer).is_err());
    }

    #[test]
    fn validate_refuses_reserved_and_duplicate_ids_and_names() {
        let ok = [info(1, "a", 1, Serde::Raw), info(2, "b", 1, Serde::Raw)];
        assert!(
            Schema::new(&ok)
                .validate()
                .is_ok()
        );
        for bad in [
            Schema::new(&[info(0, "a", 1, Serde::Raw)]),
            Schema::new(&[info(1, "", 1, Serde::Raw)]),
            Schema::new(&[info(1, "a", 1, Serde::Raw), info(1, "b", 1, Serde::Raw)]),
            Schema::new(&[info(1, "a", 1, Serde::Raw), info(2, "a", 1, Serde::Raw)]),
            Schema::new(&ok).retired(&[2]),
            Schema::new(&ok).retired(&[0]),
        ] {
            assert!(
                matches!(bad.validate(), Err(Error::InvalidSchema(_))),
                "{bad:?}"
            );
        }
    }

    #[test]
    fn next_record_retires_what_is_no_longer_declared() {
        let stored = StoredSchema {
            tables: vec![
                (&info(1, "a", 1, Serde::Raw)).into(),
                (&info(2, "b", 1, Serde::Raw)).into(),
            ],
            retired: vec![5],
        };
        let now = [info(1, "a", 2, Serde::Raw)];
        let next = next_record(&Schema::new(&now).retired(&[7]), Some(&stored));
        assert_eq!(next.tables, [StoredTable::from(&now[0])]);
        assert_eq!(next.retired, [2, 5, 7]);
    }
}
