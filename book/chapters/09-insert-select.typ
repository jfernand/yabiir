#import "../template/isss.typ": *

= INSERT … SELECT <ch-insert-select>

#status[Draft. `INSERT … SELECT` is in `yabiir-sql`'s `catalog` module, and every output is a real run
of this chapter's programs.]

Every `INSERT` so far has written one row, spelled out in `VALUES`. The rows a query returns are a
relation too, so a statement can insert them instead: `INSERT INTO t` followed by a query, rather than
by `VALUES`. With tables and the catalog of @ch-tables, the query can read one table and write
another.

== Relational assignment

Chris Date describes every update as an assignment to a relation variable, and `INSERT` as the
shorthand for one of them: `INSERT INTO R r` means `R := R ∪ r`, on the condition that `r` and `R`
have no tuple in common, so inserting a tuple that's there already is an error, not a no-op
@date2007ttm. Read that way, a one-row `VALUES` is a relation with one tuple, and a query is a
relation with any number. The statement is the same in both cases. yabiir-sql's condition is
stronger than Date's: `r` can't have a key that `R` has, even with different attributes.

Two things follow from the assignment, and yabiir-sql keeps both:

- *All of `r` or none of it.* An assignment doesn't half happen. The rows go in as one write
  batch, so a crash or a refused row leaves the table as it was.
- *`r` is computed first.* The right-hand side is evaluated before `R` changes, so a query that
  reads the table it writes sees none of its own rows.

The union has one catch. `R` has a primary key, and `R ∪ r` must not hold two rows with the same key.
Like the single-row `INSERT` of @ch-attributes, yabiir-sql refuses a row whose key is already there:
it inserts only when `r`'s keys are disjoint from `R`'s.

== Copying rows

`classics` has the same attributes as `computers`, and starts empty. The query is the one of
@ch-tables, under an `INSERT`:#footnote[The program is #repo("book/code/ch09/src/main.rs"), the `sql`
of @ch-tables, which now also prints the plan of an `INSERT … SELECT`. Every run in this chapter is from
#repo("book/code/ch09/run.sh"), and its output is in #repo("book/code/ch09/assignment.txt"). The code
is in #repo("crates/yabiir-sql/src/catalog.rs").]

#output(title: "$ sql DIR \"INSERT INTO classics SELECT * FROM computers WHERE year = 1982\"", size: 6.8pt)[```
plan:
  From computers (table 1)
    Filter year = 1982
      FullScan (fold: every row of every table)
inserted 2 rows
```]

The plan is the query's plan, and nothing under it is new. The query runs to the end, and then its
answer goes in as one batch with two operations per row: a check that the key is absent from
`classics`, and the row itself. That's the batch of @ch-attributes's `INSERT`, repeated once per
row.

Copying all the consoles next fails, because `c64` is already a classic:

#output(title: "$ sql DIR \"INSERT INTO classics SELECT * FROM consoles\"", size: 6.8pt)[```
plan:
  From consoles (table 2)
    FullScan (fold: every row of every table)
error: key 'c64' already exists
```]

`atari-2600` and `nes` don't go in either: the failed check refuses the whole batch, and
`classics` still has its two rows. The index of the failed check, which the store reports, says which
row it was. Each row has two operations, so row `i` is the check at `2i`.

The obvious fix is to take away what `classics` already has, and it doesn't work:

#output(title: "$ sql DIR \"INSERT INTO classics SELECT * FROM consoles EXCEPT SELECT * FROM classics\"", size: 6.8pt)[```
plan:
  Except (merge)
    Sort
      From consoles (table 2)
        FullScan (fold: every row of every table)
    Sort
      From classics (table 3)
        FullScan (fold: every row of every table)
error: key 'c64' already exists
```]

`EXCEPT` compares whole rows, and the console `c64` is from 1990, not 1982. It isn't in `classics`,
so the difference keeps it. The key constraint compares keys only. The two rows are different tuples
with the same key, and a table can hold only one of them.

A query whose keys are new goes in whole, from two tables at once:

#output(title: "$ sql DIR \"INSERT INTO classics SELECT * FROM consoles WHERE key = 'nes' UNION SELECT * FROM computers WHERE key = 'apple-ii'\"", size: 6.8pt)[```
plan:
  Union (merge)
    Sort
      From consoles (table 2)
        Get 'nes' (get: one lookup)
    Sort
      From computers (table 1)
        Get 'apple-ii' (get: one lookup)
inserted 2 rows
```]

=== A table read and written at once

`INSERT INTO classics SELECT * FROM classics` reads the table it writes. If the rows went in while the
scan was still running, the scan could find them and copy them again. Here the scan finishes first,
so every row it returns is already in `classics`, and the first check refuses the batch:

#output(title: "$ sql DIR \"INSERT INTO classics SELECT * FROM classics\"", size: 6.8pt)[```
plan:
  From classics (table 3)
    FullScan (fold: every row of every table)
error: key 'nes' already exists
```]

Computing the whole answer first costs memory: every row of it is held until the batch is written.
That's the price of the second rule of the assignment.#footnote[A store that streams the rows instead
has to keep the scan from seeing its own writes some other way, for example by reading a snapshot
taken when the statement began.]

== Domains, not names

As for the set operators, the query's attributes have to match the table's by position and domain,
and their names don't matter. `makers` has a key and one integer, `since`. A query that gives text and
an integer fits, whatever its attributes are called:

#output(title: "$ sql DIR \"INSERT INTO makers SELECT maker, year FROM consoles\"", size: 6.8pt)[```
plan:
  From consoles (table 2)
    Project maker, year
      FullScan (fold: every row of every table)
inserted 3 rows
```]

`maker` becomes the key of `makers`, and `year` its `since`. Swapping the two attributes is refused
before the query runs:

#output(title: "$ sql DIR \"INSERT INTO makers SELECT year, maker FROM computers\"", size: 6.8pt)[```
error: makers has the attributes (key text, since integer), and the query gives (year integer, maker text)
```]

The check compares domains only, so it can't catch the query that gives the right domains in the
wrong order: two text attributes swapped go in without complaint. SQL behaves the same way, and
`INSERT INTO t (a, b) SELECT …` exists so that a statement can name the attributes it fills. The list
says which of the table's attributes each of the query's goes to, and the plan puts them in the table's
order before the check:

#output(title: "$ sql DIR \"INSERT INTO makers (since, key) SELECT year, maker FROM computers WHERE key = 'zx-spectrum'\"", size: 6.2pt)[```
plan:
  Reorder to key, since (the table's order)
    From computers (table 1)
      Project year, maker
        Get 'zx-spectrum' (get: one lookup)
inserted 1 row
```]

In SQL the list can leave attributes out, and they get their default or `NULL`. yabiir-sql has no
`NULL`, so an attribute the list leaves out has to have a default, and `since` has none:

#output(title: "$ sql DIR \"INSERT INTO makers (key) SELECT maker FROM computers\"", size: 6.8pt)[```
error: the list of attributes leaves out since, which has no default, and there's no NULL to put in it
```]

`CREATE TABLE` gives an attribute one with `DEFAULT literal`, and the catalog keeps it. The `Reorder`
puts it in, and a `VALUES` with a list of attributes takes the same defaults:

#output(title: "$ sql DIR \"…\"", size: 6.2pt)[```
CREATE TABLE founded (since INTEGER DEFAULT 1900)
created table founded (id 5)

INSERT INTO founded (key) SELECT maker FROM computers WHERE year < 1982
plan:
  Reorder to key, since (the table's order, defaults since = 1900)
    From computers (table 1)
      Project maker
        Filter year < 1982
          FullScan (fold: every row of every table)
inserted 2 rows

INSERT INTO founded (key, since) VALUES ('ibm', 1911)
inserted 1 row

SELECT * FROM founded
plan:
  From founded (table 5)
    FullScan (fold: every row of every table)
 key   | since
-------+-------
 apple | 1900
 atari | 1900
 ibm   | 1911
(3 rows)
rows visited: 25
```]

The key never has a default: every row would have the same one, and a key names one row.

== A crash in the middle

A program can copy rows without `INSERT … SELECT`: it runs the query and inserts each row it gets
back. That's one batch per row, so a crash can stop the copy anywhere. To see every state a crash can
leave, we copy a table of 20 rows both ways, then cut the log at each byte the copy wrote and reopen
the store from what's left, as in @ch-delete:#footnote[The program is
#repo("book/code/ch09/src/bin/insert-crash.rs"). A cut models a write that stopped partway. It doesn't
model a disk that reorders writes.]

#output(title: "$ insert-crash DIR")[```
20 rows copied
                  bytes  cuts  none  some   all
row at a time      1300  1301    65  1235     1
INSERT … SELECT     844   845   844     0     1
```]

`none`, `some` and `all` count the cuts that left zero rows of the copy, some of them, or all 20.
Row by row, 1,235 of the 1,301 cuts leave a partial copy, and only the full file has all 20 rows.
As one statement, every cut leaves no rows except the cut at the very end. The batch is also smaller,
844 bytes against 1,300: one 24-byte record header instead of twenty, and checks aren't written to
the log.

== Checking what was read

The batch so far checks the keys it writes, not the rows the query read. Another writer could change
or delete a row of `computers` after the query read it, and the copy would still go in, with the old
row. So the batch checks those rows too.

While the query runs, every row its leaves read is noted with the value read, whether it passed the
query's tests or not, since a change can make a row pass. Before the batch, each is read again with its
version. One whose value has changed already means the answer is stale, and the query runs again.
Otherwise the batch checks each version, and that each key a `get` found empty is still empty. Those
checks go first in the batch, ahead of the rows it writes, so none of them sees the batch's own writes.
A writer that changes one of those rows in between fails the batch, and the statement runs its query
again.

A test changes a row just before the batch goes in. `c64` moves to 1983, the batch fails, and the copy
that runs again leaves `c64` out. Without the checks, the old `c64` goes into `classics` as a 1982
computer. A row read that didn't pass and is changed to pass, and a row read that's deleted, are caught
the same way.

Two cases still get through. A row that wasn't there to read, a 1982 computer inserted while the copy
runs, has no version to check: catching it takes a check on the range itself, the _phantom_ problem,
and a key-value store's checks are on keys. And an answer with no rows writes nothing, so there is
nothing to check; that statement is done as of when its query ran.

The checks add nothing to the log, since checks aren't written there. They do add one check per row
read, so a copy out of a large table checks every row of it.

That's `INSERT … SELECT`: the query's answer, inserted as one relation.

#takeaways(
  [`INSERT INTO t query` inserts a relation, and a one-row `VALUES` is the case with one tuple.],
  [The answer is computed before anything is written, so a query that reads its own table doesn't
   see its own rows.],
  [The rows go in as one batch, with an absence check per key: a duplicate refuses all of them, and
   a crash leaves all of them or none.],
  [The batch also checks every row the query read, so a writer that changes one makes the query run
   again. A new row it would have matched isn't caught.],
  [The query's attributes match the table's by position and domain, not by name, unless the statement
   lists the attributes it fills. Without `NULL`, an attribute it leaves out takes its `DEFAULT`, and
   one without a default can't be left out.],
  [Measured: copying 20 rows row by row, 1,235 of 1,301 crash points leave a partial copy. As one
   statement, none do.],
)
