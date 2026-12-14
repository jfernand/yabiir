//! [`TableDef`], a table declared in code; [`Table`], one open in a
//! [`Db`]; and [`Query`], a range of it to read.

use std::collections::VecDeque;
use std::marker::PhantomData;
use std::ops::{Bound, RangeBounds};

use yabiir::{Bitcask, Direction, Versioned};

use crate::codec::{Codec, Format, FormatId};
use crate::db::Db;
use crate::error::Result;
use crate::key::{Key, KeyPart, KeyPrefix, successor};
use crate::schema::TableInfo;

/// How many entries [`Query::iter`] reads per page.
const PAGE: usize = 256;

/// A table, declared in code: its id, name and version, its key type `K`,
/// its value type `V`, and the codec its values are stored with (format
/// `F`). Built in a `const`:
///
/// ```
/// use yabiir_tables::{Codec, Compress, Raw, TableDef};
///
/// /// Message bodies by (account, mailbox, uidvalidity, uid).
/// const BODIES: TableDef<(String, String, u32, u32), Vec<u8>, Raw> =
///     TableDef::new(3, "bodies", 1, Codec::new(Compress::None));
/// assert_eq!(BODIES.info().name, "bodies");
/// ```
///
/// The id is the table's identity on disk: never change it, and never give
/// a dropped table's id to another (retire it, see
/// [`Schema::retired`](crate::Schema::retired)). Bump the version whenever
/// `K` or `V` change in a way the stored data can't be read as.
pub struct TableDef<K, V, F> {
    id: u16,
    name: &'static str,
    version: u32,
    codec: Codec<F>,
    types: PhantomData<fn() -> (K, V)>,
}

// Not derived: those would require `K: Clone` and so on.
impl<K, V, F> Clone for TableDef<K, V, F> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<K, V, F> Copy for TableDef<K, V, F> {}

impl<K, V, F> std::fmt::Debug for TableDef<K, V, F> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TableDef")
            .field("id", &self.id)
            .field("name", &self.name)
            .field("version", &self.version)
            .field("codec", &self.codec)
            .finish()
    }
}

impl<K, V, F: FormatId> TableDef<K, V, F> {
    /// A table definition. Panics if `id` is 0 (reserved for the schema
    /// record); in a `const`, that is a compile error.
    pub const fn new(id: u16, name: &'static str, version: u32, codec: Codec<F>) -> Self {
        assert!(id != 0, "table id 0 is reserved for the schema record");
        Self {
            id,
            name,
            version,
            codec,
            types: PhantomData,
        }
    }

    /// This table as a [`Schema`](crate::Schema) lists it.
    pub const fn info(&self) -> TableInfo {
        TableInfo {
            id: self.id,
            name: self.name,
            version: self.version,
            codec: self
                .codec
                .describe(),
        }
    }

    pub const fn id(&self) -> u16 {
        self.id
    }

    pub const fn name(&self) -> &'static str {
        self.name
    }

    pub const fn version(&self) -> u32 {
        self.version
    }

    pub const fn codec(&self) -> Codec<F> {
        self.codec
    }
}

/// `key`'s physical key in table `id`: the id, big-endian, then the key.
pub(crate) fn physical(id: u16, key: &(impl KeyPart + ?Sized)) -> Vec<u8> {
    let mut out = id
        .to_be_bytes()
        .to_vec();
    key.encode(&mut out);
    out
}

/// The physical range of the keys of table `id` that start with `prefix`.
pub(crate) fn prefix_range(id: u16, prefix: &KeyPrefix) -> (Bound<Vec<u8>>, Bound<Vec<u8>>) {
    let mut start = id
        .to_be_bytes()
        .to_vec();
    start.extend_from_slice(prefix.as_bytes());
    let end = match successor(&start) {
        Some(end) => Bound::Excluded(end),
        None => Bound::Unbounded,
    };
    (Bound::Included(start), end)
}

/// A table of a [`Db`], from [`Db::table`]: typed reads and writes of its
/// keys and values. Cheap to make; make one where it's needed.
///
/// Every write is a yabiir write of its own; to write several keys, of one
/// table or several, atomically, use a [`Batch`](crate::Batch).
pub struct Table<'db, K, V, F> {
    db: &'db Db,
    def: TableDef<K, V, F>,
}

impl<K, V, F> Clone for Table<'_, K, V, F> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<K, V, F> Copy for Table<'_, K, V, F> {}

impl<'db, K, V, F> Table<'db, K, V, F>
where
    K: Key,
    F: Format<V>,
{
    pub(crate) fn new(db: &'db Db, def: TableDef<K, V, F>) -> Self {
        Self { db, def }
    }

    /// The table's definition.
    pub fn def(&self) -> &TableDef<K, V, F> {
        &self.def
    }

    /// The value of `key`, if it has one.
    pub fn get(&self, key: &K) -> Result<Option<V>> {
        self.db
            .engine()
            .get(&physical(
                self.def
                    .id,
                key,
            ))?
            .map(|stored| {
                self.def
                    .codec
                    .decode(&stored)
            })
            .transpose()
    }

    /// Store `value` under `key`, replacing any value it had.
    pub fn put(&self, key: &K, value: &V) -> Result<()> {
        let stored = self
            .def
            .codec
            .encode(value)?;
        self.db
            .engine()
            .put(
                &physical(
                    self.def
                        .id,
                    key,
                ),
                &stored,
                yabiir::now_unix(),
            )?;
        Ok(())
    }

    /// Remove `key`. Removing a key that has no value is not an error.
    pub fn delete(&self, key: &K) -> Result<()> {
        self.db
            .engine()
            .delete(
                &physical(
                    self.def
                        .id,
                    key,
                ),
                yabiir::now_unix(),
            )?;
        Ok(())
    }

    /// The keys in `range`, in key order: `table.range(a..b)`,
    /// `table.range((Bound::Excluded(a), Bound::Unbounded))`, `range(..)`.
    pub fn range(&self, range: impl RangeBounds<K>) -> Query<'db, K, V, F> {
        let id = self
            .def
            .id;
        let (all_start, all_end) = prefix_range(id, &KeyPrefix::empty());
        let start = match range.start_bound() {
            Bound::Included(k) => Bound::Included(physical(id, k)),
            Bound::Excluded(k) => Bound::Excluded(physical(id, k)),
            Bound::Unbounded => all_start,
        };
        let end = match range.end_bound() {
            Bound::Included(k) => Bound::Included(physical(id, k)),
            Bound::Excluded(k) => Bound::Excluded(physical(id, k)),
            Bound::Unbounded => all_end,
        };
        Query::new(self.db, self.def, start, end)
    }

    /// The keys that start with `prefix`'s components, in key order:
    /// `table.prefix(&prefix!(account, mailbox))`.
    pub fn prefix(&self, prefix: &KeyPrefix) -> Query<'db, K, V, F> {
        let (start, end) = prefix_range(
            self.def
                .id,
            prefix,
        );
        Query::new(self.db, self.def, start, end)
    }

    /// Every key, in key order.
    pub fn all(&self) -> Query<'db, K, V, F> {
        self.prefix(&KeyPrefix::empty())
    }

    /// Delete every key that starts with `prefix`, and return how many there
    /// were. The keys go a chunk per write batch: each chunk atomic, the
    /// whole not (use [`Batch::delete_prefix`](crate::Batch::delete_prefix)
    /// for that).
    pub fn delete_prefix(&self, prefix: &KeyPrefix) -> Result<usize> {
        let (start, end) = prefix_range(
            self.def
                .id,
            prefix,
        );
        self.db
            .delete_range(start, end)
    }

    /// Delete every key of the table, as [`delete_prefix`](Self::delete_prefix)
    /// does.
    pub fn clear(&self) -> Result<usize> {
        self.delete_prefix(&KeyPrefix::empty())
    }
}

/// A range of a table to read, from [`Table::range`], [`Table::prefix`] or
/// [`Table::all`]: in key order unless [`reverse`](Self::reverse)d, all of
/// it unless [`limit`](Self::limit)ed. Read it with [`entries`](Self::entries),
/// [`keys`](Self::keys) (no value is read from disk), [`values`](Self::values),
/// [`count`](Self::count), or lazily with [`iter`](Self::iter).
#[must_use = "a query reads nothing until it is run"]
pub struct Query<'db, K, V, F> {
    db: &'db Db,
    def: TableDef<K, V, F>,
    start: Bound<Vec<u8>>,
    end: Bound<Vec<u8>>,
    direction: Direction,
    limit: usize,
}

impl<'db, K, V, F> Query<'db, K, V, F>
where
    K: Key,
    F: Format<V>,
{
    fn new(
        db: &'db Db,
        def: TableDef<K, V, F>,
        start: Bound<Vec<u8>>,
        end: Bound<Vec<u8>>,
    ) -> Self {
        Self {
            db,
            def,
            start,
            end,
            direction: Direction::Forward,
            limit: usize::MAX,
        }
    }

    /// In descending key order: with [`limit`](Self::limit), the last `n`
    /// keys of the range, the greatest first.
    pub fn reverse(mut self) -> Self {
        self.direction = Direction::Reverse;
        self
    }

    /// At most `n` entries, the first `n` in the query's order.
    pub fn limit(mut self, n: usize) -> Self {
        self.limit = n;
        self
    }

    fn bounds(&self) -> (Bound<&[u8]>, Bound<&[u8]>) {
        (
            self.start
                .as_ref()
                .map(Vec::as_slice),
            self.end
                .as_ref()
                .map(Vec::as_slice),
        )
    }

    /// The keys and values, read as of one instant.
    pub fn entries(self) -> Result<Vec<(K, V)>> {
        let (start, end) = self.bounds();
        self.db
            .engine()
            .scan_page(start, end, self.direction, self.limit)?
            .into_iter()
            .map(|(key, found)| decode_entry(&self.def, &key, &found))
            .collect()
    }

    /// The keys, as of one instant. Reads only the in-memory index.
    pub fn keys(self) -> Result<Vec<K>> {
        let (start, end) = self.bounds();
        self.db
            .engine()
            .scan_keys_page(start, end, self.direction, self.limit)?
            .iter()
            .map(|key| K::from_bytes(&key[2..]))
            .collect()
    }

    /// The values, in their keys' order, as of one instant.
    pub fn values(self) -> Result<Vec<V>> {
        let (start, end) = self.bounds();
        self.db
            .engine()
            .scan_page(start, end, self.direction, self.limit)?
            .into_iter()
            .map(|(_, found)| {
                self.def
                    .codec
                    .decode(&found.value)
            })
            .collect()
    }

    /// How many keys the query selects (at most its limit). Reads only the
    /// in-memory index.
    pub fn count(self) -> Result<usize> {
        let (start, end) = self.bounds();
        Ok(self
            .db
            .engine()
            .count(start, end)
            .min(self.limit))
    }

    /// The keys and values, read a page at a time as the iterator goes: for
    /// ranges too large to hold at once. Each page is read as of its own
    /// instant, so writes made while iterating may or may not be seen.
    pub fn iter(self) -> Iter<'db, K, V, F> {
        self.iter_by(PAGE)
    }

    /// [`iter`](Self::iter), reading `page_size` entries (at least one) at a
    /// time: for tests of the paging.
    #[doc(hidden)]
    pub fn iter_by(self, page_size: usize) -> Iter<'db, K, V, F> {
        Iter {
            query: self,
            page: VecDeque::new(),
            page_size: page_size.max(1),
            done: false,
        }
    }
}

impl<'db, K, V, F> IntoIterator for Query<'db, K, V, F>
where
    K: Key,
    F: Format<V>,
{
    type Item = Result<(K, V)>;
    type IntoIter = Iter<'db, K, V, F>;

    fn into_iter(self) -> Self::IntoIter {
        self.iter()
    }
}

fn decode_entry<K, V, F>(def: &TableDef<K, V, F>, key: &[u8], found: &Versioned) -> Result<(K, V)>
where
    K: Key,
    F: Format<V>,
{
    Ok((
        K::from_bytes(&key[2..])?,
        def.codec
            .decode(&found.value)?,
    ))
}

/// The entries of a [`Query`], read a page at a time: see [`Query::iter`].
pub struct Iter<'db, K, V, F> {
    query: Query<'db, K, V, F>,
    page: VecDeque<(Vec<u8>, Versioned)>,
    page_size: usize,
    done: bool,
}

impl<K, V, F> Iter<'_, K, V, F>
where
    K: Key,
    F: Format<V>,
{
    /// Read the next page, and narrow the query to what follows it.
    fn refill(&mut self) -> Result<()> {
        let q = &mut self.query;
        let want = q
            .limit
            .min(self.page_size);
        let (start, end) = q.bounds();
        let page =
            q.db.engine()
                .scan_page(start, end, q.direction, want)?;
        q.limit -= page.len();
        if page.len() < want || q.limit == 0 {
            self.done = true;
        }
        if let Some((last, _)) = page.last() {
            let past = Bound::Excluded(last.clone());
            match q.direction {
                Direction::Forward => q.start = past,
                Direction::Reverse => q.end = past,
            }
        }
        self.page = page.into();
        Ok(())
    }
}

impl<K, V, F> Iterator for Iter<'_, K, V, F>
where
    K: Key,
    F: Format<V>,
{
    type Item = Result<(K, V)>;

    fn next(&mut self) -> Option<Self::Item> {
        if self
            .page
            .is_empty()
        {
            if self.done {
                return None;
            }
            if let Err(e) = self.refill() {
                self.done = true;
                return Some(Err(e));
            }
        }
        let (key, found) = self
            .page
            .pop_front()?;
        Some(decode_entry(
            &self
                .query
                .def,
            &key,
            &found,
        ))
    }
}
