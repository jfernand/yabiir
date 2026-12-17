#import "../template/isss.typ": *

= Typed Tables <app-typed-tables>

#status[Draft. The tables are those of `yabiir-tables`, a crate of this repository that isn't
published yet, and every output is a real run of this appendix's program.]

The tables of @ch-tables are described in a catalog inside the store, and a statement finds them by
name when it runs. A program without SQL knows its tables when it's compiled: a mail client has
envelopes and bodies, and nothing at run time creates a third. `yabiir-tables` is a table layer for
that program. Its tables are declared in Rust, each with a key type and a value type, and the store
keeps a record of them only to check, when it opens, that the program and the data agree.

== Declaring a table

A table is a `TableDef`: an id, a name, a version, and a _codec_ that says how its values are
stored. The key and value types are its type parameters:#footnote[The full program is
#repo("book/code/appB/src/main.rs"). Every run in this appendix is from
#repo("book/code/appB/run.sh"), and its output is in #repo("book/code/appB/typed-tables.txt"). The
crate is #repo("crates/yabiir-tables").]

```rust
type MessageKey = (String, String, u32); // (account, mailbox, uid)

const ENVELOPES: TableDef<MessageKey, Envelope, Json> =
    TableDef::new(1, "envelopes", 1, Codec::new(Compress::None));
const BODIES: TableDef<MessageKey, Vec<u8>, Raw> =
    TableDef::new(2, "bodies", 1, Codec::new(Compress::Lz4 { min_size: 256 }));
const SCHEMA: Schema = Schema::new(&[ENVELOPES.info(), BODIES.info()]);
```

The ids are chosen by whoever writes the program, not taken from a counter as `CREATE TABLE` takes
them. No statement creates a table here, so no two can race for an id; the price is that an id, once
used, must never mean another table, and the store enforces that below. Id 0 is reserved, and
`TableDef::new` refuses it when the constant is evaluated, so a program that declares it doesn't
compile.

`Db::open` opens one yabiir store for every table in the schema. A message is two rows, an envelope
and a body, put in one batch:

```rust
let db = Db::open(dir, Default::default(), &SCHEMA)?;
// …
let mut batch = db.batch();
batch.put(&ENVELOPES, &k, &envelope)?.put(&BODIES, &k, &body.into_bytes())?;
batch.commit()?;
```

`Envelope` is a struct with `from` and `subject`, and `put` takes one, not bytes: a value of the
wrong type for the table is a compile error. The program stores four messages for `alice` and one
for an account named `al`:

#output(title: "$ mail DIR fill")[```
4 messages for alice, 1 for al
```]

== Keys

Every key in the store is the table's id, two bytes big-endian, then the key in an order-preserving
encoding. Tables are disjoint ranges of the keyspace, so `Db::open` uses yabiir's sorted keydir
(@ch-sorted) whatever the options say. Here's the key of message 42 of Alice's INBOX:

#output(title: "$ mail DIR key")[```
("alice", "INBOX", 42) in envelopes
00 01 61 6c 69 63 65 00 01 49 4e 42 4f 58 00 01  ..alice..INBOX..
00 00 00 2a                                      ...*
(20 bytes)
```]

Twenty bytes. `00 01` is table 1, `alice` ends in `00 01`, `INBOX` does too, and `00 00 00 2a` is
the uid, 42, as a big-endian `u32`. The key of @ch-sorted for the same message was 23 bytes, with no
table in it. That encoding puts a tag before every part, because a key of `yabiir-sql` can hold an
integer or a text in any position. A table here has one key type, so the decoder knows what comes
next, and the tags go. Integers keep their width: a `u32` is four bytes, and an `i64` eight, with
its sign bit flipped.

Without tags, a string needs a longer end. The escape is FoundationDB's @fdb-tuples, as in
@ch-sorted: a `00` inside a string is written `00 FF`. With a lone `00` at the end, the key
`("a", u32::MAX)` would be `61 00 FF FF FF FF`, and the decoder would read `00 FF` as an escaped zero
inside a longer string. With tags, the byte after a string's end is a tag, never `FF`; here it can be
anything. So a string ends in `00 01`, and after a `00` the decoder sees either `FF`, a zero and more
string, or `01`, the end.#footnote[The test `a_string_followed_by_ff_is_not_read_as_an_escape` in
#repo("crates/yabiir-tables/src/key.rs") is that key.] The order holds: a string that ends sorts
before every longer one with the same start, because `00 01` is below `00 FF` and below any other
byte that could follow.

A _prefix_ is the encoding of a key's first parts, and `prefix!("alice")` selects every key that
starts with them. A complete part ends in `00 01`, so the prefix `alice 00 01` is not a prefix of
`al 00 01`, and the scan doesn't return Al's message:

#output(title: "$ mail DIR all")[```
alice INBOX  41  bob    lunch?
alice INBOX  42  carol  the report
alice INBOX 100  dave   re: the report
alice Sent    7  alice  hello
```]

The scan runs from the table id and the prefix to that prefix's _successor_, the same bytes with the
last one incremented: the final `01` becomes `02`, which is above every key that extends it. Walked backwards with
a limit, it's the query @ch-sorted described for a mail client, the newest messages of a mailbox:

```rust
let newest = db
    .table(&ENVELOPES)?
    .prefix(&prefix!("alice", "INBOX"))
    .reverse()
    .limit(2)
    .entries()?;
```

#output(title: "$ mail DIR newest")[```
alice INBOX 100  dave   re: the report
alice INBOX  42  carol  the report
```]

`entries` is one `scan_page` of yabiir, so the store reads two rows. The keys come back decoded, as
`(String, String, u32)`.

== Values

A stored value is one header byte, then the value in the table's _format_. Bit 0 of the header says
whether the rest is lz4-compressed. The other seven bits are reserved, and a value with one of them
set fails to decode, so a later version that uses one can't be misread by this one. The formats are
JSON, postcard and raw bytes. The envelope table is JSON:

#output(title: "$ mail DIR values")[```
("alice", "INBOX", 42) in envelopes
00 7b 22 66 72 6f 6d 22 3a 22 63 61 72 6f 6c 22  .{"from":"carol"
2c 22 73 75 62 6a 65 63 74 22 3a 22 74 68 65 20  ,"subject":"the.
72 65 70 6f 72 74 22 7d                          report"}
(40 bytes)
```]

The header is `00`, and the 39 bytes after it are the JSON. JSON names every field, so a dump is
readable, and a field added later can be read from old values with a default. Postcard is a compact
binary format with no field names: smaller, and a struct whose fields change needs a new table
version. Raw stores a `Vec<u8>` as it is.

The bodies table asks for lz4 on values of 256 bytes or more. Message 42’s body is 232 bytes, and
message 100’s is 566:

#output(title: "$ mail DIR values")[```
("alice", "INBOX", 42) in bodies
00 74 68 65 20 72 65 70 6f 72 74 0a 0a 41 6c 6c  .the.report..All
20 77 6f 72 6b 20 61 6e 64 20 6e 6f 20 70 6c 61  .work.and.no.pla
79 2e 20 41 6c 6c 20 77 6f 72 6b 20 61 6e 64 20  y..All.work.and.
(48 bytes)
(first 48 of 233 bytes)
("alice", "INBOX", 100) in bodies
01 36 02 00 00 ff 17 72 65 3a 20 74 68 65 20 72  .6.....re:.the.r
65 70 6f 72 74 0a 0a 41 6c 6c 20 77 6f 72 6b 20  eport..All.work.
61 6e 64 20 6e 6f 20 70 6c 61 79 2e 20 16 00 ff  and.no.play.....
(48 bytes)
(first 48 of 56 bytes)
```]

The first is under the threshold and stored as it is, behind a `00`. The second has the header `01`,
then its length before compression, `36 02 00 00`, 566 as a little-endian `u32`, then the lz4 block.
Five hundred and sixty-six bytes of a repeated sentence take 51. A value that lz4 doesn't shrink is
stored uncompressed, one byte longer than its payload. Each value records its own choice, so the
threshold can change, or lz4 be turned off, without rewriting a row.

Decoding never panics. A header with reserved bits, a cut-short block, a length that doesn't match
the block, or JSON that doesn't parse is an error. So is a length larger than the block could hold:
lz4 can't shrink data by more than about 255 to 1, and the decoder refuses a larger claim before it
allocates the buffer.

== Atomic writes across tables

A `Batch` holds puts, deletes and checks on any tables of one `Db`, and `commit` writes them as one
yabiir write batch (@sec-batches). Deleting a message deletes both its rows:

```rust
let mut batch = db.batch();
batch.delete(&ENVELOPES, &k)?.delete(&BODIES, &k)?;
batch.commit()?;
```

#output(title: "$ mail DIR delete")[```
deleted ("alice", "INBOX", 41) from envelopes and bodies
```]

After a crash, both deletes took effect or neither did, and no reader sees one without the other. A
check that fails, such as `Cond::Absent` on a key that's there, fails the whole batch, as it does in
yabiir.

== The schema record

Table 0 has one row, with the empty key `()`, so its physical key is `00 00`. It records every table
the store was written with:

#output(title: "$ mail DIR record")[```
00 00 00 00 01 00 00 00 02 00 01 65 6e 76 65 6c  ...........envel
6f 70 65 73 00 01 00 00 00 01 00 00 00 00 00 00  opes............
00 00 00 00 00 02 62 6f 64 69 65 73 00 01 00 00  ......bodies....
00 01 02 01 00 00 00 00 00 00 01 00 00 00 00 00  ................
(64 bytes)
```]

The first `00` is the value header. `00 00 00 01` is the record's layout, 1, and `00 00 00 02` says
it lists two tables. The first is id `00 01`, the name `envelopes` ending in `00 01`, version
`00 00 00 01`, format `00`, JSON, compression `00`, none, and eight bytes of zero, the threshold. The second
is id `00 02`, `bodies`, version 1, format `02`, raw, compression `01`, lz4, and the threshold
`00 00 00 00 00 00 01 00`, 256. The last four bytes count the _retired_ ids, none. Every field is in
the key encoding, so the record needs no JSON or postcard to be read.

`Db::open` reads the record, finds which ids have data, and compares both with the schema it was
given. Finding the ids takes one key per table, not a scan of the store: it reads the first key at or
after the start of the keyspace, takes its id, and seeks to the successor of that id, until there are
no keys left. Any difference fails the open before anything is written. A program that bumps
`ENVELOPES` to version 2, and one that no longer declares `BODIES`, both fail:

#output(title: "$ mail DIR open-v2")[```
error: the store's tables don't match the declared ones: table envelopes (id 1) is stored as envelopes v1 Json and declared as envelopes v2 Json
```]

#output(title: "$ mail DIR open-without-bodies")[```
error: the store's tables don't match the declared ones: table bodies (id 2) is stored but not declared
```]

The error lists every mismatch it found. There are six kinds:

#table(
  columns: (auto, 1fr),
  [Mismatch], [Meaning],
  [`Changed`], [Same id, another name, version or format.],
  [`Undeclared`], [Recorded, and neither declared nor retired.],
  [`Reused`], [A declared id that the store has retired.],
  [`Unrecorded`], [A declared table has data that the record doesn't describe.],
  [`Unknown`], [Data under an id that nothing names.],
  [`Foreign`], [Keys too short to hold a table id.],
)

A change of compression alone is not a mismatch, because each value says whether it's compressed;
the record is updated. The check is as good as the versions. Rename a field of `Envelope` without
bumping the version, and the store opens, and reading an old envelope fails, or fills the new field
with its default if it has one. The version is the program's statement that old values can't be
read as the new type.

On a mismatch the program decides what to do. A cache rebuilds: `Db::open_unchecked`, `wipe`, and
`write_schema`. A store that holds the only copy of its data migrates: `Db::open_unchecked`, read the
old table through its old `TableDef`, write the new one, then `write_schema`.

=== Retiring a table

A table is dropped by retiring its id, in the schema:

```rust
const BODIES_RETIRED: Schema = Schema::new(&[ENVELOPES.info()]).retired(&[2]);
```

#output(title: "$ yabiir-tables tables DIR")[```
   id  name                 version  format   compression         keys
    1  envelopes                  1  json     none                   4
    2  bodies                     1  raw      lz4 >= 256             3
```]

#output(title: "$ mail DIR open-retired")[```
opened; tables: envelopes; retired: 2
```]

#output(title: "$ yabiir-tables tables DIR")[```
   id  name                 version  format   compression         keys
    1  envelopes                  1  json     none                   4
retired: 2
```]

The open deleted the three bodies, then wrote a record without the table and with id 2 retired. The
deletes come first: a crash between them leaves the old record, and the next open deletes what's
left and writes it. A later program that declares another table on id 2 fails to open:

#output(title: "$ mail DIR open-notes")[```
error: the store's tables don't match the declared ones: table notes uses id 2, which the store has retired
```]

That's the rule @ch-tables keeps with its counter, kept here by a list: rows left under a dropped
table's id are never read as another table's.

== One writer

A read-write open takes yabiir's lock on the directory, and a second one fails:

#output(title: "$ mail DIR open-twice")[```
error: the store is already open for writing elsewhere
```]

It's a distinct error, `Error::AlreadyLocked`, so a program that finds its store taken, a second copy
of the mail client, say, can run without it. A read-only open takes no lock. The `yabiir-tables`
inspector opens a store that way, beside the program that owns it:

#output(title: "$ yabiir-tables dump DIR envelopes --limit 2")[```
al\x00\x01INBOX\x00\x01\x00\x00\x00\x01
    {
      "from": "eve",
      "subject": "hi al"
    }
alice\x00\x01INBOX\x00\x01\x00\x00\x00*
    {
      "from": "carol",
      "subject": "the report"
    }
```]

The record names each table's format, so the inspector prints JSON values as JSON. It can't type the
keys: their types are in the program, not in the store, so it prints their bytes, escaped. `al`
sorts before `alice`, because its `00` is below `i`.

#takeaways(
  [Tables declared in code have ids fixed by the program, so no statement races for one, and an id
   is never used again for another table.],
  [Without type tags, a key is shorter; a string ends in `00 01`, so that the byte after it can be
   anything.],
  [A value is a header byte and its format's bytes, lz4-compressed per value when that pays.],
  [The schema record lets `Db::open` refuse a program whose tables differ from the store's, before
   it writes anything.],
  [A change the version doesn't record isn't caught: the version is the program's claim about its
   types.],
)
// chapter-status:begin
// stage: research-done
// revision: 1
// body: 24fd29990f50
// activity: 2026-12-16 | r1 | stage | yabiir | note | new: yabiir-tables appendix; not reviewed by the author
// chapter-status:end
