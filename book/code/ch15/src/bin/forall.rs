//! One calculus formula, "the makers with a computer from every wanted year",
//! run three ways over the data of Chapter 13: as SQL's double NOT EXISTS
//! with every subquery run once per row, as the planner of Chapter 14 runs
//! it, and as Codd's reduction would, with the ∀ a division (`DIVIDE BY`).
//! Then the same with `wanted` empty. Reports the answer and the records read.
//! Last, the oldest computers, as the formula ∀u (t.year <= u.year) says it.
//!
//! usage: forall <empty-dir>

use yabiir::{Bitcask, Engine, KeyOrder, Options};
use yabiir_sql::catalog::{Database, JoinMethod, Outcome, parse};

const NOT_EXISTS: &str = "SELECT DISTINCT c.maker FROM computers c WHERE NOT EXISTS \
    (SELECT * FROM wanted w WHERE NOT EXISTS \
    (SELECT * FROM computers d WHERE d.maker = c.maker AND d.year = w.year))";
const OLDEST: &str = "SELECT t.key FROM computers t WHERE NOT EXISTS \
    (SELECT * FROM computers u WHERE NOT t.year <= u.year)";
const DIVIDE: &str = "SELECT maker, year FROM computers DIVIDE BY SELECT year FROM wanted";

const COMPUTERS: [(&str, &str, i64); 11] = [
    ("apple-ii", "apple", 1977),
    ("apple-iii", "apple", 1980),
    ("mac", "apple", 1984),
    ("atari-400", "atari", 1979),
    ("atari-800", "atari", 1979),
    ("atari-st", "atari", 1985),
    ("pet", "commodore", 1977),
    ("c64", "commodore", 1982),
    ("amiga", "commodore", 1985),
    ("zx-spectrum", "sinclair", 1982),
    ("ql", "sinclair", 1984),
];

fn run(db: &Database, text: &str) -> Outcome {
    db.run(&parse(text).unwrap()).unwrap()
}

fn report(store: &Engine, queries: &[(&str, bool, &str)]) {
    let per_row = Database::open(store).unwrap().with_join(JoinMethod::Product);
    let planned = Database::open(store).unwrap();
    for &(how, as_written, text) in queries {
        let db = if as_written { &per_row } else { &planned };
        let Outcome::Rows(found) = run(db, text) else { unreachable!() };
        let mut answer: Vec<String> =
            found.rows.iter().map(|row| row[0].to_string()).collect();
        answer.sort();
        println!("{how:<26} {:>4}  {}", found.visited, answer.join(", "));
    }
}

fn main() {
    let dir = std::env::args().nth(1).expect("usage: forall <empty-dir>");
    let store =
        Engine::open(&dir, Options { key_order: KeyOrder::Sorted, ..Options::default() }).unwrap();
    let db = Database::open(&store).unwrap();
    run(&db, "CREATE TABLE computers (maker TEXT, year INTEGER)");
    run(&db, "CREATE TABLE wanted (year INTEGER)");
    for (key, maker, year) in COMPUTERS {
        run(&db, &format!("INSERT INTO computers VALUES ('{key}', '{maker}', {year})"));
    }
    run(&db, "INSERT INTO wanted VALUES ('first', 1977)");
    run(&db, "INSERT INTO wanted VALUES ('last', 1985)");
    println!("wanted = 1977, 1985");
    println!("{:<26} {:>4}  answer", "", "read");
    let division = [
        ("NOT EXISTS, once per row", true, NOT_EXISTS),
        ("NOT EXISTS, planned", false, NOT_EXISTS),
        ("DIVIDE BY", false, DIVIDE),
    ];
    report(&store, &division);
    run(&db, "DELETE FROM wanted WHERE key = 'first'");
    run(&db, "DELETE FROM wanted WHERE key = 'last'");
    println!();
    println!("wanted empty");
    report(&store, &division);
    println!();
    println!("oldest");
    report(&store, &[("NOT EXISTS, once per row", true, OLDEST), ("NOT EXISTS, planned", false, OLDEST)]);
    store.close().unwrap();
}
