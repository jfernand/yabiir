//! `yabiir-tables`: look inside a yabiir-tables store.
//!
//! ```text
//! yabiir-tables tables <dir>                 the schema record, and keys per table
//! yabiir-tables dump <dir> <table> [options] a table's keys and values
//! ```
//!
//! The store is opened read-only: no lock is taken, so it can be run beside
//! the program that owns the store, and nothing is written.
//!
//! Keys carry no types, so `dump` prints a key's bytes after the table id,
//! escaped: printable ASCII as is, anything else as `\xNN` (a string
//! component ends in `\x00\x01`; integers are fixed-width big-endian).
//! Values are decompressed, then printed as pretty JSON for a JSON table,
//! as text for a raw table that holds UTF-8, and escaped otherwise.

use std::io::{self, Write};
use std::ops::Bound;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use clap::{Parser, Subcommand};
use yabiir_tables::key::successor;
use yabiir_tables::yabiir::Direction;
use yabiir_tables::{Compress, Db, Options, Serde, StoredSchema, payload};

/// Point it at a store's directory.
#[derive(Parser)]
#[command(
    name = "yabiir-tables",
    about = "Inspect the tables of a yabiir-tables store (read-only)"
)]
struct Args {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Print the schema record: every table, its version, format and number
    /// of keys, and the retired ids.
    Tables { dir: PathBuf },
    /// Print a table's keys and values, in key order.
    Dump {
        dir: PathBuf,
        /// The table's name, or its numeric id.
        table: String,
        /// Print at most this many entries.
        #[arg(long)]
        limit: Option<usize>,
        /// In descending key order.
        #[arg(long)]
        reverse: bool,
        /// Print only the keys.
        #[arg(long)]
        keys_only: bool,
        /// Cut values longer than this many bytes (0: never).
        #[arg(long, default_value_t = 2048)]
        max_bytes: usize,
    },
}

fn main() -> ExitCode {
    let args = Args::parse();
    let mut out = io::stdout().lock();
    let result = match args.command {
        Command::Tables { dir } => tables(&dir, &mut out),
        Command::Dump {
            dir,
            table,
            limit,
            reverse,
            keys_only,
            max_bytes,
        } => dump(
            &dir,
            &table,
            &DumpOptions {
                limit: limit.unwrap_or(usize::MAX),
                reverse,
                keys_only,
                max_bytes,
            },
            &mut out,
        ),
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("error: {err}");
            ExitCode::FAILURE
        }
    }
}

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

fn open(dir: &Path) -> Result<Db> {
    if !dir.is_dir() {
        return Err(format!("{} is not a directory", dir.display()).into());
    }
    Ok(Db::open_unchecked(dir, Options::default().read_only())?)
}

/// The physical key range of table `id`.
fn id_range(id: u16) -> (Bound<Vec<u8>>, Bound<Vec<u8>>) {
    let start = id
        .to_be_bytes()
        .to_vec();
    let end = match successor(&start) {
        Some(end) => Bound::Excluded(end),
        None => Bound::Unbounded,
    };
    (Bound::Included(start), end)
}

fn count(db: &Db, id: u16) -> usize {
    let (start, end) = id_range(id);
    db.engine()
        .count(
            start
                .as_ref()
                .map(Vec::as_slice),
            end.as_ref()
                .map(Vec::as_slice),
        )
}

fn compression(c: Compress) -> String {
    match c {
        Compress::None => "none".into(),
        Compress::Lz4 { min_size } => format!("lz4 >= {min_size}"),
    }
}

fn format_name(s: Serde) -> &'static str {
    match s {
        Serde::Json => "json",
        Serde::Postcard => "postcard",
        Serde::Raw => "raw",
    }
}

fn tables(dir: &Path, out: &mut impl Write) -> Result<()> {
    let db = open(dir)?;
    let Some(schema) = db.stored_schema()? else {
        writeln!(out, "no schema record")?;
        return Ok(());
    };
    writeln!(
        out,
        "{:>5}  {:<20} {:>7}  {:<8} {:<14} {:>9}",
        "id", "name", "version", "format", "compression", "keys"
    )?;
    for t in &schema.tables {
        writeln!(
            out,
            "{:>5}  {:<20} {:>7}  {:<8} {:<14} {:>9}",
            t.id,
            t.name,
            t.version,
            format_name(
                t.codec
                    .serde
            ),
            compression(
                t.codec
                    .compress
            ),
            count(&db, t.id)
        )?;
    }
    if !schema
        .retired
        .is_empty()
    {
        let ids: Vec<_> = schema
            .retired
            .iter()
            .map(|id| {
                let n = count(&db, *id);
                if n == 0 {
                    id.to_string()
                } else {
                    format!("{id} ({n} keys left)")
                }
            })
            .collect();
        writeln!(out, "retired: {}", ids.join(", "))?;
    }
    Ok(())
}

struct DumpOptions {
    limit: usize,
    reverse: bool,
    keys_only: bool,
    max_bytes: usize,
}

/// The table `name` (a name or an id) and its format, if recorded.
fn find_table(schema: Option<&StoredSchema>, name: &str) -> Result<(u16, Option<Serde>)> {
    let by_name = schema.and_then(|s| s.table_named(name));
    if let Some(t) = by_name {
        return Ok((
            t.id,
            Some(
                t.codec
                    .serde,
            ),
        ));
    }
    let id: u16 = name
        .parse()
        .map_err(|_| format!("no table is named {name}"))?;
    let serde = schema
        .and_then(|s| s.table(id))
        .map(|t| {
            t.codec
                .serde
        });
    Ok((id, serde))
}

fn dump(dir: &Path, table: &str, opts: &DumpOptions, out: &mut impl Write) -> Result<()> {
    const PAGE: usize = 256;
    let db = open(dir)?;
    let schema = db.stored_schema()?;
    let (id, serde) = find_table(schema.as_ref(), table)?;
    let (mut start, mut end) = id_range(id);
    let direction = if opts.reverse {
        Direction::Reverse
    } else {
        Direction::Forward
    };
    let mut left = opts.limit;
    while left > 0 {
        let want = left.min(PAGE);
        let page = db
            .engine()
            .scan_page(
                start
                    .as_ref()
                    .map(Vec::as_slice),
                end.as_ref()
                    .map(Vec::as_slice),
                direction,
                want,
            )?;
        for (key, found) in &page {
            writeln!(out, "{}", key[2..].escape_ascii())?;
            if !opts.keys_only {
                write_value(out, serde, &found.value, opts.max_bytes)?;
            }
        }
        left -= page.len();
        let Some((last, _)) = page.last() else {
            break;
        };
        let past = Bound::Excluded(last.clone());
        match direction {
            Direction::Forward => start = past,
            Direction::Reverse => end = past,
        }
        if page.len() < want {
            break;
        }
    }
    Ok(())
}

fn write_value(
    out: &mut impl Write,
    serde: Option<Serde>,
    stored: &[u8],
    max_bytes: usize,
) -> Result<()> {
    let payload = match payload(stored) {
        Ok(payload) => payload,
        Err(e) => {
            writeln!(out, "    <{e}>")?;
            return Ok(());
        }
    };
    let cut = |bytes: &[u8]| -> (usize, bool) {
        if max_bytes == 0 || bytes.len() <= max_bytes {
            (bytes.len(), false)
        } else {
            (max_bytes, true)
        }
    };
    let text = match (serde, std::str::from_utf8(&payload)) {
        (Some(Serde::Json), Ok(text)) => match serde_json::from_str::<serde_json::Value>(text) {
            Ok(value) => serde_json::to_string_pretty(&value)?,
            Err(_) => text.to_string(),
        },
        (Some(Serde::Raw), Ok(text)) => {
            let (n, cut) = cut(text.as_bytes());
            let n = (0..=n)
                .rev()
                .find(|&i| text.is_char_boundary(i))
                .unwrap_or(0);
            let more = if cut {
                format!("... ({} bytes)", payload.len())
            } else {
                String::new()
            };
            format!("{}{more}", &text[..n])
        }
        _ => {
            let (n, cut) = cut(&payload);
            let more = if cut {
                format!("... ({} bytes)", payload.len())
            } else {
                String::new()
            };
            format!("{}{more}", payload[..n].escape_ascii())
        }
    };
    for line in text.lines() {
        writeln!(out, "    {line}")?;
    }
    if text.is_empty() {
        writeln!(out, "    (empty)")?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use yabiir_tables::{Codec, Json, Raw, Schema, TableDef};
    use yabiir_testutil::TempDir;

    const NOTES: TableDef<(String, u32), String, Json> =
        TableDef::new(1, "notes", 3, Codec::new(Compress::Lz4 { min_size: 16 }));
    const BLOBS: TableDef<u32, Vec<u8>, Raw> =
        TableDef::new(0x100, "blobs", 1, Codec::new(Compress::None));

    fn store() -> TempDir {
        let dir = TempDir::new();
        let db = Db::open(
            &dir,
            Options::default(),
            &Schema::new(&[NOTES.info(), BLOBS.info()]).retired(&[7]),
        )
        .unwrap();
        let notes = db
            .table(&NOTES)
            .unwrap();
        notes
            .put(&("a".into(), 1), &"x".repeat(100))
            .unwrap();
        notes
            .put(&("b".into(), 2), &"short".into())
            .unwrap();
        let blobs = db
            .table(&BLOBS)
            .unwrap();
        blobs
            .put(&1, &b"text body".to_vec())
            .unwrap();
        blobs
            .put(&2, &vec![0, 1, 0xff])
            .unwrap();
        dir
    }

    fn run(f: impl FnOnce(&mut Vec<u8>) -> Result<()>) -> String {
        let mut out = Vec::new();
        f(&mut out).unwrap();
        String::from_utf8(out).unwrap()
    }

    #[test]
    fn tables_lists_the_schema_record_and_counts() {
        let dir = store();
        let text = run(|out| tables(&dir, out));
        assert!(text.contains("notes"), "{text}");
        assert!(text.contains("lz4 >= 16"), "{text}");
        let blobs = text
            .lines()
            .find(|l| l.contains("blobs"))
            .unwrap();
        assert!(
            blobs.contains("raw")
                && blobs
                    .trim_end()
                    .ends_with('2'),
            "{blobs}"
        );
        assert!(text.contains("retired: 7"), "{text}");
    }

    #[test]
    fn dump_decodes_values_by_format() {
        let dir = store();
        let opts = DumpOptions {
            limit: usize::MAX,
            reverse: false,
            keys_only: false,
            max_bytes: 2048,
        };
        let text = run(|out| dump(&dir, "notes", &opts, out));
        assert_eq!(
            text,
            format!(
                "a\\x00\\x01\\x00\\x00\\x00\\x01\n    \"{}\"\nb\\x00\\x01\\x00\\x00\\x00\\x02\n    \"short\"\n",
                "x".repeat(100)
            )
        );
        let text = run(|out| dump(&dir, "256", &opts, out));
        assert_eq!(
            text,
            "\\x00\\x00\\x00\\x01\n    text body\n\\x00\\x00\\x00\\x02\n    \\x00\\x01\\xff\n"
        );
        let opts = DumpOptions {
            limit: 1,
            reverse: true,
            keys_only: true,
            ..opts
        };
        let text = run(|out| dump(&dir, "blobs", &opts, out));
        assert_eq!(text, "\\x00\\x00\\x00\\x02\n");
        assert!(dump(&dir, "nope", &opts, &mut Vec::new()).is_err());
    }

    #[test]
    fn a_missing_directory_is_an_error_not_a_new_store() {
        let dir = TempDir::new();
        let missing = dir.join("missing");
        assert!(tables(&missing, &mut Vec::new()).is_err());
        assert!(!missing.exists());
    }
}
