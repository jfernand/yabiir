#import "../template/isss.typ": *

= Joins <ch-join>

#status[Draft. Joins are in `yabiir-sql`'s `catalog` module, and every output is a real run of this
chapter's programs.]

@ch-product ended with an answer of `n` rows that cost `n²` work: σ over ×, where the test compares
an attribute of one table with an attribute of the other. That combination has its own name. A
_join_ is σ applied to ×, written as one operator: a _θ-join_ for any test, an _equi-join_ when the
test is an equality, and a _natural join_ when the equality is on the attributes the two relations
share by name. Writing it as one operator lets the plan compute only the pairs that pass the test,
without building the others first.

Every join in this chapter is an equi-join, because that's the comparison the grammar has.

== A foreign key

`makers` is keyed by a maker's name, with the year it was founded:

```sql
CREATE TABLE makers (since INTEGER)
INSERT INTO makers VALUES ('commodore', 1954)
```

A computer's `maker` holds one of those names. An attribute whose values are keys of another table
is a _foreign key_. The join along it pairs each computer with its maker:#footnote[The program is
#repo("book/code/ch11/src/main.rs"), the `sql` of @ch-product with one more flag, `--join`. Every run
in this chapter is from #repo("book/code/ch11/run.sh"), and its output is in
#repo("book/code/ch11/joins.txt"). The code is in #repo("crates/yabiir-sql/src/catalog.rs").]

#output(title: "$ sql DIR \"SELECT computers.key, makers.since FROM computers, makers WHERE computers.maker = makers.key\" --sorted", size: 6.8pt)[```
plan:
  Project computers.key, makers.since
    Join computers.maker = makers.key (lookup)
      From computers (table 1)
        FullScan (scan: the table's keys)
      From makers (table 3)
        Get computers.maker (get: one lookup per row)
 computers.key | makers.since
---------------+--------------
 apple-ii      | 1976
 atari-800     | 1972
 c64           | 1954
(3 rows)
rows visited: 7
```]

Four computers, and three rows. `zx-spectrum` is missing, because its maker, `sinclair`, isn't in
`makers`. An equi-join keeps only the pairs where the two sides are equal, and a computer with no
matching maker isn't in any of them. Nothing in the store stops a computer from naming a maker that
doesn't exist. Stopping it takes a constraint, and that's @ch-foreign-keys.

== Lookup join

The plan reads `computers` once, and for each of its rows does one `get` on `makers`, by the key the
row names. It's the nested loop of @ch-product with the inner fold replaced by a lookup:

- four records from the scan of `computers`, and
- three from the `get`s that found a maker: seven in all.

The `get` for `sinclair` finds nothing, and adds nothing to the count, though it still costs a
probe of the keydir.

The lookup needs one thing: the attribute on the inner side has to be its table's key, because the
keydir is the only index yabiir-sql has. It works in either store, since a `get` doesn't care about
order. In a hashed store, the outer scan is a fold over every record of every table, and the plan
reads 19.

System R called this a _nested-loop join_. It's one of the two methods its optimizer chose between
@selinger1979.

== Merge join

The other method is to sort both sides by the joined attribute and walk them together. Two
cursors, one per side, and the one with the smaller value moves. When the values are equal, every
row of that value on one side pairs with every row of it on the other. Each side is read once.

The sort is what a sorted store saves. When both attributes are keys, both scans already come out
in key order, and the merge has nothing to sort:

#output(title: "$ sql DIR \"SELECT computers.key, consoles.year FROM computers, consoles WHERE computers.key = consoles.key\" --sorted", size: 6.8pt)[```
plan:
  Project computers.key, consoles.year
    Join computers.key = consoles.key (merge)
      From computers (table 1)
        FullScan (scan: the table's keys)
      From consoles (table 2)
        FullScan (scan: the table's keys)
 computers.key | consoles.year
---------------+---------------
 c64           | 1990
(1 row)
rows visited: 7
```]

Four computers and three consoles, each read once. It's the merge of @ch-tables' set operators,
pairing rows instead of keeping or dropping them.

When neither attribute is a key, neither side arrives in order, and both are sorted first:

#output(title: "$ sql DIR \"SELECT computers.key, consoles.key FROM computers, consoles WHERE computers.maker = consoles.maker\" --sorted", size: 6.8pt)[```
plan:
  Project computers.key, consoles.key
    Join computers.maker = consoles.maker (merge)
      Sort by computers.maker
        From computers (table 1)
          FullScan (scan: the table's keys)
      Sort by consoles.maker
        From consoles (table 2)
          FullScan (scan: the table's keys)
 computers.key | consoles.key
---------------+--------------
 atari-800     | atari-2600
 c64           | c64
(2 rows)
rows visited: 7
```]

There's no lookup for this one: neither side has a key that the equality names.

#output(title: "$ sql DIR \"… WHERE computers.maker = consoles.maker\" --sorted --join=lookup")[```
error: a lookup join needs the key of one table: neither attribute is a key
```]

== Choosing one

The planner picks by what the equality names:

#table(
  columns: (auto, auto, 1fr),
  [Equality], [Store], [Method],
  [key = key], [sorted], [Merge, with no sort.],
  [key = key], [hashed], [Lookup.],
  [attribute = key], [either], [Lookup, the key's table inside.],
  [attribute = attribute], [either], [Merge, both sides sorted.],
)

`--join` overrides the choice, so the same foreign-key join can be run all three ways in a sorted
store:

#table(
  columns: (auto, auto, 1fr),
  [Method], [Records], [Why],
  [lookup], [7], [Four computers, three makers found.],
  [merge], [8], [Four computers sorted by maker, four makers already in order.],
  [product], [20], [Four computers, and all four makers once per computer.],
)

The rules are fixed, not costed: the planner doesn't know how big the tables are, so it can't tell
when a merge of two small tables would beat `n` lookups into a big one. System R's optimizer
estimated both and chose the cheaper @selinger1979.

== Tests below the join

@ch-product's `atari` query had a test on one table, `first.maker = 'atari'`, over a product, and read
the second table once for every computer, though only one computer passed. A test that names one
table's attributes and a literal doesn't need the other table. So the planner moves it into that
table's leaf, below the product. Run as written, with `--join=product`:

#output(title: "$ sql DIR \"SELECT first.key, second.key FROM computers first, computers second WHERE first.maker = 'atari'\" --sorted --join=product", size: 6.8pt)[```
plan:
  Project first.key, second.key
    Filter first.maker = 'atari'
      Product (nested folds: each table once per row before it)
        From computers AS first (table 1)
          FullScan (scan: the table's keys)
        From computers AS second (table 1)
          FullScan (scan: the table's keys)
```]

And as the planner has it:

#output(title: "$ sql DIR \"SELECT first.key, second.key FROM computers first, computers second WHERE first.maker = 'atari'\" --sorted", size: 6.8pt)[```
plan:
  Project first.key, second.key
    Product (nested folds: each table once per row before it)
      From computers AS first (table 1)
        Filter maker = 'atari'
          FullScan (scan: the table's keys)
      From computers AS second (table 1)
        FullScan (scan: the table's keys)
 first.key | second.key
-----------+-------------
 atari-800 | apple-ii
 atari-800 | atari-800
 atari-800 | c64
 atari-800 | zx-spectrum
(4 rows)
rows visited: 8
```]

The same four rows. It reads 8 records where the plan as written read 20: four computers, then four
more for the one that passed. This is _pushing down_ a selection, the oldest rewrite there is, because
σ and × commute: $sigma_p (R times S) = sigma_p (R) times S$ when $p$ names only `R`. A test on a key
becomes a `get` or a range, as in @ch-sql. A leaf takes one test, so a second test on the same table
stays above. So does a test on a table a lookup reads by key, because the lookup never runs the
leaf's plan.

== What they cost

`a` has `n` rows, each naming one row of `b` by its key, so every method returns `n`
rows:#footnote[The program is #repo("book/code/ch11/src/bin/join-cost.rs"). Lookup and merge times
are the median of five runs, the product's is one run. The counts are exact; the times vary from
run to run.]

#output(title: "$ join-cost DIR")[```
SELECT a.key, b.v FROM a, b WHERE a.ref = b.key
store        n method         read        ms
hashed    1000 lookup         3004       5.2
hashed    1000 merge          4008       4.2
hashed    1000 product     2006004    2110.7
hashed   10000 lookup        30004      43.9
hashed   10000 merge         40008      58.4
sorted    1000 lookup         2000       4.0
sorted    1000 merge          2000       3.3
sorted    1000 product     1001000    1509.4
sorted   10000 lookup        20000      30.2
sorted   10000 merge         20000      32.0
```]

The product isn't run at 10,000 rows: at `n + n²` records it would read a hundred million. Lookup and
merge both grow linearly. Ten times the rows is ten times the records, and about ten times the time.

In a sorted store the two read the same 2`n` records. Lookup reads `a`, then `n` rows of `b` by key.
Merge reads `a` and all of `b`, then sorts `a` by `ref`, and `b` is already in order. In a hashed
store, every scan is a fold over the whole store, `2n + 4` records. The lookup folds once and the
merge twice, so the merge reads more, and sorts both sides as well.

Compared with the product, at 1,000 rows each, the lookup reads 2,000 records instead of a million,
and takes milliseconds instead of a second and a half.

That's a join: σ over ×, computed without building ×.

#takeaways(
  [A join is σ over ×, as one operator, so the plan builds only the pairs that pass the test.],
  [A lookup join reads one table and does one `get` per row on the other, when the equality names
   the other's key.],
  [A merge join walks both tables in order of the joined attributes. A sorted store gives that
   order for free when they're keys; otherwise each side is sorted first.],
  [An equi-join drops a row whose foreign key matches nothing, and nothing yet stops such a row from
   being written.],
  [A test on one table moves below the product, into that table's leaf.],
  [Measured: at 1,000 rows on each side, about 2,000 records read against a million for the
   product, and the joins grow linearly.],
)

#todo(
  [A hash join, which needs no key and no order.],
  [Joins of three or more tables, and choosing their order.],
  [Cost-based choice between lookup and merge, from the sizes of the tables.],
  [More than one test pushed into a table, which needs a leaf to take more than one condition.],
)
