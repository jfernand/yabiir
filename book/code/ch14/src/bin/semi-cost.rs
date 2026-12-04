//! Subqueries run once per row, against semi-joins and anti-joins. The data is
//! that of Chapter 13's `division-cost`: `computers` built from n rows for
//! n/4 makers, `wanted` holding 1980 and 1982. Two queries: division as a
//! double NOT EXISTS (run once per maker, with a hash anti-join inside), and the computers whose key
//! is also in `consoles`, which holds every tenth computer's key (a lookup
//! semi-join, which the planner runs as a merge in a sorted store). For each
//! n, in a sorted store, reports the records read and the time of one run:
//! with every subquery run once per row (only at the smallest n), as a
//! lookup, and as the planner chooses.
//!
//! usage: semi-cost <empty-dir>

use std::path::Path;
use std::time::Instant;

use yabiir::{Bitcask, Engine, KeyOrder, Options};
use yabiir_sql::catalog::{Database, JoinMethod, Outcome, parse};

const DIVISION: &str = "SELECT DISTINCT c.maker FROM computers c WHERE NOT EXISTS \
    (SELECT * FROM wanted w WHERE NOT EXISTS \
    (SELECT * FROM computers d WHERE d.maker = c.maker AND d.year = w.year))";
const BY_KEY: &str = "SELECT c.key FROM computers c WHERE EXISTS \
    (SELECT * FROM consoles k WHERE k.key = c.key)";

fn run(db: &Database, text: &str) -> Outcome {
    db.run(&parse(text).unwrap()).unwrap()
}

fn measure(dir: &Path, n: usize) {
    let store =
        Engine::open(dir, Options { key_order: KeyOrder::Sorted, ..Options::default() }).unwrap();
    let db = Database::open(&store).unwrap();
    run(&db, "CREATE TABLE computers (maker TEXT, year INTEGER)");
    run(&db, "CREATE TABLE wanted (year INTEGER)");
    run(&db, "CREATE TABLE consoles (year INTEGER)");
    let makers = n / 4;
    let mut rows = 0;
    for i in 0..n {
        let (maker, year) = (i % makers, 1980 + i / makers);
        if maker % 3 == 0 && year == 1982 {
            continue;
        }
        run(&db, &format!("INSERT INTO computers VALUES ('k{i:05}', 'm{maker:05}', {year})"));
        if i % 10 == 0 {
            run(&db, &format!("INSERT INTO consoles VALUES ('k{i:05}', {year})"));
        }
        rows += 1;
    }
    run(&db, "INSERT INTO wanted VALUES ('a', 1980)");
    run(&db, "INSERT INTO wanted VALUES ('b', 1982)");
    let per_row = Database::open(&store).unwrap().with_join(JoinMethod::Product);
    let lookup = Database::open(&store).unwrap().with_join(JoinMethod::Lookup);
    for (query, text) in [("division", DIVISION), ("by key", BY_KEY)] {
        for (how, db) in [("per row", &per_row), ("lookup", &lookup), ("planner", &db)] {
            if (how == "per row" && n > 400) || (how == "lookup" && query == "division") {
                continue;
            }
            let start = Instant::now();
            let Outcome::Rows(found) = run(db, text) else { unreachable!() };
            let ms = start.elapsed().as_secs_f64() * 1000.0;
            println!(
                "{rows:>6} {query:<9} {how:<10} {:>7} {:>10} {ms:>9.1}",
                found.rows.len(),
                found.visited
            );
        }
    }
    store.close().unwrap();
}

fn main() {
    let dir = std::env::args().nth(1).expect("usage: semi-cost <empty-dir>");
    println!("{DIVISION}");
    println!("{BY_KEY}");
    println!("  rows query     how         answer       read        ms");
    for n in [400, 4000, 40000] {
        measure(&Path::new(&dir).join(n.to_string()), n);
    }
}
