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

#output(title: "$ sql DIR \"SELECT computers.key, consoles.key FROM computers, consoles WHERE computers.maker = consoles.maker\" --sorted --join=merge", size: 6.8pt)[```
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

== Hash join

The sorts are there only to bring equal values together, and a hash table does that without an
order. Read one side and put each row in a hash table, under its value of the joined attribute. Then
read the other side once, and pair each row with the rows under its value:

#output(title: "$ sql DIR \"SELECT computers.key, consoles.key FROM computers, consoles WHERE computers.maker = consoles.maker\" --sorted", size: 6.8pt)[```
plan:
  Project computers.key, consoles.key
    Join computers.maker = consoles.maker (hash: consoles into a hash table)
      From computers (table 1)
        FullScan (scan: the table's keys)
      From consoles (table 2)
        FullScan (scan: the table's keys)
 computers.key | consoles.key
---------------+--------------
 atari-800     | atari-2600
 c64           | c64
(2 rows)
rows visited: 7
```]

The same seven records as the merge, and no sort. The smaller table goes in the hash table, here the
three consoles, because the table has to fit in memory. The other side can be any size, since it's
read once and never held. The rows come out in the order of that side, here the computers' keys.

A hash join needs no key and no order, so it works for any equality. It can't do a θ-join on `<`,
which a hash can't answer and an order can. It's younger than the other two: System R had only the
nested loop and the merge @selinger1979. Hash joins came in the 1980s: the GRACE join, for a database
machine @kitsuregawa1983, and the _hybrid_ hash join of DeWitt and others, who found that once memory
is large, hashing is the fastest way to join @dewitt1984.

== Choosing one

What the equality names decides which methods are possible. A lookup needs a key on the inner side.
A merge and a hash join always work, but a merge sorts a side that isn't a key in a sorted store. In
a hashed store every scan is a fold over the whole store, so a lookup, which folds once, is always the
cheaper, and the planner takes it whenever there's a key. Without one it takes the hash join, since a
merge there sorts both sides.

In a sorted store it weighs the two by the records each would read. A lookup reads its outer table,
and does a `get` for each row, counted as two records: a probe of the keydir and a read from
anywhere in the log, against the next record of a range. A merge reads both tables, and a side that
isn't in key order costs one more record per row for its sort. A hash join reads both tables, and
putting the smaller in the hash table costs one more record per row of it. A tie goes to the lookup,
then the merge. For key = key the lookup can go either way, and the smaller table goes outside.

Both need the size of each table. A disk-based database keeps statistics for that, gathered now and
then, and so out of date by the time they're used. A Bitcask has every key in memory, so the planner
counts them: `Engine::count` walks the table's range of the keydir, and reads no record. The count is
exact, not an estimate.

With four computers and three consoles, the equality of keys is a merge: 7 records against
$3 + 2 dot 3 = 9$. Ten more consoles make it $4 + 13 = 17$ against $4 + 2 dot 4 = 12$, and the planner
turns to the lookup:

#output(title: "$ sql DIR \"SELECT computers.key, consoles.year FROM computers, consoles WHERE computers.key = consoles.key\" --sorted", size: 6.8pt)[```
plan:
  Project computers.key, consoles.year
    Join computers.key = consoles.key (lookup)
      From computers (table 1)
        FullScan (scan: the table's keys)
      From consoles (table 2)
        Get computers.key (get: one lookup per row)
 computers.key | consoles.year
---------------+---------------
 c64           | 1990
(1 row)
rows visited: 5
```]

It reads 5: the four computers and the one console that matched, where the merge would read 17.

`--join` overrides the choice, so the same foreign-key join can be run all three ways in a sorted
store:

#table(
  columns: (auto, auto, 1fr),
  [Method], [Records], [Why],
  [lookup], [7], [Four computers, three makers found.],
  [merge], [8], [Four computers sorted by maker, four makers already in order.],
  [product], [20], [Four computers, and all four makers once per computer.],
)

That's System R's way: estimate what each method costs and choose the cheaper @selinger1979. Its
estimates came from statistics, and counted pages read as well as rows. yabiir-sql's count rows,
with fixed weights for a `get` and a sort, and they're rough: in the measurements below, a merge that
sorts is a little faster than the lookup the planner would pick. For two tables the planner also
ignores a test that goes below the join, and counts the whole table even when one row will pass. The
planner for three tables or more, below, takes such tests into account.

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
becomes a `get` or a range, as in @ch-sql, and goes first. Any other tests on the same table move down
too, each a `Filter` over what the first one reads. A test on a table a lookup reads by key stays
above, because the lookup never runs the leaf's plan.

== Three tables or more

A join of three tables is two joins: two of the tables, then the third with the rows of those two.
Which two go first is up to the planner, and the order in `FROM` says nothing about it. This query
names `consoles` first:

#output(title: "$ sql DIR \"SELECT consoles.key, consoles.year, makers.since FROM consoles, computers, makers WHERE consoles.key = computers.key AND computers.maker = makers.key\" --sorted", size: 6.8pt)[```
plan:
  Project consoles.key, consoles.year, makers.since
    Order computers, consoles, makers (cheapest, at an estimated cost of 20)
      Join computers.maker = makers.key (lookup)
        Join computers.key = consoles.key (lookup)
          From computers (table 1)
            FullScan (scan: the table's keys)
          From consoles (table 2)
            Get computers.key (get: one lookup per row)
        From makers (table 3)
          Get computers.maker (get: one lookup per row)
 consoles.key | consoles.year | makers.since
--------------+---------------+--------------
 c64          | 1990          | 1954
(1 row)
rows visited: 6
```]

The plan starts from `computers`, the smaller of the two tables joined on their keys. It reads the
four computers, finds the one console with the same key, and then that computer's maker: 6 records.
In the order written it would scan the 13 consoles and look each one up in `computers`, for 15. The
nested folds read 273. In a hashed store the order is the same, and it reads 28, because the scan of
`computers` is a fold over the whole store.

The plan is _left-deep_: each step joins one more table to the rows so far, so a plan is an order of
the tables. `n` tables have `n!` orders. System R found the best by building up: the best plan for
every pair of tables, then for every set of three from the best for its pairs, and so on, each set's
best plan made from the best plan for the set without one of its tables, plus a step for that table
@selinger1979. yabiir-sql does the same. A step is a lookup when the equality names the new table's
key. Otherwise it's a hash join, whose hash table takes the smaller side: the new table, or the rows
so far. A merge isn't tried, because the rows so far are in no key order and would have to be
sorted first. When the new table is joined on its key a merge could still cost less, and a planner
with merges would weigh that too. A table with no equality to the tables before it is a
product, and, as in System R, an order with fewer products wins whatever its cost, since the planner
can't tell how badly a product's rows will multiply.

The cost of an order is the records it reads, a `get` counted as two as above, plus the rows put in
hash tables and the rows looked up in them. That needs, for each step, how many rows it passes on,
and here the planner guesses as System R did. An equality with a key on one side keeps at most one
row of that side for each row of the other. Any other equality keeps, of all the pairs, one in as
many as the larger table has rows. A test against a literal keeps one row when it names the key, a tenth of the table for
another `=`, and a third for anything else, System R's guesses for an attribute with no index. The
estimate of 20 assumes every computer has a console with the same key, as nothing tells the planner
otherwise: four computers, four `get`s of consoles and four of makers, each counted as two.

Joining `a` and then `b` with a hash join costs the same as `b` and then `a`, so ties are common, and
a tie goes to the order nearer the one in `FROM`. `--join` still names how two tables are joined;
with three or more, any `--join` gives the nested folds.

== What they cost

`a` has `n` rows, each naming one row of `b` by its key, so every method returns `n`
rows:#footnote[The program is #repo("book/code/ch11/src/bin/join-cost.rs"). Lookup, merge and hash times
are the median of five runs, the product's is one run. The counts are exact; the times vary from
run to run.]

#output(title: "$ join-cost DIR")[```
SELECT a.key, b.v FROM a, b WHERE a.ref = b.key
store        n method         read        ms
hashed    1000 lookup         3004       6.1
hashed    1000 merge          4008       7.5
hashed    1000 hash           4008       6.7
hashed    1000 product     2006004    3344.8
hashed   10000 lookup        30004      63.5
hashed   10000 merge         40008      89.8
hashed   10000 hash          40008      92.9
sorted    1000 lookup         2000       4.9
sorted    1000 merge          2000       3.8
sorted    1000 hash           2000       4.2
sorted    1000 product     1001000    2711.2
sorted   10000 lookup        20000      48.7
sorted   10000 merge         20000      43.9
sorted   10000 hash          20000      71.4
```]

The product isn't run at 10,000 rows: at `n + n²` records it would read a hundred million. The other
three grow linearly. Ten times the rows is ten times the records, and, give or take the noise, ten
times the time.

In a sorted store all three read the same 2`n` records. Lookup reads `a`, then `n` rows of `b` by key.
Merge reads `a` and all of `b`, then sorts `a` by `ref`, and `b` is already in order. In a hashed
store, every scan is a fold over the whole store, `2n + 4` records. The lookup folds once, and the
merge and the hash join twice, so they read more. The hash join sorts nothing, and the merge here
sorts only `a`, since `b` is joined on its key: at these sizes the two take about the same time. The
times are noisier than the counts, because the machine was busy.

Compared with the product, at 1,000 rows each, the lookup reads 2,000 records instead of a million,
and takes milliseconds instead of most of a second.

That's a join: σ over ×, computed without building ×.

#takeaways(
  [A join is σ over ×, as one operator, so the plan builds only the pairs that pass the test.],
  [A lookup join reads one table and does one `get` per row on the other, when the equality names
   the other's key.],
  [A merge join walks both tables in order of the joined attributes. A sorted store gives that
   order for free when they're keys; otherwise each side is sorted first.],
  [A hash join puts the smaller table in a hash table on the joined attribute and reads the other
   once. It needs no key and no order, only an equality.],
  [An equi-join drops a row whose foreign key matches nothing, and nothing yet stops such a row from
   being written.],
  [In a sorted store the planner picks the method that reads fewer records, from row counts the
   keydir gives exactly, without reading a record.],
  [A test on one table moves below the product, into that table's leaf.],
  [Three tables or more join in a left-deep order: for each set of tables, the cheapest plan built
   from the best for its subsets, as in System R.],
  [Measured: at 1,000 rows on each side, about 2,000 records read against a million for the
   product, and the joins grow linearly.],
)

