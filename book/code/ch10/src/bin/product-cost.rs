//! The cost of σ over ×: two tables of n rows each, joined on an attribute
//! by `WHERE`, for a few n, in a hashed and a sorted store. Reports the rows
//! of the product, the rows of the answer, the records the plan read, and
//! the time of one run.
//!
//! usage: product-cost <empty-dir>

use std::path::Path;
use std::time::Instant;

use yabiir::{Bitcask, Engine, KeyOrder, Options};
use yabiir_sql::catalog::{Database, JoinMethod, Outcome, parse};

fn run(db: &Database, text: &str) -> Outcome {
    db.run(&parse(text).unwrap()).unwrap()
}

fn measure(dir: &Path, key_order: KeyOrder, n: usize) {
    let store = Engine::open(dir, Options { key_order, ..Options::default() }).unwrap();
    let db = Database::open(&store).unwrap().with_join(JoinMethod::Product);
    run(&db, "CREATE TABLE a (v INTEGER)");
    run(&db, "CREATE TABLE b (v INTEGER)");
    for i in 0..n {
        run(&db, &format!("INSERT INTO a VALUES ('a{i:04}', {i})"));
        run(&db, &format!("INSERT INTO b VALUES ('b{i:04}', {})", n - 1 - i));
    }
    let query = "SELECT a.key, b.key FROM a, b WHERE a.v = b.v";
    let start = Instant::now();
    let Outcome::Rows(found) = run(&db, query) else { unreachable!() };
    let ms = start.elapsed().as_secs_f64() * 1e3;
    let order = match key_order {
        KeyOrder::Hashed => "hashed",
        KeyOrder::Sorted => "sorted",
    };
    println!(
        "{order:<7} {n:>5} {:>9} {:>6} {:>10} {ms:>9.1}",
        n * n,
        found.rows.len(),
        found.visited
    );
    store.close().unwrap();
}

fn main() {
    let dir = std::env::args().nth(1).expect("usage: product-cost <empty-dir>");
    let dir = Path::new(&dir);
    println!("SELECT a.key, b.key FROM a, b WHERE a.v = b.v");
    println!("{:<7} {:>5} {:>9} {:>6} {:>10} {:>9}", "store", "n", "product", "rows", "read", "ms");
    for key_order in [KeyOrder::Hashed, KeyOrder::Sorted] {
        for n in [10, 100, 1000] {
            measure(&dir.join(format!("{key_order:?}-{n}")), key_order, n);
        }
    }
}
