//! A foreign key under concurrent writers. In each round, one thread inserts
//! a computer that names a new maker while another deletes that maker. One
//! of the two should be refused. With the maker only checked to exist, both
//! can succeed, and the computer is left naming nothing. With the maker
//! touched, they can't. The insert waits a different time after each
//! round starts, from 0 to 255 µs. Then the cost of the touch: bytes written per insert.
//!
//! usage: reference-race <empty-dir>

use std::path::Path;
use std::sync::Barrier;
use std::time::{Duration, Instant};

use yabiir::{Bitcask, Engine, KeyOrder, Options};
use yabiir_sql::catalog::{Database, Outcome, parse};
use yabiir_sql::table::{Error, Hold};

const ROUNDS: usize = 1000;

fn run(db: &Database, text: &str) -> Result<Outcome, Error> {
    db.run(&parse(text).unwrap())
}

fn open(dir: &Path, hold: Hold) -> (Engine, &'static str) {
    let store = Engine::open(dir, Options { key_order: KeyOrder::Sorted, ..Options::default() })
        .unwrap();
    let db = Database::open(&store).unwrap();
    run(&db, "CREATE TABLE makers (since INTEGER)").unwrap();
    run(&db, "CREATE TABLE computers (maker TEXT REFERENCES makers)").unwrap();
    let name = match hold {
        Hold::Exists => "exists",
        Hold::Touch => "touch",
    };
    (store, name)
}

fn race(dir: &Path, hold: Hold) {
    let (store, name) = open(dir, hold);
    let db = Database::open(&store).unwrap().with_hold(hold);
    let barrier = Barrier::new(2);
    let (inserted, deleted) = std::thread::scope(|s| {
        let inserter = s.spawn(|| {
            let mut ok = vec![false; ROUNDS];
            for (r, ok) in ok.iter_mut().enumerate() {
                barrier.wait();
                // A delay from 0 to 255 µs, so the insert lands at every point
                // of the delete's work, not only before it starts.
                let until = Instant::now() + Duration::from_micros((r as u64 * 37) % 256);
                while Instant::now() < until {}
                *ok = match run(&db, &format!("INSERT INTO computers VALUES ('c{r}', 'm{r}')")) {
                    Ok(_) => true,
                    Err(Error::UnknownReference { .. }) => false,
                    Err(e) => panic!("{e}"),
                };
            }
            ok
        });
        let deleter = s.spawn(|| {
            let mut ok = vec![false; ROUNDS];
            for (r, ok) in ok.iter_mut().enumerate() {
                run(&db, &format!("INSERT INTO makers VALUES ('m{r}', {r})")).unwrap();
                barrier.wait();
                *ok = match run(&db, &format!("DELETE FROM makers WHERE key = 'm{r}'")) {
                    Ok(Outcome::Deleted(d)) => d.rows == 1,
                    Err(Error::StillReferenced { .. }) => false,
                    other => panic!("{other:?}"),
                };
            }
            ok
        });
        (inserter.join().unwrap(), deleter.join().unwrap())
    });
    let both = inserted.iter().zip(&deleted).filter(|(i, d)| **i && **d).count();
    let only_insert = inserted.iter().zip(&deleted).filter(|(i, d)| **i && !**d).count();
    let only_delete = inserted.iter().zip(&deleted).filter(|(i, d)| !**i && **d).count();
    let Outcome::Rows(dangling) =
        run(&db, "SELECT maker FROM computers EXCEPT SELECT key FROM makers").unwrap()
    else {
        unreachable!()
    };
    println!(
        "{name:<8} {ROUNDS:>6} {only_insert:>8} {only_delete:>8} {both:>6} {:>9}",
        dangling.rows.len()
    );
    store.close().unwrap();
}

fn bytes(dir: &Path) -> u64 {
    std::fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap())
        .filter(|e| e.file_name().to_string_lossy().ends_with(".data"))
        .map(|e| e.metadata().unwrap().len())
        .sum()
}

fn cost(dir: &Path, hold: Hold) {
    let (store, name) = open(dir, hold);
    let db = Database::open(&store).unwrap().with_hold(hold);
    run(&db, "INSERT INTO makers VALUES ('commodore', 1954)").unwrap();
    store.sync().unwrap();
    let before = bytes(dir);
    for i in 0..1000 {
        run(&db, &format!("INSERT INTO computers VALUES ('c{i:04}', 'commodore')")).unwrap();
    }
    store.sync().unwrap();
    let per = (bytes(dir) - before) as f64 / 1000.0;
    println!("{name:<8} {:>6} {per:>14.1}", 1000);
    store.close().unwrap();
}

fn main() {
    let dir = std::env::args().nth(1).expect("usage: reference-race <empty-dir>");
    let dir = Path::new(&dir);
    println!("hold     rounds  insert   delete   both  dangling");
    race(&dir.join("race-exists"), Hold::Exists);
    race(&dir.join("race-touch"), Hold::Touch);
    println!();
    println!("hold     inserts  bytes/insert");
    cost(&dir.join("cost-exists"), Hold::Exists);
    cost(&dir.join("cost-touch"), Hold::Touch);
}
