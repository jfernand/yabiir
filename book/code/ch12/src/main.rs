//! One SQL statement against a yabiir store that holds tables, with foreign
//! keys.
//!
//! usage: sql <store-dir> <statement> [--sorted] [--join=product|lookup|merge|hash]

use yabiir::{Bitcask, Engine, KeyOrder, Options};
use yabiir_sql::catalog::{self, Database, JoinMethod, Outcome, Statement};
use yabiir_sql::table::Rows;

fn main() {
    let usage = "usage: sql <store-dir> <statement> [--sorted] [--join=product|lookup|merge|hash]";
    let args: Vec<String> = std::env::args().skip(1).collect();
    let (dir, text) = match args.as_slice() {
        [dir, text, ..] => (dir, text),
        _ => panic!("{usage}"),
    };
    let mut key_order = KeyOrder::Hashed;
    let mut join = None;
    for flag in &args[2..] {
        match flag.as_str() {
            "--sorted" => key_order = KeyOrder::Sorted,
            "--join=product" => join = Some(JoinMethod::Product),
            "--join=lookup" => join = Some(JoinMethod::Lookup),
            "--join=merge" => join = Some(JoinMethod::Merge),
            "--join=hash" => join = Some(JoinMethod::Hash),
            _ => panic!("{usage}"),
        }
    }
    let statement = match catalog::parse(text) {
        Ok(statement) => statement,
        Err(e) => {
            println!("syntax error {e}");
            println!("  {text}");
            println!("  {}^", " ".repeat(e.at));
            return;
        }
    };
    let store = Engine::open(dir, Options { key_order, ..Options::default() })
        .expect("open the store");
    let mut db = Database::open(&store).expect("open the catalog");
    if let Some(method) = join {
        db = db.with_join(method);
    }
    let plan = match &statement {
        Statement::Query(query) => Some(db.plan(query)),
        Statement::InsertSelect(insert) => Some(db.plan_insert(insert).map(|(_, plan)| plan)),
        _ => None,
    };
    if let Some(plan) = plan {
        match plan {
            Ok(plan) => {
                println!("plan:");
                for line in plan.to_string().lines() {
                    println!("  {line}");
                }
            }
            Err(e) => {
                println!("error: {e}");
                return;
            }
        }
    }
    match db.run(&statement) {
        Ok(Outcome::Created(t)) => println!("created table {} (id {})", t.name, t.id),
        Ok(Outcome::Inserted(n)) => println!("inserted {n} {}", rows_word(n)),
        Ok(Outcome::Deleted(d)) if d.cascaded > 0 => println!(
            "deleted {} {}, and {} more by cascade",
            d.rows,
            rows_word(d.rows),
            d.cascaded
        ),
        Ok(Outcome::Deleted(d)) => println!("deleted {} {}", d.rows, rows_word(d.rows)),
        Ok(Outcome::Updated(u)) => println!("updated {} {}", u.rows, rows_word(u.rows)),
        Ok(Outcome::Indexed { table, attribute, rows }) => {
            println!("indexed {table}.{attribute}: {rows} {}", rows_word(rows))
        }
        Ok(Outcome::IndexDropped { table, attribute, entries }) => {
            println!("dropped the index on {table}.{attribute}: {entries} {}", if entries == 1 { "entry" } else { "entries" })
        }
        Ok(Outcome::Altered { table, rewritten }) => match rewritten {
            None => println!("altered {table}"),
            Some(n) => println!("altered {table}, and wrote {n} {} again", rows_word(n)),
        },
        Ok(Outcome::Dropped { table, rows }) => {
            println!("dropped table {table} and its {rows} {}", rows_word(rows))
        }
        Ok(Outcome::Rows(rows)) => print_rows(&rows),
        Err(e) => println!("error: {e}"),
    }
    store.close().expect("close the store");
}

fn rows_word(n: usize) -> &'static str {
    if n == 1 { "row" } else { "rows" }
}

fn print_rows(rows: &Rows) {
    let cells: Vec<Vec<String>> = rows
        .rows
        .iter()
        .map(|row| row.iter().map(ToString::to_string).collect())
        .collect();
    let widths: Vec<usize> = (0..rows.columns.len())
        .map(|i| {
            cells
                .iter()
                .map(|row| row[i].len())
                .chain([rows.columns[i].len()])
                .max()
                .unwrap_or(0)
        })
        .collect();
    let line = |row: &[String]| {
        let padded: Vec<String> =
            row.iter().zip(&widths).map(|(c, w)| format!(" {c:<w$} ")).collect();
        println!("{}", padded.join("|").trim_end());
    };
    line(&rows.columns);
    println!(
        "{}",
        widths.iter().map(|w| "-".repeat(w + 2)).collect::<Vec<_>>().join("+")
    );
    for row in &cells {
        line(row);
    }
    println!("({} {})", cells.len(), rows_word(cells.len()));
    println!("rows visited: {}", rows.visited);
}
