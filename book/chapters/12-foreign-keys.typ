#import "../template/isss.typ": *

= Foreign Keys <ch-foreign-keys>

#status[Draft. Foreign keys are in `yabiir-sql`'s `catalog` module, and every output is a real run of
this chapter's programs.]

@ch-join lost a computer. `zx-spectrum` names `sinclair`, `makers` has no `sinclair`, and the join
along the foreign key left it out. Nothing was wrong with the join. The store let in a row that names
nothing, and an equi-join has no pair to put it in.

Codd called the rule that keeps such rows out _referential integrity_: every value of a foreign key is
a key of the table it references @codd1979. In SQL, a foreign key can also be `NULL`, which names
nothing and isn't checked. yabiir-sql has no `NULL` (@app-bags says why), so here the rule has no
exception: every row names a row that's there.

== Declaring one

The foreign key goes on the attribute, with the table it references:#footnote[The program is
#repo("book/code/ch12/src/main.rs"), the `sql` of @ch-join. Every run in this chapter is from
#repo("book/code/ch12/run.sh"), and its output is in #repo("book/code/ch12/references.txt"). The code
is in #repo("crates/yabiir-sql/src/catalog.rs").]

#output(title: "$ sql DIR \"SELECT * FROM tables\"", size: 6.8pt)[```
 key       | id | attributes
-----------+----+--------------------------------------------
 tables    | 0  | id integer, attributes text
 computers | 2  | maker text references makers, year integer
 makers    | 1  | since integer
(3 rows)
```]

`CREATE TABLE computers (maker TEXT REFERENCES makers, year INTEGER)` stores what it says, in the
catalog's row. Every statement that writes `computers` reads that row first, as in @ch-tables, so it
learns the constraint for free.

There are two things `CREATE TABLE` checks. A key is text, so a foreign key has to be text too, and the
table it references has to exist:

#output(title: "$ sql DIR \"CREATE TABLE games (maker INTEGER REFERENCES makers)\"")[```
error: maker references makers, whose key is text, so it has to be text
```]

#output(title: "$ sql DIR \"CREATE TABLE games (maker TEXT REFERENCES publishers)\"")[```
error: no table named publishers
```]

The second rule also rules out a table that references itself, since it doesn't exist yet when its
`CREATE TABLE` runs.

== What it refuses

With `apple`, `atari` and `commodore` in `makers`, and a computer for each, the constraint has two
sides. The row that names a maker has to name one that exists:

#output(title: "$ sql DIR \"INSERT INTO computers VALUES ('zx-spectrum', 'sinclair', 1982)\"")[```
error: computers.maker references makers, which has no key 'sinclair'
```]

#output(title: "$ sql DIR \"UPDATE computers SET maker = 'sinclair' WHERE key = 'c64'\"")[```
error: computers.maker references makers, which has no key 'sinclair'
```]

And the maker a row names can't go away:

#output(title: "$ sql DIR \"DELETE FROM makers WHERE key = 'commodore'\"")[```
error: 'commodore' in makers is still referenced by computers.maker
```]

#output(title: "$ sql DIR \"UPDATE makers SET key = 'cbm' WHERE key = 'commodore'\"")[```
error: 'commodore' in makers is still referenced by computers.maker
```]

Changing a key is a delete and an insert (@ch-update), so it's refused for the same reason. Changing
anything else about `commodore`, like `UPDATE makers SET since = 1955`, goes through. SQL can do
something else with a referenced row that goes away: `ON DELETE CASCADE` deletes the rows that name it,
and `ON UPDATE CASCADE` changes them to the new key. yabiir-sql refuses, unless the foreign key is
declared `ON DELETE CASCADE`, as at the end of this chapter. It has no `ON UPDATE CASCADE`.

An `INSERT … SELECT` checks every row of its answer, and @ch-insert-select's rule still holds: all of
the rows or none. `wanted` holds a `pet` by `commodore` and a `bbc-micro` by `acorn`:

#output(title: "$ sql DIR \"INSERT INTO computers SELECT * FROM wanted\"", size: 6.8pt)[```
plan:
  From wanted (table 3)
    FullScan (fold: every row of every table)
error: computers.maker references makers, which has no key 'acorn'
```]

`pet` doesn't go in either. Once `sinclair` is in `makers`, `zx-spectrum` goes in, and the join of
@ch-join has all four computers:

#output(title: "$ sql DIR \"SELECT computers.key, makers.since FROM computers, makers WHERE computers.maker = makers.key\" --sorted", size: 6.8pt)[```
 computers.key | makers.since
---------------+--------------
 apple-ii      | 1976
 atari-800     | 1972
 c64           | 1955
 zx-spectrum   | 1961
(4 rows)
```]

== What each side reads

The two sides don't cost the same.

- *A row that names a maker* costs one `get`: the maker, by its key.
- *A maker that goes* costs a scan of the catalog, to find every table with a foreign key to
  `makers`, and then a search of each of those tables for a row whose `maker` is the one going.

The catalog has to be read during the statement, not once when the program starts. A table created a
second ago may already have rows that name `commodore`.

`maker` isn't a key, so searching `computers` for it means reading every computer, once per maker
deleted. That's what @ch-secondary's indices are for, and a foreign key gets one. Each computer has
an entry whose key is `(computers, maker, its maker, its key)`, written in the same batch as the row,
the way @ch-secondary keeps an index with its table. The entry has no value: its key says it all. The
entries of one table sit under `-1 -` its id, so a scan of the table's rows never meets them.

In a sorted store, the entries for `commodore` are next to each other, and the check reads at most
one of them: the first entry with that prefix, if there is one. A hashed store has no ranges, so there
the check still reads every computer. In a sorted store, deleting each of 100 makers that no computer
names, as `computers` grows:#footnote[The program is #repo("book/code/ch12/src/bin/delete-cost.rs").
`Database::without_reference_index()` checks by reading every row. The times are medians of 100
deletes, from one run.]

#output(title: "$ delete-cost DIR")[```
      n     index µs      scan µs
   1000         15.7        752.9
  10000         18.7       7700.8
 100000         22.5            -
```]

With the index, a delete costs about the same at every size. Reading every computer grows with
them, and at 100,000 computers it isn't run.

The index is written by every insert, and an insert is the common case. Each entry adds 44 bytes to
the log, which the next section's numbers include. The planner reads the same entries for a query,
as for any index of @ch-secondary: in a sorted store, `WHERE maker = 'commodore'` reads the
computers by Commodore, and not every computer.

== Two writers

An insert of a computer and a delete of its maker each check something the other changes. They're
separate statements, so they can run at the same time.

The obvious way to write the insert's check is a condition in its batch: `Exists` on the maker's key,
next to `Absent` on the computer's. The batch goes in only if the maker is there when it
does, and nothing else can get in between. The delete's check is the scan of `computers`, followed by a
batch that deletes the maker if its version hasn't changed. Here's the order that breaks it:

+ The delete scans `computers`, and no row names `m`.
+ The insert's batch checks that `m` exists. It does, and the computer goes in.
+ The delete's batch checks that `m` hasn't changed. It hasn't, and `m` goes.

Each check was true when it ran. The computer now names a maker that's gone. The insert changed
`computers`, which the delete had only scanned, and a batch can't check a scan, only versions of the
keys it names. That's the phantom of @ch-insert-select's warning again.

So the insert writes something the delete does check. It reads the maker's version, then puts the
maker's row back unchanged, with a check that the version is still the one it read. Writing the same
value creates a new version. A delete that read the maker before that insert finds a different version
when its batch goes in, fails, and starts over. Its new scan finds the computer. That _touch_ on the
referenced row is a lock in disguise. PostgreSQL takes a real one on the referenced row
(`FOR KEY SHARE`) for the same reason.

To see the difference, we run a thousand rounds with both checks. In each round one thread inserts a
computer that names a new maker, and another deletes that maker at the same moment. The insert waits a
little longer in each round, from 0 to 255 µs, so it lands at different points of the delete's
work:#footnote[The program is #repo("book/code/ch12/src/bin/reference-race.rs"). The counts change from
run to run; the zeros don't. `Database::with_hold(Hold::Exists)` turns the touch off.]

#output(title: "$ reference-race DIR")[```
hold     rounds  insert   delete   both  dangling
exists     1000       30      910     60        60
touch      1000       68      932      0         0

hold     inserts  bytes/insert
exists     1000          106.0
touch      1000          143.0
```]

`insert` and `delete` count the rounds where only that statement went through, and `both` the rounds
where neither was refused. With `Exists`, 60 of a thousand rounds ended with both, and left a computer
naming a maker that was gone: `dangling` is `SELECT maker FROM computers EXCEPT SELECT key FROM
makers`, counted at the end. With the touch, every round refused one of the two.

The touch isn't free. Each insert writes the maker's row again: 37 bytes more in the log, on top of 106,
and all of them garbage for the next merge. And two inserts that name the same maker now conflict, and one
of them retries, even though neither changes the maker. With many writers adding computers by
`commodore`, `commodore`'s row is the one everyone writes.

We measure that. Writers share 40,000 inserts, each writer naming its own maker or all of them the
same, with the touch and with only the existence check:#footnote[The program is
#repo("book/code/ch12/src/bin/touch-conflicts.rs"), run on an otherwise idle machine with 20 cores.
`retries/insert` counts the times an insert started over, divided by the inserts.]

#output(title: "$ touch-conflicts DIR")[```
40000 inserts, shared between the writers; the median of 3 runs
hold    maker  writers   inserts/s   retries/insert
exists  own          1       99500             0.00
exists  own          2      154606             0.00
exists  own          4      209538             0.00
exists  own          8      191864             0.00
exists  same         2      162057             0.00
exists  same         4      215293             0.00
exists  same         8      212499             0.00
touch   own          1       95866             0.00
touch   own          2      151154             0.00
touch   own          4      191964             0.00
touch   own          8      173429             0.00
touch   same         2      141986             0.12
touch   same         4      143971             0.48
touch   same         8      141240             0.87
```]

Each writer naming its own maker, the touch costs a few percent, and no insert ever starts over.
All naming the same maker, two writers already retry one insert in eight, and eight writers nearly
one in one. The rate stops at about 142,000 inserts a second from two writers on, where the
existence check goes past 210,000 with four. The writers all queue on one row, and every insert that
reads its version before another's batch goes in has to start over. Past four writers neither scales,
since every batch goes through the one writer thread of @ch-attributes.

== A table that names itself

A foreign key can reference its own table. `models` records, for each computer, the one it follows:

#output(title: "$ sql DIR \"CREATE TABLE models (follows TEXT REFERENCES models)\"")[```
created table models (id 4)
```]

Without `NULL`, the first row has nothing else to name, so it names itself. A row that names itself is
written by the same batch that would check it, so the check is left out, and the touch of the last
section too: the batch writes the row already. Every later row names one that's there:

#output(title: "$ sql DIR \"INSERT INTO models VALUES ('apple-ii', 'apple-i')\"")[```
inserted 1 row
```]

#output(title: "$ sql DIR \"INSERT INTO models VALUES ('lisa', 'apple-iv')\"")[```
error: models.follows references models, which has no key 'apple-iv'
```]

With `apple-iii` following `apple-ii`, the rows go in the order they came: `apple-i` is refused while
`apple-ii` names it, and goes after `apple-iii` and `apple-ii`. A row that only it names isn't kept by
that:

#output(title: "$ sql DIR \"DELETE FROM models WHERE key = 'apple-i'\"")[```
deleted 1 row
```]

Two rows that name each other are kept by each other. After `pet` and a `vic-20` that follows it,
`UPDATE models SET follows = 'vic-20' WHERE key = 'pet'` goes through, and neither can go:

#output(title: "$ sql DIR \"DELETE FROM models WHERE key = 'pet'\"")[```
error: 'pet' in models is still referenced by models.follows
```]

#output(title: "$ sql DIR \"DELETE FROM models WHERE key = 'vic-20'\"")[```
error: 'vic-20' in models is still referenced by models.follows
```]

SQL gets out of the cycle with `NULL`, by setting one of the keys to it first, or with
`ON DELETE CASCADE`, which deletes both. yabiir-sql has no `NULL`, and `models.follows` doesn't
cascade, so the cycle stays. Updating one of the two to name itself breaks it.

Leaving the touch out for a row the batch writes matters beyond a row that names itself. An `UPDATE` of
several rows can change one row and make another name it. The touch comes after the rows in the batch,
so it would put back that row's old value. The batch checks the version of every row it writes, which
is all the touch would add.

== Cascade

A foreign key declared `ON DELETE CASCADE` doesn't keep the row it names. It goes, and takes the rows
that name it. `ports` lists each computer's ports, and has no reason to outlive the computer:

#output(title: "$ sql DIR \"CREATE TABLE ports (computer TEXT REFERENCES computers ON DELETE CASCADE, name TEXT)\"", size: 6.8pt)[```
created table ports (id 5)
```]

The catalog's row says so, in the words of the statement:

#output(title: "$ sql DIR \"SELECT * FROM tables\" --sorted", size: 6.2pt)[```
plan:
  From tables (table 0)
    FullScan (scan: the table's keys)
 key       | id | attributes
-----------+----+-----------------------------------------------------------------
 computers | 2  | maker text references makers, year integer
 makers    | 1  | since integer
 models    | 4  | follows text references models
 ports     | 5  | computer text references computers on delete cascade, name text
 tables    | 0  | id integer, attributes text
 wanted    | 3  | maker text, year integer
(6 rows)
rows visited: 6
```]

With a user port and a cartridge port for `c64`, deleting `c64` deletes them too:

#output(title: "$ sql DIR \"DELETE FROM computers WHERE key = 'c64'\"")[```
deleted 1 row, and 2 more by cascade
```]

The rows the cascade finds go in the delete's batch, each with a check of the version it was read at,
and with the entries of their own foreign keys' indexes. A row that goes looks for the rows that name
it, by the index in a sorted store, so a row the cascade deletes takes the rows that name _it_, and so
on down. Each row is looked at once, which ends a cycle: deleting either of two rows that name each
other through a cascading key deletes both. A key on the way that doesn't cascade refuses the whole
delete, and nothing goes.

The touch still works. An insert of a port for a computer that's going rewrites the computer's row,
so the delete's check of that row fails, and the delete starts over and finds the new port. A change
of key isn't a delete, so `ON DELETE CASCADE` doesn't apply to it, and it's still refused.

`ALTER TABLE … ADD`, from @ch-tables, can add a foreign key too. Every row there is gets the default,
so the default has to name a row of the table referenced: the catalog's batch checks that it does, and
rewrites that table's row in the catalog, as `CREATE TABLE` does, so a `DROP TABLE` of it conflicts.
Then the entries are built, as an index's are, and until they are a delete looks for the rows that
name it by reading the table:

#output(title: "$ sql DIR \"…\"", size: 6.2pt)[```
ALTER TABLE wanted ADD made_by TEXT DEFAULT 'acorn' REFERENCES makers
error: made_by references makers, which has no key 'acorn'

ALTER TABLE wanted ADD made_by TEXT DEFAULT 'commodore' REFERENCES makers
altered wanted

DELETE FROM makers WHERE key = 'commodore'
error: 'commodore' in makers is still referenced by wanted.made_by
```]

An empty table has no row to give the default, so its default needn't name a row yet. A row that
takes it later is refused like any row that names a missing key. But the table has to stay empty
until the batch, and an insert doesn't change the catalog row the batch checks, so a version check
can't see one that slipped in. So the `ALTER` takes the steps `CREATE INDEX` takes in
@ch-secondary:

+ The catalog marks the table `altering`. An insert planned before fails its check of the catalog
  row, and an insert planned after sees the mark and waits.
+ The rows are counted again. With none, the batch leaves out the check of the default.
+ The batch checks that the catalog row is still the marked one, adds the attribute, and takes the
  mark off. An `ALTER` that fails after marking the table takes the mark off too.

#output(title: "$ sql DIR \"…\"", size: 6.2pt)[```
CREATE TABLE orders (year INTEGER)
created table orders (id 6)

ALTER TABLE orders ADD made_by TEXT DEFAULT 'none' REFERENCES makers
altered orders

INSERT INTO orders (key, year) VALUES ('o-1', 1982)
error: orders.made_by references makers, which has no key 'none'

INSERT INTO orders VALUES ('o-2', 1982, 'apple')
inserted 1 row
```]

A cascade is easy to declare and hard to see. The statement names one row, and the answer says how
many more went. The book's tables keep refusing, so that a delete deletes what it names.

That's referential integrity: every foreign key names a key, checked in the same batch that would break
it.

#takeaways(
  [A foreign key is an attribute whose values are keys of another table. `REFERENCES` puts the
   constraint in the catalog.],
  [An insert or update that names a key that isn't there is refused, and so is a delete, or a change of
   key, of a row another row names. With `ON DELETE CASCADE`, the delete takes those rows instead, in
   the same batch.],
  [Without `NULL`, there's no exception: every row names a row that exists. In a table that references
   itself, the first row names itself, and two rows that name each other can't be deleted.],
  [Checking that the referenced row exists isn't enough with concurrent writers. The insert also
   rewrites the referenced row, so a delete that checked before it fails.],
  [A foreign key has an index, so a delete checks one range instead of every row. Measured: about
   20 µs per delete from 1,000 to 100,000 rows, against 7.7 ms by scan at 10,000.],
  [Measured: over 1,000 rounds of an insert racing a delete, 60 left a dangling row with an existence
   check, and none with the touch, at 37 more bytes per insert.],
  [Measured: writers that all name one maker conflict on its row. With eight, nearly every insert
   starts over once, and the rate stays at about 142,000 a second where the existence check reaches
   210,000.],
)
