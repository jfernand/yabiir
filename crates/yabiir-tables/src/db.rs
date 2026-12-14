//! [`Db`]: one yabiir store holding many tables, and [`Batch`], an atomic
//! write across them.

use std::collections::BTreeSet;
use std::ops::Bound;
use std::path::Path;

use yabiir::{Bitcask, Cond, Direction, Engine, KeyOrder, Op, Options};

use crate::codec::{Format, FormatId};
use crate::error::{Error, Result};
use crate::key::{Key, KeyPart, KeyPrefix, successor};
use crate::schema::{self, OnDisk, RECORD_KEY, Schema, StoredSchema, TableInfo};
use crate::table::{Table, TableDef, physical, prefix_range};

/// How many keys a bulk delete removes per write batch.
const DELETE_CHUNK: usize = 1024;

/// A yabiir store holding tables: one directory, one [`Engine`], one lock.
///
/// Every table's keys start with its id as a big-endian `u16`, so tables are
/// disjoint ranges of one sorted keyspace, and id 0's range holds the
/// [schema record](crate::schema). `Db` is `Send` and `Sync`: share it
/// between threads behind an `Arc`.
pub struct Db {
    engine: Engine,
    writable: bool,
    /// The tables of the schema the store was opened with, or `None` if it
    /// was opened without one: then any table may be used.
    declared: Option<Vec<TableInfo>>,
}

impl Db {
    /// Open the store in `dir` for the tables in `schema`, and check that
    /// the store holds those tables and nothing else.
    ///
    /// `opts` are yabiir's (fsync on every write, file size, metrics,
    /// read-only); its `key_order` is ignored, as tables need
    /// [`KeyOrder::Sorted`]. A read-write open fails with
    /// [`Error::AlreadyLocked`] if another read-write handle has the
    /// directory.
    ///
    /// The store is compared with `schema` (see [`Mismatch`] for every way
    /// they can differ), and any difference fails the open with
    /// [`Error::SchemaMismatch`], before anything is written. Otherwise, on
    /// a read-write open, the data of retired ids is deleted and the schema
    /// record is written if it changed: on the first open, or when a table
    /// is added, retired, or changes only its compression.
    ///
    /// [`Mismatch`]: crate::Mismatch
    pub fn open(dir: impl AsRef<Path>, opts: Options, schema: &Schema) -> Result<Db> {
        schema.validate()?;
        let mut db = Db::open_unchecked(dir, opts)?;
        let stored = db.stored_schema()?;
        let (ids_with_data, foreign) = db.ids_with_data()?;
        let found = schema::compare(
            schema,
            &OnDisk {
                record: stored.as_ref(),
                ids_with_data: &ids_with_data,
                foreign,
            },
        );
        if !found.is_empty() {
            return Err(Error::SchemaMismatch(found));
        }
        if db.writable {
            db.apply(schema, stored.as_ref())?;
        }
        db.declared = Some(
            schema
                .tables
                .to_vec(),
        );
        Ok(db)
    }

    /// Open the store in `dir` without a schema check: to inspect it, or to
    /// migrate it after [`open`](Self::open) reported a mismatch. Read the
    /// record with [`stored_schema`](Self::stored_schema), move or rewrite
    /// data through any [`TableDef`], then
    /// [`write_schema`](Self::write_schema) (or [`wipe`](Self::wipe) and
    /// start over).
    pub fn open_unchecked(dir: impl AsRef<Path>, opts: Options) -> Result<Db> {
        let writable = opts.is_read_write;
        let opts = Options {
            key_order: KeyOrder::Sorted,
            ..opts
        };
        Ok(Db {
            engine: Engine::open(dir, opts)?,
            writable,
            declared: None,
        })
    }

    /// The schema record, if the store has one.
    pub fn stored_schema(&self) -> Result<Option<StoredSchema>> {
        self.engine
            .get(&RECORD_KEY)?
            .map(|bytes| StoredSchema::decode(&bytes))
            .transpose()
    }

    /// Make `schema` the store's: delete the data of every retired id, and
    /// of every recorded table `schema` no longer declares (whose id is
    /// retired from now on), then write the record. Fails with
    /// [`Error::SchemaMismatch`] if `schema` declares a retired id. For a
    /// migration: the declared tables' data is taken as already in their
    /// declared form.
    pub fn write_schema(&mut self, schema: &Schema) -> Result<()> {
        schema.validate()?;
        let stored = self.stored_schema()?;
        if let Some(stored) = &stored {
            let reused: Vec<_> = schema
                .tables
                .iter()
                .filter(|t| {
                    stored
                        .retired
                        .contains(&t.id)
                })
                .map(|t| crate::Mismatch::Reused(*t))
                .collect();
            if !reused.is_empty() {
                return Err(Error::SchemaMismatch(reused));
            }
        }
        self.apply(schema, stored.as_ref())?;
        self.declared = Some(
            schema
                .tables
                .to_vec(),
        );
        Ok(())
    }

    /// Delete every key in the store, the schema record and retired ids
    /// included, and forget the schema: for a cache that rebuilds from
    /// scratch. Follow it with [`write_schema`](Self::write_schema). Returns
    /// how many keys were deleted.
    pub fn wipe(&mut self) -> Result<usize> {
        self.declared = None;
        self.delete_range(Bound::Unbounded, Bound::Unbounded)
    }

    /// The table `def`, to read and write. Fails with
    /// [`Error::UndeclaredTable`] if the store was opened with a schema that
    /// doesn't declare `def` exactly as it is (id, name, version, format).
    pub fn table<K, V, F>(&self, def: &TableDef<K, V, F>) -> Result<Table<'_, K, V, F>>
    where
        K: Key,
        F: Format<V>,
    {
        self.check_declared(def)?;
        Ok(Table::new(self, *def))
    }

    /// An empty write batch.
    pub fn batch(&self) -> Batch<'_> {
        Batch {
            db: self,
            ops: Vec::new(),
        }
    }

    /// Make every write so far durable (yabiir's `sync`).
    pub fn sync(&self) -> Result<()> {
        Ok(self
            .engine
            .sync()?)
    }

    /// Compact the store (yabiir's `merge`): reclaim the space of replaced
    /// and deleted values. Safe beside reads and writes.
    pub fn merge(&self) -> Result<()> {
        Ok(self
            .engine
            .merge()?)
    }

    /// Make every write durable and release the directory's lock. Dropping
    /// a `Db` releases the lock too, without the fsync.
    pub fn close(self) -> Result<()> {
        Ok(self
            .engine
            .close()?)
    }

    /// The underlying store, for what this crate doesn't cover. Its keys
    /// are physical: a table id, then the encoded key.
    pub fn engine(&self) -> &Engine {
        &self.engine
    }

    pub(crate) fn check_declared<K, V, F>(&self, def: &TableDef<K, V, F>) -> Result<()>
    where
        F: FormatId,
    {
        match &self.declared {
            Some(tables) if !tables.contains(&def.info()) => Err(Error::UndeclaredTable {
                id: def.id(),
                name: def.name(),
            }),
            _ => Ok(()),
        }
    }

    /// Delete retired ids' data and write `schema`'s record if it differs
    /// from `stored`. The deletes come first: a crash between them leaves
    /// the old record, and the next open or `write_schema` does it again.
    fn apply(&self, schema: &Schema, stored: Option<&StoredSchema>) -> Result<()> {
        let next = schema::next_record(schema, stored);
        for &id in &next.retired {
            let (start, end) = prefix_range(id, &KeyPrefix::empty());
            self.delete_range(start, end)?;
        }
        if stored != Some(&next) {
            self.engine
                .put(&RECORD_KEY, &next.encode(), yabiir::now_unix())?;
        }
        Ok(())
    }

    /// Every non-zero table id with at least one key, found by seeking from
    /// one id's range to the next; and whether there are keys shorter than
    /// an id.
    fn ids_with_data(&self) -> Result<(BTreeSet<u16>, bool)> {
        let mut ids = BTreeSet::new();
        let mut foreign = false;
        let mut start = Bound::Unbounded;
        loop {
            let first = self
                .engine
                .scan_keys_page(
                    start
                        .as_ref()
                        .map(Vec::as_slice),
                    Bound::Unbounded,
                    Direction::Forward,
                    1,
                )?;
            let Some(key) = first
                .into_iter()
                .next()
            else {
                break;
            };
            let Some(id) = key.first_chunk::<2>() else {
                foreign = true;
                start = Bound::Excluded(key);
                continue;
            };
            if *id != [0, 0] {
                ids.insert(u16::from_be_bytes(*id));
            }
            match successor(id) {
                Some(next) => start = Bound::Included(next),
                None => break,
            }
        }
        Ok((ids, foreign))
    }

    /// Delete every key in a physical range, a chunk per batch. Returns how
    /// many were deleted.
    pub(crate) fn delete_range(&self, start: Bound<Vec<u8>>, end: Bound<Vec<u8>>) -> Result<usize> {
        let mut deleted = 0;
        loop {
            let keys = self
                .engine
                .scan_keys_page(
                    start
                        .as_ref()
                        .map(Vec::as_slice),
                    end.as_ref()
                        .map(Vec::as_slice),
                    Direction::Forward,
                    DELETE_CHUNK,
                )?;
            let n = keys.len();
            if n == 0 {
                break;
            }
            let ops = keys
                .into_iter()
                .map(|key| Op::Delete { key })
                .collect();
            self.engine
                .write_batch(ops)
                .wait()?;
            deleted += n;
            if n < DELETE_CHUNK {
                break;
            }
        }
        Ok(deleted)
    }
}

/// Puts, deletes and checks over any tables of one [`Db`], written
/// atomically by [`commit`](Self::commit): after a crash, all of them took
/// effect or none did, and no reader ever sees part of a batch.
///
/// Operations apply in order, so a later one on a key wins. A
/// [`check`](Self::check) that doesn't hold fails the whole batch with
/// yabiir's `ConditionFailed`, as [`Error::Store`].
///
/// ```
/// # use yabiir_tables::{Codec, Compress, Db, Raw, Schema, TableDef};
/// # const BODIES: TableDef<u32, Vec<u8>, Raw> = TableDef::new(1, "bodies", 1, Codec::new(Compress::None));
/// # const SEEN: TableDef<u32, Vec<u8>, Raw> = TableDef::new(2, "seen", 1, Codec::new(Compress::None));
/// # let dir = std::env::temp_dir().join(format!("yabiir-tables-batch-{}", std::process::id()));
/// # let db = Db::open(&dir, Default::default(), &Schema::new(&[BODIES.info(), SEEN.info()]))?;
/// let mut batch = db.batch();
/// batch
///     .delete(&BODIES, &7)?
///     .put(&SEEN, &7, &b"gone".to_vec())?;
/// batch.commit()?;
/// # drop(db);
/// # std::fs::remove_dir_all(&dir).unwrap();
/// # Ok::<(), yabiir_tables::Error>(())
/// ```
#[must_use = "a batch writes nothing until it is committed"]
pub struct Batch<'db> {
    db: &'db Db,
    ops: Vec<Op>,
}

impl Batch<'_> {
    /// Store `value` under `key` in `table`.
    pub fn put<K, V, F>(
        &mut self,
        table: &TableDef<K, V, F>,
        key: &K,
        value: &V,
    ) -> Result<&mut Self>
    where
        K: KeyPart,
        F: Format<V>,
    {
        self.db
            .check_declared(table)?;
        self.ops
            .push(Op::Put {
                key: physical(table.id(), key),
                value: table
                    .codec()
                    .encode(value)?,
            });
        Ok(self)
    }

    /// Remove `key` from `table`.
    pub fn delete<K, V, F>(&mut self, table: &TableDef<K, V, F>, key: &K) -> Result<&mut Self>
    where
        K: KeyPart,
        F: FormatId,
    {
        self.db
            .check_declared(table)?;
        self.ops
            .push(Op::Delete {
                key: physical(table.id(), key),
            });
        Ok(self)
    }

    /// Remove every key of `table` that starts with `prefix`, as of now: the
    /// keys are listed when this is called, so one put between this call and
    /// the commit is not deleted. Returns how many keys were added.
    pub fn delete_prefix<K, V, F>(
        &mut self,
        table: &TableDef<K, V, F>,
        prefix: &KeyPrefix,
    ) -> Result<usize>
    where
        F: FormatId,
    {
        self.db
            .check_declared(table)?;
        let (start, end) = prefix_range(table.id(), prefix);
        let keys = self
            .db
            .engine
            .scan_keys(
                start
                    .as_ref()
                    .map(Vec::as_slice),
                end.as_ref()
                    .map(Vec::as_slice),
            )?;
        let n = keys.len();
        self.ops
            .extend(
                keys.into_iter()
                    .map(|key| Op::Delete { key }),
            );
        Ok(n)
    }

    /// Fail the whole batch unless `key` in `table` meets `cond` when the
    /// batch is written.
    pub fn check<K, V, F>(
        &mut self,
        table: &TableDef<K, V, F>,
        key: &K,
        cond: Cond,
    ) -> Result<&mut Self>
    where
        K: KeyPart,
        F: FormatId,
    {
        self.db
            .check_declared(table)?;
        self.ops
            .push(Op::Check {
                key: physical(table.id(), key),
                cond,
            });
        Ok(self)
    }

    /// How many operations the batch holds.
    pub fn len(&self) -> usize {
        self.ops
            .len()
    }

    /// Whether the batch holds no operations.
    pub fn is_empty(&self) -> bool {
        self.ops
            .is_empty()
    }

    /// Write the batch, atomically, and wait until it is written (and, with
    /// `should_sync_on_put`, durable). An empty batch writes nothing.
    pub fn commit(self) -> Result<()> {
        if self
            .ops
            .is_empty()
        {
            return Ok(());
        }
        self.db
            .engine
            .write_batch(self.ops)
            .wait()?;
        Ok(())
    }
}
