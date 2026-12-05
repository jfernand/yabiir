//! The touch's conflicts: writers inserting computers at once, all naming the same maker or each
//! naming its own, with the maker touched or only checked to exist. Each insert that touches a
//! maker rewrites its row, so two inserts naming the same maker conflict and one starts over.
//!
//! usage: touch-conflicts <empty-dir>

use std::path::Path;
use std::time::Instant;

use yabiir::{Bitcask, Engine, KeyOrder, Options};
use yabiir_sql::catalog::{Database, parse};
use yabiir_sql::table::{self, Hold};

const INSERTS: usize = 40_000;
const RUNS: usize = 3;

fn run(db: &Database, text: &str) {
    db.run(&parse(text).unwrap())
        .unwrap();
}

/// `threads` writers inserting `INSERTS` computers between them; the inserts a second, and the
/// times an insert started over, per insert.
fn once(dir: &Path, hold: Hold, threads: usize, same: bool) -> (f64, f64) {
    let store = Engine::open(
        dir,
        Options {
            key_order: KeyOrder::Sorted,
            ..Options::default()
        },
    )
    .unwrap();
    let db = Database::open(&store)
        .unwrap()
        .with_hold(hold);
    run(&db, "CREATE TABLE makers (since INTEGER)");
    run(&db, "CREATE TABLE computers (maker TEXT REFERENCES makers)");
    for t in 0..threads {
        run(&db, &format!("INSERT INTO makers VALUES ('m{t}', {t})"));
    }
    let before = table::retries();
    let start = Instant::now();
    std::thread::scope(|s| {
        for t in 0..threads {
            let db = &db;
            s.spawn(move || {
                let maker = if same { 0 } else { t };
                for i in (t..INSERTS).step_by(threads) {
                    run(
                        db,
                        &format!("INSERT INTO computers VALUES ('c{i:05}', 'm{maker}')"),
                    );
                }
            });
        }
    });
    let took = start
        .elapsed()
        .as_secs_f64();
    let retries = table::retries() - before;
    store
        .close()
        .unwrap();
    (INSERTS as f64 / took, retries as f64 / INSERTS as f64)
}

fn main() {
    let dir = std::env::args()
        .nth(1)
        .expect("usage: touch-conflicts <empty-dir>");
    let dir = Path::new(&dir);
    println!("{INSERTS} inserts, shared between the writers; the median of {RUNS} runs");
    println!(
        "{:<7} {:<6} {:>7} {:>11} {:>16}",
        "hold", "maker", "writers", "inserts/s", "retries/insert"
    );
    for (hold, name) in [(Hold::Exists, "exists"), (Hold::Touch, "touch")] {
        for (same, maker) in [(false, "own"), (true, "same")] {
            for threads in [1, 2, 4, 8] {
                if same && threads == 1 {
                    continue;
                }
                let mut runs: Vec<(f64, f64)> = (0..RUNS)
                    .map(|r| {
                        once(
                            &dir.join(format!("{name}-{maker}-{threads}-{r}")),
                            hold,
                            threads,
                            same,
                        )
                    })
                    .collect();
                runs.sort_by(|a, b| {
                    a.0.total_cmp(&b.0)
                });
                let (rate, retries) = runs[RUNS / 2];
                println!("{name:<7} {maker:<6} {threads:>7} {rate:>11.0} {retries:>16.2}");
            }
        }
    }
}
