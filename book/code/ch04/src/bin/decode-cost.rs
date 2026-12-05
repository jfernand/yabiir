//! The cost of decoding a row, apart from the cost of reading it: a million rows read with and
//! without decoding them, and decoded with nothing read.
//!
//! usage: decode-cost <empty-dir>

use std::hint::black_box;
use std::time::{Duration, Instant};

use attributes::computers;
use yabiir::{Bitcask, Engine, Options};
use yabiir_sql::table::{self, Datum, Statement};

const ROWS: usize = 1_000_000;
const RUNS: usize = 5;

/// The median of `RUNS` runs of `f`.
fn median(mut f: impl FnMut()) -> Duration {
    let mut times: Vec<Duration> = (0..RUNS)
        .map(|_| {
            let start = Instant::now();
            f();
            start.elapsed()
        })
        .collect();
    times.sort();
    times[RUNS / 2]
}

fn main() {
    let dir = std::env::args()
        .nth(1)
        .expect("usage: decode-cost <empty-dir>");
    let schema = computers();
    let store = Engine::open(&dir, Options::default()).unwrap();
    let makers = ["apple", "ibm", "acorn", "sinclair", "commodore"];
    for i in 0..ROWS {
        let row = [
            Datum::Text(makers[i % makers.len()].to_string()),
            Datum::Integer(1970 + (i % 30) as i64),
        ];
        store
            .put(
                format!("key-{i:07}").as_bytes(),
                &schema.encode(&row),
                yabiir::now_unix(),
            )
            .unwrap();
    }
    let read = median(|| {
        let bytes = store
            .fold(|_, value, n: usize| n + black_box(value).len(), 0)
            .unwrap();
        black_box(bytes);
    });
    let decoded = median(|| {
        let rows = store
            .fold(
                |_, value, n: usize| {
                    black_box(
                        schema
                            .decode(value)
                            .unwrap(),
                    );
                    n + 1
                },
                0,
            )
            .unwrap();
        black_box(rows);
    });
    let Ok(Statement::Select(select)) = table::parse("SELECT * WHERE year = 1982") else {
        unreachable!()
    };
    let plan = table::plan(&select, &schema, store.key_order()).unwrap();
    let query = median(|| {
        black_box(table::execute(&plan, &schema, &store).unwrap());
    });
    let values: Vec<Vec<u8>> = store
        .fold(
            |_, value, mut all: Vec<Vec<u8>>| {
                all.push(value.to_vec());
                all
            },
            Vec::new(),
        )
        .unwrap();
    let decode_only = median(|| {
        for value in &values {
            black_box(
                schema
                    .decode(value)
                    .unwrap(),
            );
        }
    });
    let per_row = |d: Duration| d.as_nanos() as f64 / ROWS as f64;
    println!("{ROWS} rows; each time is the median of {RUNS} runs");
    println!("{:<34} {:>9} {:>8}", "", "total", "per row");
    for (what, time) in [
        ("read every value", read),
        ("read and decode every value", decoded),
        ("SELECT * WHERE year = 1982", query),
        ("decode, values already in memory", decode_only),
    ] {
        println!(
            "{what:<34} {:>7.0}ms {:>6.0}ns",
            time.as_secs_f64() * 1e3,
            per_row(time)
        );
    }
}
