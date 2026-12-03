//! Threads creating tables at once, two ways: with the next id taken from
//! the catalog as it was read, and with `CREATE TABLE`, which checks the
//! counter the id came from. Counts the ids given to more than one table.
//!
//! usage: create-race <scratch-dir>

use std::collections::BTreeMap;
use std::path::Path;

use yabiir::{Bitcask, Cond, Engine, Op, Options};
use yabiir_sql::catalog::{self, Database, Outcome};
use yabiir_sql::table::{self, Datum, Domain, Extent, Schema, Statement};

const THREADS: usize = 8;
const TABLES: usize = 250;

/// The catalog's attributes after its key, the table's name.
fn catalog_schema() -> Schema {
    Schema::new(&[("id", Domain::Integer), ("attributes", Domain::Text)])
}

/// A `CREATE TABLE` that takes the next id from the rows it reads: one more
/// than the largest. The batch checks the name, and nothing else.
fn create_from_max(store: &Engine, name: &str) {
    let tables = Extent::table(store, 0);
    let Ok(Statement::Select(all)) = table::parse("SELECT *") else { unreachable!() };
    let plan = table::plan(&all, &catalog_schema(), store.key_order()).unwrap();
    let found = table::execute_in(&plan, &catalog_schema(), tables).unwrap();
    let id = found
        .rows
        .iter()
        .map(|row| match row[1] {
            Datum::Integer(id) => id,
            _ => unreachable!(),
        })
        .max()
        .unwrap()
        + 1;
    let row = [Datum::Text(name.into()), Datum::Integer(id), Datum::Text("a text".into())];
    let (key, value) = table::encode_values(&row, &catalog_schema()).unwrap();
    let batch = vec![
        Op::Check { key: tables.key(&key), cond: Cond::Absent },
        Op::Put { key: tables.key(&key), value },
    ];
    store.write_batch(batch).wait().unwrap();
}

fn create(store: &Engine, name: &str) {
    let db = Database::open(store).unwrap();
    let catalog::Statement::Create(c) =
        catalog::parse(&format!("CREATE TABLE {name} (a TEXT)")).unwrap()
    else {
        unreachable!()
    };
    db.create(&c).unwrap();
}

/// Create every table, then count the ids that more than one table got.
fn race(dir: &Path, create: fn(&Engine, &str)) -> (usize, usize, String) {
    let store = Engine::open(dir, Options::default()).unwrap();
    let db = Database::open(&store).unwrap();
    std::thread::scope(|s| {
        for t in 0..THREADS {
            let store = &store;
            s.spawn(move || {
                for n in 0..TABLES {
                    create(store, &format!("t{t}_{n}"));
                }
            });
        }
    });
    let mut by_id: BTreeMap<i64, Vec<String>> = BTreeMap::new();
    for t in 0..THREADS {
        for n in 0..TABLES {
            let name = format!("t{t}_{n}");
            by_id.entry(db.table(&name).unwrap().id).or_default().push(name);
        }
    }
    let shared: Vec<&Vec<String>> = by_id.values().filter(|names| names.len() > 1).collect();
    let tables = shared.iter().map(|names| names.len()).sum();
    let example = shared.first().map_or(String::new(), |names| {
        let id = by_id.iter().find(|(_, n)| n == names).unwrap().0;
        let (a, b) = (&names[0], &names[1]);
        let run = |text: &str| db.run(&catalog::parse(text).unwrap()).unwrap();
        run(&format!("INSERT INTO {a} VALUES ('row', 'in {a}')"));
        let Outcome::Rows(found) = run(&format!("SELECT * FROM {b}")) else { unreachable!() };
        let rows: Vec<String> = found
            .rows
            .iter()
            .map(|row| row.iter().map(ToString::to_string).collect::<Vec<_>>().join(", "))
            .collect();
        format!(
            "{} are all table {id}\nINSERT INTO {a} VALUES ('row', 'in {a}')\n\
             SELECT * FROM {b} returns: {}",
            names.join(", "),
            rows.join("; ")
        )
    });
    store.close().unwrap();
    (shared.len(), tables, example)
}

fn main() {
    let dir = std::env::args().nth(1).expect("usage: create-race <scratch-dir>");
    println!("{THREADS} threads, {TABLES} tables each");
    println!("                    tables  shared ids  tables on them");
    let mut examples = Vec::new();
    for (label, sub, f) in [
        ("id from the rows", "max", create_from_max as fn(&Engine, &str)),
        ("CREATE TABLE", "create", create),
    ] {
        let (ids, tables, example) = race(&Path::new(&dir).join(sub), f);
        println!("{label:<18} {:>7} {ids:>11} {tables:>15}", THREADS * TABLES);
        if !example.is_empty() {
            examples.push(example);
        }
    }
    for e in examples {
        println!("\n{e}");
    }
}
