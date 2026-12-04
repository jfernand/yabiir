//! What a delete of a maker costs as `computers` grows: the check that no
//! computer names it, against the index of `computers.maker` and against
//! every row of `computers`. In a sorted store, `n` computers by `n / 10`
//! makers, and 100 more makers that nothing names, each deleted. Reports
//! the median time of the 100 deletes, in µs.
//!
//! usage: delete-cost <empty-dir>

use std::path::Path;
use std::time::Instant;

use yabiir::{Bitcask, Engine, KeyOrder, Options};
use yabiir_sql::catalog::{Database, parse};

const DELETES: usize = 100;

fn run(db: &Database, text: &str) {
    db.run(&parse(text).unwrap()).unwrap();
}

/// The median time of a delete, in µs, of each of the unnamed makers.
fn deletes(db: &Database, tag: &str) -> f64 {
    let mut times: Vec<f64> = (0..DELETES)
        .map(|i| {
            let start = Instant::now();
            run(db, &format!("DELETE FROM makers WHERE key = 'free-{tag}-{i:03}'"));
            start.elapsed().as_secs_f64() * 1e6
        })
        .collect();
    times.sort_by(f64::total_cmp);
    times[DELETES / 2]
}

fn main() {
    let dir = std::env::args().nth(1).expect("usage: delete-cost <empty-dir>");
    println!("{:>7} {:>12} {:>12}", "n", "index µs", "scan µs");
    for n in [1_000, 10_000, 100_000] {
        let path = Path::new(&dir).join(n.to_string());
        let store =
            Engine::open(&path, Options { key_order: KeyOrder::Sorted, ..Options::default() })
                .unwrap();
        let db = Database::open(&store).unwrap();
        run(&db, "CREATE TABLE makers (since INTEGER)");
        run(&db, "CREATE TABLE computers (maker TEXT REFERENCES makers)");
        for m in 0..n / 10 {
            run(&db, &format!("INSERT INTO makers VALUES ('m{m:05}', 1970)"));
        }
        for i in 0..n {
            run(&db, &format!("INSERT INTO computers VALUES ('c{i:06}', 'm{:05}')", i % (n / 10)));
        }
        for tag in ["index", "scan"] {
            for i in 0..DELETES {
                run(&db, &format!("INSERT INTO makers VALUES ('free-{tag}-{i:03}', 1990)"));
            }
        }
        let index = deletes(&db, "index");
        // The scan reads every computer for each delete: only up to 10,000.
        let scan = if n <= 10_000 {
            let scanned = Database::open(&store).unwrap().without_reference_index();
            format!("{:>12.1}", deletes(&scanned, "scan"))
        } else {
            format!("{:>12}", "-")
        };
        println!("{n:>7} {index:>12.1} {scan}");
        store.close().unwrap();
    }
}
