#import "../template/isss.typ": *

= Tables and the Catalog <ch-tables>

#status[Draft. Tables, the catalog and the set operators are in `yabiir-sql`'s `catalog` module, and
every output is a real run of this chapter's programs.]

#epigraph(source: [E. F. Codd, 1972 @codd1972])[Union, intersection, difference are defined in the
usual way, except that they are applicable only to pairs of union-compatible normal relations.]

Every store so far has held one table, and its schema was compiled into the program that read it: the
`sql` of @ch-update calls `computers()` and gets `maker` and `year`. A program compiled with another
schema reads the same bytes as other attributes, or fails to decode them.

Union, intersection and difference take two relations, so they need a store with two tables in it.
Each table needs a name that a statement can use, and the store needs to record each table's
attributes, so that no program has to bring them. This chapter adds both, and then the three set
operators.

== Tables

A table's rows go under the composite keys of @ch-sorted: the row with key `k` in table `t` is
stored at `(t, k)`. The table id is an integer, encoded with its sign bit flipped and big-endian, so
every key of a table starts with the same nine bytes, and in a sorted store a table is one range of
keys. Two tables can hold the same key, because `(1, 'c64')` and `(2, 'c64')` are different keys:

#output(title: "$ sql DIR \"SELECT key, year FROM computers WHERE key = 'c64'\"", size: 6.8pt)[```
plan:
  From computers (table 1)
    Project key, year
      Get 'c64' (get: one lookup)
 key | year
-----+------
 c64 | 1982
(1 row)
```]

#output(title: "$ sql DIR \"SELECT key, year FROM consoles WHERE key = 'c64'\"", size: 6.8pt)[```
plan:
  From consoles (table 2)
    Project key, year
      Get 'c64' (get: one lookup)
 key | year
-----+------
 c64 | 1990
(1 row)
```]

The second one is the Commodore 64 Games System, a C64 without a keyboard, sold in 1990. Every
statement now names its table, and `SELECT` names it after `FROM`.#footnote[The program is
#repo("book/code/ch07/src/main.rs"). Every run in this chapter is from #repo("book/code/ch07/run.sh"),
and its output is in #repo("book/code/ch07/tables.txt"). The code is in
#repo("crates/yabiir-sql/src/catalog.rs").] The plans are those of the earlier chapters, under a
`From` that says which table they read.

A hashed store keeps no order, so reading one table means folding over all of them:

#output(title: "$ sql DIR \"SELECT * FROM consoles\"", size: 6.8pt)[```
plan:
  From consoles (table 2)
    FullScan (fold: every row of every table)
 key           | maker     | year
---------------+-----------+------
 nes           | nintendo  | 1983
 master-system | sega      | 1985
 atari-2600    | atari     | 1977
 c64           | commodore | 1990
(4 rows)
rows visited: 14
```]

Four rows, fourteen records read: the store also holds six computers, three rows of the catalog and
one counter. In a sorted store the same plan is a scan of the table's range, and it visits four.

== CREATE TABLE

`CREATE TABLE` names a table and lists its attributes, each with its domain:

```sql
CREATE TABLE computers (maker TEXT, year INTEGER)
```

#syntax(rr-seq(rr-kw("CREATE", new: true), rr-kw("TABLE", new: true), rr-ph("table", new: true),
  rr-kw("(", new: true),
  rr-loop(rr-seq(rr-ph("field", new: true),
    rr-choice(rr-kw("TEXT", new: true), rr-kw("INTEGER", new: true))), rr-kw(",", new: true)),
  rr-kw(")", new: true)))

The key isn't listed. Every table has `key` as its first attribute, in the domain of text, as the
store of @ch-attributes did. `CREATE TABLE` writes one record:

#output(title: "$ dump-tail DIR 124")[```
f4 e7 8b 2e 64 00 00 00 02 00 00 00 00 00 00 00  ....d...........
ec 0a 10 6b 02 00 00 00 14 00 00 00 26 00 00 00  ...k........&...
01 80 00 00 00 00 00 00 00 02 63 6f 6d 70 75 74  ..........comput
65 72 73 00 01 01 00 00 00 00 00 00 00 02 18 00  ers.............
00 00 6d 61 6b 65 72 20 74 65 78 74 2c 20 79 65  ..maker.text,.ye
61 72 20 69 6e 74 65 67 65 72 12 00 00 00 08 00  ar.integer......
00 00 01 7f ff ff ff ff ff ff ff 02 6e 65 78 74  ............next
5f 69 64 00 02 00 00 00 00 00 00 00              _id.........
(124 bytes)
```]

The header is the one of @ch-delete: `64 00 00 00` is the body, 100 bytes, the sequence number is 2,
and `02 00 00 00` says the record holds two operations. The first is a put with a 20-byte key and a
38-byte value. Its key is `01 80 00 00 00 00 00 00 00`, the integer 0, then `02`, `computers` and the
terminating `00`: the row `computers` of table 0. Its value is a row in the encoding of
@ch-attributes. `01` and eight bytes are the integer 1, the new table's id. `02`, the length `18 00
00 00` and 24 bytes are the text `maker text, year integer`.

The second put has an 18-byte key. `01 7f ff ff ff ff ff ff ff` is the integer -1, and with `next_id`
after it the key belongs to no table. Its eight-byte value is 2, the id the next `CREATE TABLE`
gets.

The batch had two more operations, both checks, and neither is in the record. The writer evaluates
checks before it appends, so the log only holds what was written.

=== Taking an id

Ids come from a counter instead of from the catalog's rows, because of what happens when two
`CREATE TABLE`s run at once. The obvious way takes one more than the largest id in the catalog, and
writes the new row with a check that the name is free:#footnote[The full program is
#repo("book/code/ch07/src/bin/create-race.rs").]

```rust
let found = table::execute_in(&plan, &catalog_schema(), tables)?;
let id = found.rows.iter().map(|row| id_of(row)).max().unwrap() + 1;
let (key, value) = table::encode_values(&row(name, id), &catalog_schema())?;
store.write_batch(vec![
    Op::Check { key: tables.key(&key), cond: Cond::Absent },
    Op::Put { key: tables.key(&key), value },
]).wait()?;
```

Two threads that read the catalog before either writes compute the same id, and both batches pass,
because the names differ. Eight threads each create 250 tables, both ways:

#output(title: "$ create-race DIR")[```
8 threads, 250 tables each
                    tables  shared ids  tables on them
id from the rows      2000         290            1950
CREATE TABLE          2000           0               0

t0_0, t1_0, t2_0, t3_0 are all table 1
INSERT INTO t0_0 VALUES ('row', 'in t0_0')
SELECT * FROM t1_0 returns: row, in t0_0
```]

1,950 of the 2,000 tables share their id with at least one other table. Each statement succeeded and
none reported a conflict. Tables with the same id have the same rows, so a row inserted into one is
in the others.

`CREATE TABLE` reads the counter with its version, and its batch checks two things: the name is
absent, and the counter still has that version.

```rust
let batch = vec![
    Op::Check { key: self.catalog_key(&create.table), cond: Cond::Absent },
    Op::Check { key: counter.clone(), cond: Cond::Version(current.version) },
    self.catalog_row(&table)?,
    Op::Put { key: counter.clone(), value: (id + 1).to_le_bytes().to_vec() },
];
```

A failed first check means the name is taken, and the statement fails. A failed second check means
another table took the id, and the statement reads the counter again and retries with the backoff of
@ch-update. Every write of a new table goes through the counter, so two of them can't both use the
same version of it.

== The catalog

The table that records the others is the _catalog_. In yabiir it's table 0, named `tables`, and it is
a table like the others: its rows have a key, the table's name, and the attributes `id` and
`attributes`. It has a row for itself:

#output(title: "$ sql DIR \"SELECT * FROM tables\"", size: 6.8pt)[```
plan:
  From tables (table 0)
    FullScan (fold: every row of every table)
 key       | id | attributes
-----------+----+-----------------------------
 computers | 1  | maker text, year integer
 tables    | 0  | id integer, attributes text
 consoles  | 2  | maker text, year integer
(3 rows)
rows visited: 4
```]

Opening an empty store writes that row and the counter, in one batch. That write is sequence number 1,
which is why the `CREATE TABLE` above is 2. The row has to be written by the program, since the
catalog's schema can't be read from the catalog before the catalog exists.

Codd listed this as the fourth of his twelve rules for a relational database @codd1985: the
description of the database is stored at the logical level like ordinary data, so users query it
with the same language they use for the data. It's what `SELECT * FROM tables` does. The `FROM` of a
statement is resolved through it, with one `get`, and every row is decoded with the attributes the
catalog recorded, so a program can no longer bring the wrong ones.

The catalog refuses what would make it wrong:

#output(title: "$ sql DIR \"…\"", size: 6.8pt)[```
CREATE TABLE computers (name TEXT)
error: table computers already exists

CREATE TABLE games (title TEXT, title INTEGER)
error: there is already an attribute title

INSERT INTO tables VALUES ('games', 3, 'title text')
error: tables is written only by CREATE, ALTER and DROP statements

SELECT * FROM games
error: no table named games
```]

An `INSERT` into the catalog would describe a table without giving it an id from the counter, and an
`UPDATE` could change the attributes of a table whose rows are already written in the old ones. So
`tables` can be read by any statement and written only by `CREATE TABLE`, by `DROP TABLE` and
`ALTER TABLE`, below, and by the `CREATE INDEX` and `DROP INDEX` of @ch-secondary.

The `attributes` field is a list, stored as text, and a relation in first normal form wouldn't hold
one. The relational way is a second catalog table with one row per attribute, whose key is the pair
(table, position). Every table in this book has a single text key, so the list stays a string, parsed
with the same grammar as `CREATE TABLE` whenever a table is looked up. SQLite does the same: its
catalog, `sqlite_schema`, keeps the text of each `CREATE` statement and parses it again when the
database is opened @sqlite-schema.

=== Dropping a table

`DROP TABLE` takes the table's row out of the catalog, and then its rows:

#output(title: "$ sql DIR \"…\"", size: 6.8pt)[```
CREATE TABLE notes (text TEXT)
created table notes (id 3)

INSERT INTO notes VALUES ('n1', 'drop me')
inserted 1 row

DROP TABLE notes
dropped table notes and its 1 row

SELECT * FROM notes
error: no table named notes
```]

The first batch is one delete, of the catalog row, with a check of the version it had when the
statement read it. Once that batch is in, no statement can find the table, so its rows go in later
batches of a thousand deletes each, with no checks. Their keys start with the table's id, so in a
sorted store they are one range; a hashed store lists every key and keeps those with the prefix. No
later table gets the id, even one with the same name, because ids come from the counter and the
counter only grows. If the program stops between the batches, the rows left under the id are in no
answer again; they take space, and a hashed store's scans step over them. A write that looked the table up before the drop and goes in
after it leaves rows the same way.

@ch-foreign-keys adds foreign keys, and with them a table that another table's foreign key
references. `DROP TABLE` refuses to drop it, as `DELETE` refuses a row another row names. That brings
back a race like the one for ids: a `CREATE TABLE` that references a table checks the table is
there, a `DROP TABLE` of it checks that nothing references it, and both checks can pass. So
`CREATE TABLE` also puts back the catalog row of each table it references, unchanged, with a check
of the version it read. The rewrite gives the row a new version. A drop that read the old one fails
its check, scans the catalog again, and finds the new table; a drop that went in first fails the
create's check. In a test that starts the create a little later each round, each of the two
statements won some rounds and both never did. Without the rewrite, both won the first round. The
rewrite costs no concurrency: two `CREATE TABLE`s already conflict on the counter.

=== Changing a table

A row holds its attributes in order, each with its tag, as in @ch-attributes, and nothing says which
attribute is which. Change a table's attributes and its rows are still in the old ones. There are two
ways out: write every row again in the new attributes, or record with each row which attributes it
was written in, and translate it when it's read. `ALTER TABLE` does the second, and the first if the
statement ends in `REWRITE`. Adding an attribute needs a value for the rows already there, since
there's no `NULL`:

#output(title: "$ sql DIR \"…\"", size: 6.2pt)[```
ALTER TABLE computers ADD price INTEGER DEFAULT 0
altered computers

SELECT attributes FROM tables WHERE key = 'computers'
plan:
  From tables (table 0)
    Project attributes
      Get 'computers' (get: one lookup)
 attributes
-----------------------------------------------------------------------------------------------------
 maker text id 1, year integer id 2, price integer id 3 default 0 layout 1 was 0 (1 text, 2 integer)
(1 row)
rows visited: 1

SELECT key, price FROM computers WHERE year = 1982
plan:
  From computers (table 1)
    Project key, price
      Filter year = 1982
        FullScan (fold: every row of every table)
 key         | price
-------------+-------
 c64         | 0
 zx-spectrum | 0
(2 rows)
rows visited: 14
```]

The statement is one batch, which rewrites the catalog row and touches no other. In the catalog each
attribute now has an _id_, which stays with it whatever else changes, and the table has _layouts_:
`layout 1` is the one rows are written in now, its attributes in the order of the schema, and
`was 0 (1 text, 2 integer)` is the one the rows already there are in, two attributes by id and domain.
A row of layout 0 has no `price`, so it reads as the default. A new row says its layout first:

#output(title: "$ sql DIR \"…\"", size: 6.2pt)[```
INSERT INTO computers VALUES ('amiga', 'commodore', 1985, 699)
inserted 1 row

$ dump-tail DIR 44
02 61 6d 69 67 61 00 fe 01 00 00 00 02 09 00 00  .amiga..........
00 63 6f 6d 6d 6f 64 6f 72 65 01 c1 07 00 00 00  .commodore......
00 00 00 01 bb 02 00 00 00 00 00 00              ............
(44 bytes)
```]

After the key, `fe` and `01 00 00 00` say layout 1, then the three attributes. Rows of layout 0 have
no such prefix, which is why no row a table wrote before its first `ALTER TABLE` changes, and why no
byte of the earlier chapters does. A rename changes only the catalog, since a row holds no names. A
change of domain converts on reading: an integer to its digits, and text to the integer it spells,
which only works if every value does. So `ALTER … TYPE` reads every row first, and its batch checks
the version of each one, as `DELETE` does: a row changed in between fails it, and it reads again.

#output(title: "$ sql DIR \"…\"", size: 6.2pt)[```
ALTER TABLE computers RENAME year TO released
altered computers

ALTER TABLE computers ALTER price TYPE TEXT
altered computers

SELECT key, released, price FROM computers WHERE released > 1981
plan:
  From computers (table 1)
    Project key, released, price
      Filter released > 1981
        FullScan (fold: every row of every table)
 key         | released | price
-------------+----------+-------
 c64         | 1982     | 0
 zx-spectrum | 1982     | 0
 amiga       | 1985     | 699
(3 rows)
rows visited: 15

ALTER TABLE computers DROP price REWRITE
altered computers, and wrote 7 rows again

SELECT attributes FROM tables WHERE key = 'computers'
plan:
  From tables (table 0)
    Project attributes
      Get 'computers' (get: one lookup)
 attributes
-------------------------------------------------
 maker text id 1, released integer id 2 layout 3
(1 row)
rows visited: 1

ALTER TABLE computers DROP key
error: the key of computers can't be altered
```]

A dropped attribute goes from the schema and stays in the earlier layouts, so an old row still
decodes and its value is skipped. `REWRITE` then writes every row in an earlier layout again, a
thousand to a batch, each with a check of the version it was read at, and last takes the earlier
layouts out of the catalog: no row is in them any more, since every write after the catalog changed
was in the new layout. That leaves `layout 3` alone. The key can't change, because it's what the rows
are found by.

The table's own name is in the catalog alone. Its rows are filed under its id, so `RENAME TO` moves
the catalog row from one key to another, in one batch with a check that the old row is the one read
and that no table has the new name. A table whose foreign key names this one, as in
@ch-foreign-keys, has its row rewritten in the same batch:

#output(title: "$ sql DIR \"…\"", size: 6.2pt)[```
ALTER TABLE computers RENAME TO machines
altered machines

SELECT key, id FROM tables
plan:
  From tables (table 0)
    Project key, id
      FullScan (fold: every row of every table)
 key      | id
----------+----
 consoles | 2
 tables   | 0
 machines | 1
(3 rows)
rows visited: 15

SELECT key, released FROM machines WHERE key = 'c64'
plan:
  From machines (table 1)
    Project key, released
      Get 'c64' (get: one lookup)
 key | released
-----+----------
 c64 | 1982
(1 row)
rows visited: 1

SELECT * FROM computers
error: no table named computers
```]

A write that read the catalog before the change, and goes in after, would write a row in a layout the
table no longer has. So every write's batch also checks the version of its table's row in the
catalog, as it was when the statement was planned, and a write that fails that check is planned
again. That costs a check per statement, and no two writes conflict over it, since no write changes
the catalog row. A test of a rewrite while another thread updates rows leaves every row in the new
layout with the update's value; without the rewrite's checks of each row, updates are lost.

The two ways cost differently. Read through its layout, a row costs a lookup of the layout and a
translation, every time it's read, for as long as it isn't written again, and the catalog keeps the
old layouts. Rewritten, the table is written once more at the time of the change, all of it garbage
for the next merge, and the rows read as plainly as before.

== Union, intersection, difference

With two tables, a query can combine the answers of two `SELECT`s:

```sql
SELECT maker FROM computers INTERSECT SELECT maker FROM consoles
```

#syntax(rr-seq(
  rr-seq(rr-kw("SELECT"), rr-opt(rr-kw("DISTINCT")),
    rr-choice(rr-kw("*"), rr-loop(rr-ph("field"), rr-kw(","))),
    rr-kw("FROM", new: true), rr-ph("table", new: true),
    rr-opt(rr-seq(rr-kw("WHERE"), rr-ph("condition")))),
  rr-opt(rr-seq(
    rr-choice(rr-kw("UNION", new: true), rr-kw("INTERSECT", new: true), rr-kw("EXCEPT", new: true)),
    rr-ph("select", new: true)))))

The answer is a set: each row appears once, whatever the sides held. Codd defined the three
operators only for _union-compatible_ relations @codd1972: two relations of the same degree whose
domains, position by position, are both integers or both character strings. Those are the two
domains this book has, and the planner checks exactly that:

#output(title: "$ sql DIR \"SELECT key FROM computers UNION SELECT year FROM consoles\"", size: 6.8pt)[```
error: the sides have different attributes: (key text) and (year integer)
```]

The makers that sold a computer and a console, then those that sold only computers:

#output(title: "$ sql DIR \"SELECT maker FROM computers INTERSECT SELECT maker FROM consoles\"", size: 6.8pt)[```
plan:
  Intersect (merge)
    Sort
      From computers (table 1)
        Project maker
          FullScan (fold: every row of every table)
    Sort
      From consoles (table 2)
        Project maker
          FullScan (fold: every row of every table)
 maker
-----------
 atari
 commodore
(2 rows)
rows visited: 28
```]

#output(title: "$ sql DIR \"SELECT maker FROM computers EXCEPT SELECT maker FROM consoles\"", size: 6.8pt)[```
 maker
----------
 acorn
 apple
 ibm
 sinclair
(4 rows)
```]

The `UNION` of the two lists of makers has eight rows: atari and commodore appear once each, though
both sides hold them.

=== One merge

The three operators are one loop. Both sides are sorted and hold each row once; the loop walks them
together, and at each step the smaller row is only in its side, or the two rows are equal and in both.
An operator is the choice of which of those three cases it keeps:

```rust
let (only_left, both, only_right) = match op {
    SetOp::Union => (true, true, true),
    SetOp::Intersect => (false, true, false),
    SetOp::Except => (true, false, false),
};
loop {
    let order = match (left.peek(), right.peek()) {
        (Some(l), Some(r)) => l.cmp(r),
        (Some(_), None) => Ordering::Less,
        (None, Some(_)) => Ordering::Greater,
        (None, None) => return out,
    };
    let (row, keep) = match order {
        Ordering::Less => (left.next(), only_left),
        Ordering::Greater => (right.next(), only_right),
        Ordering::Equal => {
            right.next();
            (left.next(), both)
        }
    };
    if keep {
        out.extend(row);
    }
}
```

Each step takes at least one row off a side, so the merge is linear in the size of both. Sorting them first
costs more, and the `Sort` in the plan above is there because a hashed store returns rows in no
order. A sorted store returns each table's rows in key order, and an answer that starts with the key
is then already sorted, since no two of its rows share a key. The planner leaves the sort out:

#output(title: "$ sql DIR \"SELECT * FROM computers UNION SELECT * FROM consoles\" --sorted", size: 6.8pt)[```
plan:
  Union (merge)
    From computers (table 1)
      FullScan (scan: the table's keys)
    From consoles (table 2)
      FullScan (scan: the table's keys)
 key           | maker     | year
---------------+-----------+------
 apple-ii      | apple     | 1977
 atari-2600    | atari     | 1977
 atari-800     | atari     | 1979
 bbc-micro     | acorn     | 1981
 c64           | commodore | 1982
 c64           | commodore | 1990
 ibm-pc        | ibm       | 1981
 master-system | sega      | 1985
 nes           | nintendo  | 1983
 zx-spectrum   | sinclair  | 1982
(10 rows)
rows visited: 10
```]

Two scans of one range each, ten records read for ten rows, and a merge. `c64` appears twice because
the two rows differ in `year`. A set operator compares whole rows, and the key identifies a row only
within its own table.

Union compatibility is checked on domains, so it can't tell attributes that mean different things
apart:

#output(title: "$ sql DIR \"SELECT key, maker FROM computers UNION SELECT maker, key FROM consoles\"", size: 6.8pt)[```
 key         | maker
-------------+---------------
 apple-ii    | apple
 atari       | atari-2600
 atari-800   | atari
 bbc-micro   | acorn
 c64         | commodore
 commodore   | c64
 ibm-pc      | ibm
 nintendo    | nes
 sega        | master-system
 zx-spectrum | sinclair
(10 rows)
```]

Both sides are (text, text), so the query is accepted, and its `key` column holds keys and makers.
Codd's definition allows it: with only two domains, compatibility says how values are compared, not
what they mean. A domain of makers and a domain of computer keys would tell them apart, and this book
has neither. SQL also matches the sides by position, and most engines take the names of the answer's
attributes from the left side, as yabiir does.

=== More than one

`UNION ALL` is the operator that isn't a set operator. It returns both sides' rows, one side after the
other, repeats and all, and needs no sort and no merge:

#output(title: "$ sql DIR \"SELECT maker FROM computers UNION ALL SELECT maker FROM consoles\" --sorted", size: 6.8pt)[```
plan:
  UnionAll (one side after the other)
    From computers (table 1)
      Project maker
        FullScan (scan: the table's keys)
    From consoles (table 2)
      Project maker
        FullScan (scan: the table's keys)
 maker
-----------
 apple
 atari
 acorn
 commodore
 ibm
 sinclair
 atari
 commodore
 sega
 nintendo
(10 rows)
rows visited: 10
```]

`atari` and `commodore` are there twice. It's the one operator here whose answer is a bag, which
@app-bags is about. It's cheaper than `UNION` because it doesn't look for repeats, and that's the
reason SQL programmers reach for it.

A query can have more than one operator. `INTERSECT` binds tighter than `UNION` and `EXCEPT`, as
$times$ does tighter than $+$, and operators of one level go left to right. So `A UNION B INTERSECT C`
is $A union (B inter C)$: every maker of a computer, with the makers of consoles from before 1984:

#output(title: "$ sql DIR \"SELECT maker FROM computers UNION SELECT maker FROM consoles INTERSECT SELECT maker FROM consoles WHERE year < 1984\" --sorted", size: 6.2pt)[```
plan:
  Union (merge)
    Sort
      From computers (table 1)
        Project maker
          FullScan (scan: the table's keys)
    Intersect (merge)
      Sort
        From consoles (table 2)
          Project maker
            FullScan (scan: the table's keys)
      Sort
        From consoles (table 2)
          Project maker
            Filter year < 1984
              FullScan (scan: the table's keys)
 maker
-----------
 acorn
 apple
 atari
 commodore
 ibm
 nintendo
 sinclair
(7 rows)
rows visited: 14
```]

Left to right it would have been $(A union B) inter C$, two makers. A merge's answer is sorted and holds
each row once, so the `Intersect` under the `Union` goes into it without a sort. The `DIVIDE BY`
of @ch-division binds tighter than all of them.

That's a database with more than one table: a prefix on every key, and one table that describes the
others.

#takeaways(
  [A table is a key prefix: its rows are stored at `(id, key)`, one range in a sorted store.],
  [The catalog is table 0. It describes every table, itself included, and is queried with `SELECT`.],
  [`CREATE TABLE` is one batch: the name must be free and the id counter unchanged.],
  [Taking an id from the rows already read gave 1,950 of 2,000 concurrent tables a shared id;
   checking the counter gave none.],
  [`UNION`, `INTERSECT` and `EXCEPT` are one merge of two sorted sets, differing only in which rows
   they keep.],
  [A sorted store gives the merge its order for free when the answer starts with the key.],
  [`DROP TABLE` takes the catalog row in one batch, then the rows, unchecked: no later table gets the
   id. A `CREATE TABLE` rewrites the rows of the tables it references, so a drop of one can't miss
   it.],
  [`UNION ALL` keeps repeats and needs no merge. `INTERSECT` binds tighter than `UNION` and `EXCEPT`.],
  [`ALTER TABLE` changes the catalog in one batch and leaves the rows, each read through the layout
   it was written in; `REWRITE` writes them again in the new one. Every write checks its table's
   catalog row, so none is in a layout the table has forgotten.],
)
// chapter-status:begin
// stage: research-done
// revision: 8
// body: 25f3d12e578e
// activity: 2026-12-02 | r1 | stage | yabiir | note | tracking started at research-done
// activity: 2026-12-02 | r1 | stage | yabiir | note | new chapter, not reviewed by the author
// chapter-status:end
