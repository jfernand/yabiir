//! The read path: `get`, `fold`, `list_keys`, `scan` and `scan_keys`.
//!
//! A read is two steps: look the key up in the keydir, then read the value
//! from the file the entry names. No lock is held across the second step, so
//! a merge can run in between, repoint the key and remove that file. Every
//! read here therefore takes the file's read handle during the first step,
//! under the keydir's read lock; an open handle keeps the file readable (see
//! [`DataFileSet::handle`]).

use std::collections::HashMap;
use std::collections::hash_map::Entry;
use std::fs::File;
use std::ops::Bound;
use std::sync::Arc;
use std::time::Instant;

use super::Engine;
use crate::api::{Direction, Versioned};
use crate::datafile::{DataFileSet, pread_exact};
use crate::error::{Error, Result};
use crate::keydir::KeydirEntry;

/// Keydir entries copied out under the keydir's read lock, with a read
/// handle for every data file they point into.
struct Pinned {
    entries: Vec<(Box<[u8]>, KeydirEntry)>,
    files: HashMap<u32, Arc<File>>,
}

impl Pinned {
    /// Copy `entries` out and take a handle for each file they point into.
    /// Call it under the keydir's read lock. It does no disk I/O: every
    /// handle is already cached.
    fn pin<'k>(
        files: &DataFileSet,
        entries: impl Iterator<Item = (&'k [u8], &'k KeydirEntry)>,
    ) -> Result<Self> {
        let mut pinned = Self {
            entries: Vec::new(),
            files: HashMap::new(),
        };
        for (key, entry) in entries {
            if let Entry::Vacant(slot) = pinned
                .files
                .entry(entry.file_id)
            {
                slot.insert(files.handle(entry.file_id)?);
            }
            pinned
                .entries
                .push((Box::from(key), *entry));
        }
        Ok(pinned)
    }

    /// Read each pinned entry's value, in the order the entries were pinned.
    fn read(self) -> impl Iterator<Item = Result<(Box<[u8]>, Vec<u8>)>> {
        self.read_versioned()
            .map(|found| found.map(|(key, found)| (key, found.value)))
    }

    /// [`read`](Self::read), with each value's version.
    fn read_versioned(self) -> impl Iterator<Item = Result<(Box<[u8]>, Versioned)>> {
        let files = self.files;
        self.entries
            .into_iter()
            .map(move |(key, entry)| {
                let value = read_value(&files[&entry.file_id], entry)?;
                Ok((
                    key,
                    Versioned {
                        value,
                        version: entry.version,
                    },
                ))
            })
    }
}

/// Read the value `entry` points at through `file`, a handle taken for
/// `entry.file_id` while `entry` was current. It reads exactly the value's
/// bytes: no header, and no CRC check on the read path.
fn read_value(file: &File, entry: KeydirEntry) -> Result<Vec<u8>> {
    Ok(pread_exact(file, entry.value_pos, entry.value_size)?)
}

impl Engine {
    /// [`Bitcask::get`](crate::Bitcask::get), with `between_lookup_and_read`
    /// run after the keydir lookup and before the value is read. Production
    /// passes a no-op; tests run a whole merge there.
    pub(super) fn get_with_hook(
        &self,
        key: &[u8],
        between_lookup_and_read: impl FnOnce(KeydirEntry),
    ) -> Result<Option<Vec<u8>>> {
        Ok(self
            .read_with_hook(key, between_lookup_and_read)?
            .map(|found| found.value))
    }

    /// The current value of `key` and its version, or `Ok(None)` if it has
    /// none.
    ///
    /// A version is the sequence number of the write that stored the value:
    /// every write gets a higher one than any before it, so the version
    /// changes on every put of the key and never repeats, not even after the
    /// key is deleted and put again. That makes it an exact guard for a
    /// conditional write ([`Cond::Version`](crate::Cond::Version)). A value
    /// written by yabiir 0.8 or earlier, which recorded no versions, has
    /// version 1 until it is next written.
    pub fn get_versioned(&self, key: &[u8]) -> Result<Option<Versioned>> {
        self.read_with_hook(key, |_| {})
    }

    /// [`get_versioned`](Self::get_versioned), with the hook
    /// [`get_with_hook`](Self::get_with_hook) describes.
    fn read_with_hook(
        &self,
        key: &[u8],
        between_lookup_and_read: impl FnOnce(KeydirEntry),
    ) -> Result<Option<Versioned>> {
        let start = Instant::now();
        let found = self
            .keydir
            .with_read(|keydir| {
                keydir
                    .get(key)
                    .map(|entry| {
                        self.files
                            .handle(entry.file_id)
                            .map(|file| (entry, file))
                    })
                    .transpose()
            })?;
        let value = match found {
            Some((entry, file)) => {
                between_lookup_and_read(entry);
                Some(Versioned {
                    value: read_value(&file, entry)?,
                    version: entry.version,
                })
            }
            None => None,
        };
        self.metrics
            .record_get(start.elapsed());
        Ok(value)
    }

    /// [`Bitcask::fold`](crate::Bitcask::fold), with `after_snapshot` run
    /// once the keydir snapshot is taken and before any value is read: the
    /// same window as [`Engine::get_with_hook`], held open for the whole
    /// fold.
    pub(super) fn fold_with_hook<A>(
        &self,
        mut f: impl FnMut(&[u8], &[u8], A) -> A,
        init: A,
        after_snapshot: impl FnOnce(),
    ) -> Result<A> {
        let pinned = self
            .keydir
            .with_read(|keydir| Pinned::pin(&self.files, keydir.iter()))?;
        after_snapshot();
        let mut acc = init;
        for pair in pinned.read() {
            let (key, value) = pair?;
            acc = f(&key, &value, acc);
        }
        Ok(acc)
    }

    /// Every live key, as of one instant.
    pub(super) fn keys(&self) -> Vec<Vec<u8>> {
        self.keydir
            .with_read(|keydir| {
                keydir
                    .iter()
                    .map(|(key, _)| key.to_vec())
                    .collect()
            })
    }

    /// Every live `(key, value)` pair whose key lies between `start` and
    /// `end`, in key order: one descent into the keydir and a walk, instead
    /// of a `fold` over every key. Needs a sorted keydir, that is, a store
    /// opened with [`KeyOrder::Sorted`](crate::KeyOrder::Sorted); on a hashed
    /// one it returns [`Error::Unordered`]. Like `fold`, it reads the keys
    /// in range as of one instant, and is safe against a concurrent merge.
    pub fn scan(&self, start: Bound<&[u8]>, end: Bound<&[u8]>) -> Result<Vec<(Vec<u8>, Vec<u8>)>> {
        let pinned = self
            .keydir
            .with_read(|keydir| match keydir.range(start, end) {
                Some(range) => Pinned::pin(&self.files, range),
                None => Err(Error::Unordered),
            })?;
        pinned
            .read()
            .map(|pair| pair.map(|(key, value)| (key.into_vec(), value)))
            .collect()
    }

    /// Every live key between `start` and `end`, in key order, without
    /// their values: the keys are copied out of the keydir under its read
    /// lock, and nothing is read from disk. Needs a sorted keydir, like
    /// [`scan`](Self::scan), and returns [`Error::Unordered`] on a hashed
    /// one.
    pub fn scan_keys(&self, start: Bound<&[u8]>, end: Bound<&[u8]>) -> Result<Vec<Vec<u8>>> {
        self.scan_keys_page(start, end, Direction::Forward, usize::MAX)
    }

    /// One page of [`scan_keys`](Self::scan_keys): up to `limit` live keys
    /// between `start` and `end`, in key order or, with
    /// [`Direction::Reverse`], in reverse key order, as of one instant.
    /// Nothing is read from disk. Page through a range the way
    /// [`scan_page`](Self::scan_page) describes.
    pub fn scan_keys_page(
        &self,
        start: Bound<&[u8]>,
        end: Bound<&[u8]>,
        direction: Direction,
        limit: usize,
    ) -> Result<Vec<Vec<u8>>> {
        self.keydir
            .with_read(|keydir| {
                let range = keydir
                    .range(start, end)
                    .ok_or(Error::Unordered)?;
                let key = |(key, _): (&[u8], &KeydirEntry)| key.to_vec();
                Ok(match direction {
                    Direction::Forward => range
                        .take(limit)
                        .map(key)
                        .collect(),
                    Direction::Reverse => range
                        .rev()
                        .take(limit)
                        .map(key)
                        .collect(),
                })
            })
    }

    /// How many live keys lie between `start` and `end`, counted in the
    /// keydir: no record is read. A sorted keydir walks the range; a hashed
    /// one walks every key and tests it against the bounds.
    pub fn count(&self, start: Bound<&[u8]>, end: Bound<&[u8]>) -> usize {
        self.keydir
            .with_read(|keydir| match keydir.range(start, end) {
                Some(range) => range.count(),
                None => keydir
                    .iter()
                    .filter(|(key, _)| std::ops::RangeBounds::<[u8]>::contains(&(start, end), *key))
                    .count(),
            })
    }

    /// One page of a scan: up to `limit` live keys between `start` and `end`,
    /// with their values and versions, in key order or, with
    /// [`Direction::Reverse`], in reverse key order. Needs a sorted keydir,
    /// like [`scan`](Self::scan), and reads the page as of one instant.
    ///
    /// To read the next page, scan again from just past the last key
    /// returned: with `start: Bound::Excluded(last)` going forward, or `end:
    /// Bound::Excluded(last)` in reverse. A page shorter than `limit` is the
    /// last one. Only the page's values are read from disk.
    pub fn scan_page(
        &self,
        start: Bound<&[u8]>,
        end: Bound<&[u8]>,
        direction: Direction,
        limit: usize,
    ) -> Result<Vec<(Vec<u8>, Versioned)>> {
        let pinned = self
            .keydir
            .with_read(|keydir| match keydir.range(start, end) {
                Some(range) => match direction {
                    Direction::Forward => Pinned::pin(&self.files, range.take(limit)),
                    Direction::Reverse => Pinned::pin(
                        &self.files,
                        range
                            .rev()
                            .take(limit),
                    ),
                },
                None => Err(Error::Unordered),
            })?;
        pinned
            .read_versioned()
            .map(|found| found.map(|(key, found)| (key.into_vec(), found)))
            .collect()
    }
}
