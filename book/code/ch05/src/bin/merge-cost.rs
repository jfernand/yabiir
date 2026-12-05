//! When to merge: the time a merge takes against the space it gives back, for a store of the same
//! live rows and more and more dead records beside them.
//!
//! usage: merge-cost <empty-dir>

use std::fs;
use std::path::Path;
use std::time::{Duration, Instant};

use attributes::computers;
use yabiir::{Bitcask, Engine, Options};
use yabiir_sql::table::Datum;

const ROWS: usize = 100_000;
const RUNS: usize = 3;

/// Bytes in data files.
fn data_bytes(dir: &Path) -> u64 {
    fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap())
        .filter(|e| {
            e.file_name()
                .to_string_lossy()
                .ends_with(".bitcask.data")
        })
        .map(|e| {
            e.metadata()
                .unwrap()
                .len()
        })
        .sum()
}

/// A store of `ROWS` live rows and `dead` replaced ones in `dir`; its bytes before and after a
/// merge, and the merge's time.
fn once(dir: &Path, dead: usize) -> (u64, u64, Duration) {
    fs::create_dir_all(dir).unwrap();
    let store = Engine::open(dir, Options::default()).unwrap();
    let schema = computers();
    let row = |year: i64| schema.encode(&[Datum::Text("commodore".into()), Datum::Integer(year)]);
    // The replaced records first, spread over every key, then each key's live row.
    for i in 0..dead {
        let key = format!("key-{:06}", i % ROWS);
        store
            .put(
                key.as_bytes(),
                &row(1900 + (i / ROWS) as i64),
                yabiir::now_unix(),
            )
            .unwrap();
    }
    for i in 0..ROWS {
        store
            .put(
                format!("key-{i:06}").as_bytes(),
                &row(1982),
                yabiir::now_unix(),
            )
            .unwrap();
    }
    let before = data_bytes(dir);
    let start = Instant::now();
    store
        .merge()
        .unwrap();
    let took = start.elapsed();
    let after = data_bytes(dir);
    assert_eq!(
        store
            .list_keys()
            .unwrap()
            .len(),
        ROWS
    );
    (before, after, took)
}

fn main() {
    let dir = std::env::args()
        .nth(1)
        .expect("usage: merge-cost <empty-dir>");
    let dir = Path::new(&dir);
    println!("{ROWS} live rows; each time is the median of {RUNS} merges");
    println!(
        "{:>5} {:>11} {:>11} {:>11} {:>8} {:>8}",
        "dead", "data bytes", "after", "recovered", "merge", "MB/s back"
    );
    for dead_share in [0, 10, 25, 50, 75, 90] {
        // Dead records of the same size as live ones, so the share of records is the share of
        // bytes, nearly.
        let dead = ROWS * dead_share / (100 - dead_share);
        let mut runs: Vec<(u64, u64, Duration)> = (0..RUNS)
            .map(|run| once(&dir.join(format!("{dead_share}-{run}")), dead))
            .collect();
        runs.sort_by_key(|r| r.2);
        let (before, after, took) = runs[RUNS / 2];
        let back = before - after;
        println!(
            "{:>4}% {before:>11} {after:>11} {back:>11} {:>6.0}ms {:>8.0}",
            dead_share,
            took.as_secs_f64() * 1e3,
            back as f64 / 1e6 / took.as_secs_f64()
        );
    }
}
