# yabiir-tables

Typed tables over one [yabiir](../yabiir) store: order-preserving keys, per-table value codecs, range and prefix
queries with reverse and limit, and atomic writes across tables. Synchronous, like yabiir; async callers wrap calls in
`spawn_blocking`. Not published yet (`publish = false`); depend on it by path.

```rust
use yabiir_tables::{Codec, Compress, Db, Json, Options, Raw, Schema, TableDef, prefix};

// Ids are fixed in code and never change; 0 is reserved.
const ENVELOPES: TableDef<(String, String, u32, u32), Envelope, Json> =
    TableDef::new(1, "envelopes", 1, Codec::new(Compress::Lz4 { min_size: 512 }));
const BODIES: TableDef<(String, String, u32, u32), Vec<u8>, Raw> =
    TableDef::new(2, "bodies", 1, Codec::new(Compress::None));
const SCHEMA: Schema = Schema::new(&[ENVELOPES.info(), BODIES.info()]).retired(&[]);

let db = Db::open(dir, Options { should_sync_on_put: false, ..Default::default() }, &SCHEMA)?;
let envelopes = db.table(&ENVELOPES)?;
envelopes.put(&(account, mailbox, uidvalidity, uid), &envelope)?;
let newest = envelopes.prefix(&prefix!(account, mailbox, uidvalidity)).reverse().limit(20).entries()?;

let mut batch = db.batch();
batch.delete(&ENVELOPES, &key)?.delete(&BODIES, &key)?;
batch.commit()?; // all or nothing
```

## Layout

- **Physical key**: `{table id: u16 BE}{encoded key}`. Each table is one contiguous range of the sorted keyspace.
- **Keys** (`Key`, `KeyPart`): `u8`/`u16`/`u32`/`u64` big-endian, `i64` sign-flipped, `String`/`Vec<u8>` with `00`
  escaped as `00 FF` and terminated by `00 01`, `()`, tuples of up to 5. Byte order is logical order;
  `prefix!(a, b)` selects every `(a, b, ..)`.
- **Values** (`Codec<F>`): a header byte (bit 0: lz4), then the value as JSON (`json` feature), postcard
  (`postcard` feature) or raw bytes. lz4 (`lz4` feature) is used per value, above `min_size`, when it shrinks it.
- **Schema record**: one record at key `00 00` lists every table (id, name, version, format, compression) and the
  retired ids. It needs no serde feature.

## The schema check

`Db::open(dir, opts, &schema)` opens the store with a sorted keydir (yabiir `Options` otherwise pass through) and
compares it with the declared schema. Any difference fails the open with `Error::SchemaMismatch(Vec<Mismatch>)`,
before anything is written:

| Mismatch | Meaning |
|---|---|
| `Changed { stored, declared }` | Same id, different name, version or value format. |
| `Undeclared(table)` | Recorded, but neither declared nor retired. Retire the id to drop the table. |
| `Reused(table)` | A declared id the store has retired. Ids are never reused. |
| `Unrecorded(table)` | A declared table has data the record doesn't describe. |
| `Unknown { id }` | Data under an id nothing names. |
| `Foreign` | Keys too short to hold a table id. |

A change of compression alone is not a mismatch (every value records whether it is compressed); the record is
updated. On a read-write open the data of retired ids is deleted, and the record is written when it changed. A
schema with id 0, a duplicate id or name, or a declared id that is also retired is `Error::InvalidSchema`.

On a mismatch the caller decides. To rebuild: `Db::open_unchecked`, `wipe()`, `write_schema(&schema)`. To migrate:
`Db::open_unchecked`, read the old tables through their old `TableDef`s, write the new ones, then
`write_schema(&schema)`, which also retires the ids of tables no longer declared and deletes their data.

A second read-write open of the same directory fails with `Error::AlreadyLocked`, so a caller can fall back to
working without the store. Read-only opens take no lock.

## Inspecting a store

The `yabiir-tables` binary (crate `yabiir-tables-cli`) opens a store read-only:

```sh
cargo run -p yabiir-tables-cli -- tables /path/to/store
cargo run -p yabiir-tables-cli -- dump /path/to/store envelopes --reverse --limit 5
```

`tables` prints the schema record and each table's key count. `dump` prints each key's bytes (escaped; keys carry no
types) and its value: pretty JSON for JSON tables, text or escaped bytes otherwise (`--keys-only`, `--max-bytes`).
