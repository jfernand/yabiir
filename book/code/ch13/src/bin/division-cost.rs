//! Division two ways: Codd's ÷ as `DIVIDE BY`, and SQL's double `NOT EXISTS`.
//! `computers` has n rows: n/4 makers, each with a computer in each of the
//! years 1980 to 1983, except that every third maker has none in 1982.
//! `wanted` holds 1980 and 1982, so two thirds of the makers are the answer.
//! For each n, in a hashed and a sorted store, reports the records each
//! query read and the time of one run.
//!
//! usage: division-cost <empty-dir>

use std::path::Path;
use std::time::Instant;

use yabiir::{Bitcask, Engine, KeyOrder, Options};
use yabiir_sql::catalog::{Database, JoinMethod, Outcome, parse};

const DIVIDE: &str = "SELECT maker, year FROM computers DIVIDE BY SELECT year FROM wanted";
const NOT_EXISTS: &str = "SELECT DISTINCT c.maker FROM computers c WHERE NOT EXISTS \
    (SELECT * FROM wanted w WHERE NOT EXISTS \
    (SELECT * FROM computers d WHERE d.maker = c.maker AND d.year = w.year))";

fn run(db: &Database, text: &str) -> Outcome {
    db.run(&parse(text).unwrap()).unwrap()
}

fn measure(dir: &Path, key_order: KeyOrder, n: usize) {
    let store = Engine::open(dir, Options { key_order, ..Options::default() }).unwrap();
    // Subqueries run once per row: no semi-joins (Chapter 14).
    let db = Database::open(&store).unwrap().with_join(JoinMethod::Product);
    run(&db, "CREATE TABLE computers (maker TEXT, year INTEGER)");
    run(&db, "CREATE TABLE wanted (year INTEGER)");
    let makers = n / 4;
    let mut rows = 0;
    for i in 0..n {
        let (maker, year) = (i % makers, 1980 + i / makers);
        if maker % 3 == 0 && year == 1982 {
            continue;
        }
        run(&db, &format!("INSERT INTO computers VALUES ('k{i:05}', 'm{maker:05}', {year})"));
        rows += 1;
    }
    run(&db, "INSERT INTO wanted VALUES ('a', 1980)");
    run(&db, "INSERT INTO wanted VALUES ('b', 1982)");
    let order = match key_order {
        KeyOrder::Hashed => "hashed",
        KeyOrder::Sorted => "sorted",
    };
    for (name, text) in [("divide", DIVIDE), ("not exists", NOT_EXISTS)] {
        let start = Instant::now();
        let Outcome::Rows(found) = run(&db, text) else { unreachable!() };
        let ms = start.elapsed().as_secs_f64() * 1000.0;
        println!(
            "{order}  {rows:>6} {name:<11} {:>7} {:>10} {ms:>9.1}",
            found.rows.len(),
            found.visited
        );
    }
    store.close().unwrap();
}

fn main() {
    let dir = std::env::args().nth(1).expect("usage: division-cost <empty-dir>");
    println!("{DIVIDE}");
    println!("{NOT_EXISTS}");
    println!("store     rows query        answer       read        ms");
    for key_order in [KeyOrder::Hashed, KeyOrder::Sorted] {
        for n in [40, 400] {
            measure(&Path::new(&dir).join(format!("{key_order:?}-{n}")), key_order, n);
        }
    }
}
