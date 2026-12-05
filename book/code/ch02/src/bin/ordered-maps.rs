//! Three ordered structures a sorted keydir could use, outside the store: the B-tree yabiir uses, a
//! skip list (crossbeam's, which readers can share without a lock), and a sorted vector. A million
//! keys inserted in shuffled order, got in another order, and scanned 100 at a time from random
//! starts. Then a sorted vector kept sorted one insert at a time, against the B-tree.
//!
//! usage: ordered-maps

use std::collections::BTreeMap;
use std::hint::black_box;
use std::time::Instant;

use crossbeam_skiplist::SkipMap;

const KEYS: u64 = 1_000_000;
const SCANS: u64 = 100_000;
const SCAN: usize = 100;
const RUNS: usize = 3;

/// What a keydir keeps per key: file, position, length and sequence number.
#[derive(Clone, Copy)]
#[allow(dead_code)]
struct Entry {
    file: u32,
    len: u32,
    pos: u64,
    seq: u64,
}

fn key(i: u64) -> Vec<u8> {
    format!("key-{i:07}").into_bytes()
}

/// A permutation of 0..n: multiplying by a number coprime to it.
fn shuffled(i: u64, n: u64) -> u64 {
    i.wrapping_mul(611_953) % n
}

fn entry(i: u64) -> Entry {
    Entry {
        file: 1,
        len: 40,
        pos: i * 40,
        seq: i,
    }
}

/// Nanoseconds per operation: insert, get, and a scan of `SCAN` keys.
fn btree() -> [f64; 3] {
    let t = Instant::now();
    let mut map = BTreeMap::new();
    for i in 0..KEYS {
        map.insert(key(shuffled(i, KEYS)), entry(i));
    }
    let insert = t
        .elapsed()
        .as_nanos() as f64
        / KEYS as f64;
    let keys: Vec<Vec<u8>> = (0..KEYS)
        .map(|i| key(shuffled(i * 7, KEYS)))
        .collect();
    let t = Instant::now();
    for k in &keys {
        black_box(map.get(k));
    }
    let get = t
        .elapsed()
        .as_nanos() as f64
        / KEYS as f64;
    let t = Instant::now();
    for s in 0..SCANS {
        let from = key(shuffled(s * 13, KEYS - SCAN as u64));
        black_box(
            map.range(from..)
                .take(SCAN)
                .count(),
        );
    }
    let scan = t
        .elapsed()
        .as_nanos() as f64
        / SCANS as f64;
    [insert, get, scan]
}

fn skiplist() -> [f64; 3] {
    let t = Instant::now();
    let map = SkipMap::new();
    for i in 0..KEYS {
        map.insert(key(shuffled(i, KEYS)), entry(i));
    }
    let insert = t
        .elapsed()
        .as_nanos() as f64
        / KEYS as f64;
    let keys: Vec<Vec<u8>> = (0..KEYS)
        .map(|i| key(shuffled(i * 7, KEYS)))
        .collect();
    let t = Instant::now();
    for k in &keys {
        black_box(
            map.get(k)
                .map(|e| *e.value()),
        );
    }
    let get = t
        .elapsed()
        .as_nanos() as f64
        / KEYS as f64;
    let t = Instant::now();
    for s in 0..SCANS {
        let from = key(shuffled(s * 13, KEYS - SCAN as u64));
        black_box(
            map.range(from..)
                .take(SCAN)
                .count(),
        );
    }
    let scan = t
        .elapsed()
        .as_nanos() as f64
        / SCANS as f64;
    [insert, get, scan]
}

/// The vector is built the way an open could build it: every key pushed, then one sort.
fn vector() -> [f64; 3] {
    let t = Instant::now();
    let mut v: Vec<(Vec<u8>, Entry)> = Vec::new();
    for i in 0..KEYS {
        v.push((key(shuffled(i, KEYS)), entry(i)));
    }
    v.sort_unstable_by(|a, b| {
        a.0.cmp(&b.0)
    });
    let insert = t
        .elapsed()
        .as_nanos() as f64
        / KEYS as f64;
    let keys: Vec<Vec<u8>> = (0..KEYS)
        .map(|i| key(shuffled(i * 7, KEYS)))
        .collect();
    let t = Instant::now();
    for k in &keys {
        black_box(
            v.binary_search_by(|e| {
                e.0.as_slice()
                    .cmp(k)
            })
            .ok()
            .map(|i| v[i].1),
        );
    }
    let get = t
        .elapsed()
        .as_nanos() as f64
        / KEYS as f64;
    let t = Instant::now();
    for s in 0..SCANS {
        let from = key(shuffled(s * 13, KEYS - SCAN as u64));
        let at = v.partition_point(|e| e.0 < from);
        black_box(
            v[at..]
                .iter()
                .take(SCAN)
                .count(),
        );
    }
    let scan = t
        .elapsed()
        .as_nanos() as f64
        / SCANS as f64;
    [insert, get, scan]
}

/// Nanoseconds per insert, `n` keys in shuffled order, keeping a vector sorted, and a B-tree.
fn one_at_a_time(n: u64) -> [f64; 2] {
    let t = Instant::now();
    let mut v: Vec<(Vec<u8>, Entry)> = Vec::new();
    for i in 0..n {
        let k = key(shuffled(i, n));
        let at = v.partition_point(|e| e.0 < k);
        v.insert(at, (k, entry(i)));
    }
    let vector = t
        .elapsed()
        .as_nanos() as f64
        / n as f64;
    black_box(&v);
    let t = Instant::now();
    let mut map = BTreeMap::new();
    for i in 0..n {
        map.insert(key(shuffled(i, n)), entry(i));
    }
    let btree = t
        .elapsed()
        .as_nanos() as f64
        / n as f64;
    black_box(&map);
    [vector, btree]
}

fn median<const N: usize>(f: impl Fn() -> [f64; N]) -> [f64; N] {
    let runs: Vec<[f64; N]> = (0..RUNS)
        .map(|_| f())
        .collect();
    std::array::from_fn(|c| {
        let mut v: Vec<f64> = runs
            .iter()
            .map(|r| r[c])
            .collect();
        v.sort_by(f64::total_cmp);
        v[RUNS / 2]
    })
}

fn main() {
    println!("{KEYS} keys, scans of {SCAN} keys, median of {RUNS} runs");
    println!(
        "{:<14} {:>11} {:>9} {:>14}",
        "structure", "insert (ns)", "get (ns)", "scan 100 (ns)"
    );
    for (name, f) in [
        ("B-tree", btree as fn() -> [f64; 3]),
        ("skip list", skiplist),
        ("sorted vector", vector),
    ] {
        let [insert, get, scan] = median(f);
        let mark = if name == "sorted vector" { "*" } else { " " };
        println!("{name:<14} {insert:>10.0}{mark} {get:>9.0} {scan:>14.0}");
    }
    println!("* pushed in any order, then sorted once");
    println!();
    println!("kept sorted one insert at a time, ns per insert");
    println!("{:>9} {:>14} {:>9}", "keys", "sorted vector", "B-tree");
    for n in [10_000, 30_000, 100_000] {
        let [vector, btree] = median(|| one_at_a_time(n));
        println!("{n:>9} {vector:>14.0} {btree:>9.0}");
    }
}
