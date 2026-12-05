//! The cost of a join on a foreign key: `a` has n rows, each naming one row
//! of `b` by its key, and every method computes the same n rows. For a few
//! n, in a hashed and a sorted store, reports the records each method read
//! and the median time of five runs (one, for the product). The product
//! runs only at the smallest n.
//!
//! usage: join-cost <empty-dir>

use std::path::Path;
use std::time::Instant;

use yabiir::{Bitcask, Engine, KeyOrder, Options};
use yabiir_sql::catalog::{Database, JoinMethod, Outcome, Statement, parse};

const QUERY: &str = "SELECT a.key, b.v FROM a, b WHERE a.ref = b.key";

fn run(db: &Database, text: &str) -> Outcome {
    db.run(&parse(text).unwrap()).unwrap()
}

fn measure(dir: &Path, key_order: KeyOrder, n: usize) {
    let store = Engine::open(dir, Options { key_order, ..Options::default() }).unwrap();
    {
        let db = Database::open(&store).unwrap();
        run(&db, "CREATE TABLE a (ref TEXT)");
        run(&db, "CREATE TABLE b (v INTEGER)");
        for i in 0..n {
            run(&db, &format!("INSERT INTO a VALUES ('a{i:06}', 'b{:06}')", n - 1 - i));
            run(&db, &format!("INSERT INTO b VALUES ('b{i:06}', {i})"));
        }
    }
    let order = match key_order {
        KeyOrder::Hashed => "hashed",
        KeyOrder::Sorted => "sorted",
    };
    for method in [JoinMethod::Lookup, JoinMethod::Merge, JoinMethod::Hash, JoinMethod::Product] {
        if method == JoinMethod::Product && n > 1000 {
            continue;
        }
        let db = Database::open(&store).unwrap().with_join(method);
        let Statement::Query(query) = parse(QUERY).unwrap() else { unreachable!() };
        let plan = db.plan(&query).unwrap();
        let runs = if method == JoinMethod::Product { 1 } else { 5 };
        let mut times = Vec::new();
        let mut found = None;
        for _ in 0..runs {
            let start = Instant::now();
            found = Some(db.execute(&plan).unwrap());
            times.push(start.elapsed().as_secs_f64() * 1e3);
        }
        times.sort_by(f64::total_cmp);
        let ms = times[runs / 2];
        let found = found.unwrap();
        assert_eq!(found.rows.len(), n);
        println!(
            "{order:<7} {n:>6} {:<8} {:>10} {ms:>9.1}",
            format!("{method:?}").to_lowercase(),
            found.visited
        );
    }
    store.close().unwrap();
}

fn main() {
    let dir = std::env::args().nth(1).expect("usage: join-cost <empty-dir>");
    let dir = Path::new(&dir);
    println!("{QUERY}");
    println!("{:<7} {:>6} {:<8} {:>10} {:>9}", "store", "n", "method", "read", "ms");
    for key_order in [KeyOrder::Hashed, KeyOrder::Sorted] {
        for n in [1000, 10000] {
            measure(&dir.join(format!("{key_order:?}-{n}")), key_order, n);
        }
    }
}
