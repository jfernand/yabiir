#import "../template/isss.typ": *

= Cartesian Product <ch-product>

#status[Draft. The product is in `yabiir-sql`'s `catalog` module, and every output is a real run of
this chapter's programs.]

The set operators of @ch-tables take two relations with the same attributes, and return rows that
one or both of them already had. Asking which computer and which console came from the same maker
needs rows that neither table has: a computer and a console, side by side in one row. The
_Cartesian product_ makes those rows. It pairs every row of one relation with every row of the
other, and it's the first operator whose answer has more attributes than any of its inputs.

== Every pair

In SQL, the product is a `FROM` with more than one table:#footnote[The program is
#repo("book/code/ch10/src/main.rs"), the `sql` of @ch-tables. Every run in this chapter is from
#repo("book/code/ch10/run.sh"), and its output is in #repo("book/code/ch10/product.txt"). The code
is in #repo("crates/yabiir-sql/src/catalog.rs"). The programs of this chapter compute every product
as nested folds, even where @ch-join's planner would choose a join.]

#output(title: "$ sql DIR \"SELECT * FROM computers, consoles\" --sorted", size: 6.2pt)[```
plan:
  Product (nested folds: each table once per row before it)
    From computers (table 1)
      FullScan (scan: the table's keys)
    From consoles (table 2)
      FullScan (scan: the table's keys)
 computers.key | computers.maker | computers.year | consoles.key | consoles.maker | consoles.year
---------------+-----------------+----------------+--------------+----------------+---------------
 apple-ii      | apple           | 1977           | atari-2600   | atari          | 1977
 apple-ii      | apple           | 1977           | nes          | nintendo       | 1983
 atari-800     | atari           | 1979           | atari-2600   | atari          | 1977
 atari-800     | atari           | 1979           | nes          | nintendo       | 1983
 c64           | commodore       | 1982           | atari-2600   | atari          | 1977
 c64           | commodore       | 1982           | nes          | nintendo       | 1983
(6 rows)
rows visited: 9
```]

Three computers and two consoles give six rows of six attributes each. The plan is two loops. The
outer one scans `computers` once. For each of its three rows, the inner one scans `consoles` again,
and appends each console to a copy of the computer. That's three rows read from `computers`, plus
two per computer from `consoles`: nine.

Nothing new is needed in the store for this. It's the fold of @ch-select, inside another fold.

== Names for the attributes

Both tables have a `key`, a `maker` and a `year`, so the product has two of each, and a name alone
can't say which one it means:

#output(title: "$ sql DIR \"SELECT key FROM computers, consoles\"")[```
error: more than one table has an attribute key: name it as table.key
```]

A _qualified name_ puts the table in front, so the product's attributes are `computers.key`,
`consoles.key` and so on. An attribute that only one of the tables has can still go unqualified.

That fixes two different tables, but not a table with itself. `computers.key` would name either
copy, and the planner refuses before it gets that far:

#output(title: "$ sql DIR \"SELECT * FROM computers, computers\"")[```
error: computers is named twice in FROM: give one of them another name
```]

Giving a table another name is the _rename_ operator of the textbooks, ρ.#footnote[Codd's algebra
of 1972 doesn't have one @codd1972. He addresses attributes by their position in the relation, and
two copies of a table still have a first, second and third attribute. Textbooks name attributes
instead, and added ρ for exactly this case.] In SQL it's a name after the table, with or without
`AS`:

#output(title: "$ sql DIR \"SELECT first.key, second.key FROM computers first, computers second WHERE first.maker = 'atari'\" --sorted", size: 6.8pt)[```
plan:
  Project first.key, second.key
    Filter first.maker = 'atari'
      Product (nested folds: each table once per row before it)
        From computers AS first (table 1)
          FullScan (scan: the table's keys)
        From computers AS second (table 1)
          FullScan (scan: the table's keys)
 first.key | second.key
-----------+------------
 atari-800 | apple-ii
 atari-800 | atari-800
 atari-800 | c64
(3 rows)
rows visited: 12
```]

Both leaves read table 1. The names exist only in the query, so the store sees the same scan twice.

== σ over ×

A `WHERE` over a product can compare two attributes, not just an attribute and a literal. The
computers and consoles from the same maker are σ over ×:

#output(title: "$ sql DIR \"SELECT computers.key, consoles.key FROM computers, consoles WHERE computers.maker = consoles.maker\"", size: 6.8pt)[```
plan:
  Project computers.key, consoles.key
    Filter computers.maker = consoles.maker
      Product (nested folds: each table once per row before it)
        From computers (table 1)
          FullScan (fold: every row of every table)
        From consoles (table 2)
          FullScan (fold: every row of every table)
 computers.key | consoles.key
---------------+--------------
 atari-800     | atari-2600
(1 row)
rows visited: 36
```]

One row, out of six built. And in a hashed store each scan of a table is a fold over the whole store.
That's nine records each time: five rows, three of the catalog and the counter. Four folds, 36 records,
for one answer. The comparison also has to be between attributes in the same domain:

#output(title: "$ sql DIR \"… WHERE computers.maker = consoles.year\"")[```
error: computers.maker and consoles.year are in different domains
```]

The `atari` query of the last section has the same waste in a smaller form. Its filter tests only
the first table, but runs on top of the product, so the inner scan runs once for each of the three
computers, and two of those three passes are discarded. Filtering `first` before the product would
read 3 + 3 = 6 records instead of 12.

== What it costs

A product of two tables of `n` rows has `n²` rows, and this plan builds all of them before the
filter throws most away. To measure it, two tables of `n` rows each are joined on an integer
attribute that matches exactly one row on the other side, so the answer always has `n`
rows:#footnote[The program is #repo("book/code/ch10/src/bin/product-cost.rs"). Each time is one
run, and varies from run to run. The counts don't.]

#output(title: "$ product-cost DIR")[```
SELECT a.key, b.key FROM a, b WHERE a.v = b.v
store       n   product   rows       read        ms
hashed     10       100     10        264       0.4
hashed    100     10000    100      20604      26.1
hashed   1000   1000000   1000    2006004    2453.7
sorted     10       100     10        110       0.3
sorted    100     10000    100      10100      17.2
sorted   1000   1000000   1000    1001000    1409.3
```]

In a sorted store the plan reads `n + n²` records: `a` once, `b` once per row of `a`. In a hashed
store each of the `1 + n` folds reads the whole store, `2n + 4` records, so it reads about twice as
many. Either way, ten times the rows is a hundred times the work, and 1,000 rows on each side take
over a second to answer with 1,000 rows.

*The answer is `n` rows; the plan does `n²` work to find them.* @ch-sorted already has what fixes
this. Instead of scanning `b` for each row of `a`, the plan can look up the rows of `b` it needs by
key, or walk both tables in order at once. That's a join, and it's the next chapter.

#takeaways(
  [The Cartesian product pairs every row of one relation with every row of another: `FROM a, b`.],
  [Its attributes are named `table.attribute`, and a table used twice needs another name: ρ, or a
   name after the table in `FROM`.],
  [yabiir-sql runs it as nested folds: the inner table is read once per row of the outer one.],
  [A `WHERE` comparing two attributes over the product finds related rows, but builds every pair
   first.],
  [Measured: `n` rows on each side read `n + n²` records in a sorted store, and about twice that in a
   hashed one.],
)

#todo(
  [Pushing a test on one table below the product, so the inner table is read only for the rows that
   pass it.],
  [More than one comparison in a `WHERE`, with `AND`.],
)
