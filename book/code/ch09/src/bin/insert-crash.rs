//! Copies a table of 20 rows into another, then cuts the log at every byte of
//! the copy and reopens it, counting the rows of the copy that survive each
//! cut: written as one `INSERT … VALUES` per row, and as one
//! `INSERT … SELECT`.
//!
//! usage: insert-crash <empty-dir>

use std::fs;
use std::path::{Path, PathBuf};

use yabiir::{Bitcask, Engine, Options};
use yabiir_sql::catalog::{Database, Outcome, Statement, parse};
use yabiir_sql::table::Insert;

const ROWS: usize = 20;

fn data_file(dir: &Path) -> PathBuf {
    fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().path())
        .find(|p| p.to_string_lossy().ends_with(".bitcask.data"))
        .expect("one data file")
}

fn run(db: &Database, text: &str) -> Outcome {
    db.run(&parse(text).unwrap()).unwrap()
}

fn classics(dir: &Path) -> usize {
    let store = Engine::open(dir, Options::default()).unwrap();
    let db = Database::open(&store).unwrap();
    let Outcome::Rows(found) = run(&db, "SELECT * FROM classics") else { unreachable!() };
    found.rows.len()
}

fn row_at_a_time(db: &Database) {
    let Outcome::Rows(found) = run(db, "SELECT * FROM computers") else { unreachable!() };
    for values in found.rows {
        let insert = Insert { table: "classics".into(), values };
        db.run(&Statement::Insert(insert)).unwrap();
    }
}

fn one_statement(db: &Database) {
    run(db, "INSERT INTO classics SELECT * FROM computers");
}

fn cut_everywhere(dir: &Path, name: &str, copy: fn(&Database)) {
    let source = dir.join(name);
    let before = {
        let store = Engine::open(&source, Options::default()).unwrap();
        let db = Database::open(&store).unwrap();
        run(&db, "CREATE TABLE computers (maker TEXT, year INTEGER)");
        run(&db, "CREATE TABLE classics (maker TEXT, year INTEGER)");
        for i in 0..ROWS {
            run(&db, &format!("INSERT INTO computers VALUES ('m{i:02}', 'maker', {})", 1977 + i));
        }
        store.sync().unwrap();
        let before = fs::metadata(data_file(&source)).unwrap().len() as usize;
        copy(&db);
        before
    };
    let file = data_file(&source);
    let bytes = fs::read(&file).unwrap();
    let (mut none, mut some, mut all) = (0, 0, 0);
    for cut in before..=bytes.len() {
        let target = dir.join(format!("{name}-cut"));
        fs::create_dir_all(&target).unwrap();
        fs::write(target.join(file.file_name().unwrap()), &bytes[..cut]).unwrap();
        match classics(&target) {
            0 => none += 1,
            ROWS => all += 1,
            _ => some += 1,
        }
        fs::remove_dir_all(&target).unwrap();
    }
    let cuts = none + some + all;
    println!("{name:<16} {:>6} {cuts:>5} {none:>5} {some:>5} {all:>5}", bytes.len() - before);
}

fn main() {
    let dir = std::env::args().nth(1).expect("usage: insert-crash <empty-dir>");
    let dir = Path::new(&dir);
    println!("{ROWS} rows copied");
    println!("{:<16} {:>6} {:>5} {:>5} {:>5} {:>5}", "", "bytes", "cuts", "none", "some", "all");
    cut_everywhere(dir, "row at a time", row_at_a_time);
    cut_everywhere(dir, "INSERT … SELECT", one_statement);
}
