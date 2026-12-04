#import "../template/isss.typ": *

= Semi-joins and Anti-joins <ch-semi-join>

#status[Draft. Semi-joins and anti-joins are in `yabiir-sql`'s `catalog` module, and every output is a
real run of this chapter's programs.]

@ch-division ran every `EXISTS` subquery once for each row of the query around it, and the double
`NOT EXISTS` read 269,010 records where `DIVIDE BY` read 368. That's the shape @ch-product ended with:
an equality between two tables, computed by reading one table once per row of the other. @ch-join fixed
it for `FROM` with a lookup or a merge. This chapter does the same for a subquery.

An `EXISTS` keeps a row of one table when it has a match in another, and never adds the other's
attributes. That operator has a name: the _semi-join_, written ⋉. Its negation, which keeps the rows
with no match, is the _anti-join_, ▷. Both are joins whose answer is a subset of one side.

== By lookup

The computers whose key is also a console's, with every subquery run once per row (the `--join=product`
of @ch-join also turns semi-joins off):#footnote[The program is #repo("book/code/ch14/src/main.rs"),
the `sql` of @ch-join. Every run in this chapter is from #repo("book/code/ch14/run.sh"), and its output
is in #repo("book/code/ch14/semijoins.txt"). The code is in
#repo("crates/yabiir-sql/src/catalog.rs"). The data is @ch-division's, with three consoles.]

#output(title: "$ sql DIR \"SELECT c.key FROM computers c WHERE EXISTS (SELECT * FROM consoles k WHERE k.key = c.key)\" --sorted --join=product", size: 6.8pt)[```
plan:
  Project c.key
    Filter EXISTS (subquery 1)
      From computers AS c (table 1)
        FullScan (scan: the table's keys)
      Subquery 1 (run once per row, to its end)
        Filter k.key = c.key
          From consoles AS k (table 3)
            FullScan (scan: the table's keys)
 c.key
-------
 c64
(1 row)
rows visited: 44
```]

Eleven computers, and three consoles for each: 44. The subquery asks for the console whose key is
`c.key`, and that's a `get`:

#output(title: "$ sql DIR \"SELECT c.key FROM computers c WHERE EXISTS (SELECT * FROM consoles k WHERE k.key = c.key)\" --sorted", size: 6.8pt)[```
plan:
  Project c.key
    Filter EXISTS (subquery 1)
      From computers AS c (table 1)
        FullScan (scan: the table's keys)
      Subquery 1 (semi-join by lookup)
        From consoles AS k (table 3)
          Get c.key (get: one lookup per row)
 c.key
-------
 c64
(1 row)
rows visited: 12
```]

Eleven computers, and the one `get` that found something. It's @ch-join's lookup join, except that each
computer is kept or dropped, never paired. A match is either there or it isn't, so there's nothing
to stop early for: a `get` returns at most one row.

== By hash

When the equality doesn't name the subquery's key, there's nothing to `get`. The subquery's rows still
don't depend on the row around it, except through that equality. So the plan runs the subquery once,
without the equality, and puts the values of its side of the equality in a hash set. Each row then looks
its own value up in the set:

#output(title: "$ sql DIR \"SELECT c.key FROM computers c WHERE NOT EXISTS (SELECT * FROM consoles k WHERE k.maker = c.maker)\" --sorted", size: 6.8pt)[```
plan:
  Project c.key
    Filter NOT EXISTS (subquery 1)
      From computers AS c (table 1)
        FullScan (scan: the table's keys)
      Subquery 1 (hash anti-join on k.maker = c.maker: run once)
        From consoles AS k (table 3)
          FullScan (scan: the table's keys)
 c.key
-------------
 apple-ii
 apple-iii
 mac
 ql
 zx-spectrum
(5 rows)
rows visited: 14
```]

The computers from makers with no console: an anti-join. Eleven computers and three consoles, each read
once. @ch-division's computers by makers with something from 1985 read 132 records. As a hash semi-join,
`d.year = 1985` filters the subquery's one run, and it reads 22.

This is the step that _decorrelates_ the subquery. A correlated subquery is a function of the row
around it. When it only uses that row in equalities, it's one relation, computed once, and a set to
look rows up in.

== Division again

In the double `NOT EXISTS`, the innermost subquery names `c.maker` and `w.year`, both in equalities. It
runs once into a set of `(maker, year)` pairs:

#output(title: "$ sql DIR \"SELECT DISTINCT c.maker FROM computers c WHERE NOT EXISTS (SELECT * FROM wanted w WHERE NOT EXISTS (SELECT * FROM computers d WHERE d.maker = c.maker AND d.year = w.year))\" --sorted", size: 6.2pt)[```
plan:
  Distinct
    Project c.maker
      Filter NOT EXISTS (subquery 1)
        From computers AS c (table 1)
          FullScan (scan: the table's keys)
        Subquery 1 (run once per row, to its end)
          Filter NOT EXISTS (subquery 1)
            From wanted AS w (table 2)
              FullScan (scan: the table's keys)
            Subquery 1 (hash anti-join on d.maker, d.year = c.maker, w.year: run once)
              From computers AS d (table 1)
                FullScan (scan: the table's keys)
 c.maker
-----------
 commodore
(1 row)
rows visited: 44
```]

The middle subquery still runs once per computer. Its test is the inner `NOT EXISTS`, and the planner
doesn't look inside a subquery to see which rows it names, so it assumes the worst. It reads the two
wanted years for each of the 11 computers. That's $11 + 11 dot 2 + 11 = 44$ records, against 275, and
the answer is the same.

The planner leaves a subquery alone when it tests the row around it in any other way:

#output(title: "$ sql DIR \"SELECT c.key FROM computers c WHERE EXISTS (SELECT * FROM consoles k WHERE k.maker = c.maker AND c.year = 1979)\" --sorted", size: 6.8pt)[```
plan:
  Project c.key
    Filter EXISTS (subquery 1)
      From computers AS c (table 1)
        FullScan (scan: the table's keys)
      Subquery 1 (run once per row, to its end)
        Filter k.maker = c.maker AND c.year = 1979
          From consoles AS k (table 3)
            FullScan (scan: the table's keys)
```]

`c.year = 1979` doesn't depend on the subquery at all. It could move out to the `WHERE` around it, and
then the rest would be a hash semi-join. That's pushing a test to where it belongs, which @ch-product
left as a todo as well.

== What they cost

The data of @ch-division's `division-cost`, in a sorted store, and a `consoles` table that holds the key
of every tenth computer. Running each subquery once per row is only measured at the smallest
size:#footnote[The program is #repo("book/code/ch14/src/bin/semi-cost.rs"). Each time is one run, and
varies from run to run, here more than usual: the machine was busy. The counts don't vary.]

#output(title: "$ semi-cost DIR")[```
  rows query     how         answer       read        ms
   366 division  per row         66     269010    1661.3
   366 division  semi-join       66       1464      28.2
   366 by key    per row         36      13542     156.5
   366 by key    semi-join       36        402       5.3
  3666 division  semi-join      666      14664      98.0
  3666 by key    semi-join      366       4032      44.8
 36666 division  semi-join     6666     146664     462.4
 36666 by key    semi-join     3666      40332     126.6
```]

Division as a double `NOT EXISTS` now reads $n + n m + n$ records: the computers, the wanted years once
per computer, and the computers again to build the set. At 366 rows that's 1,464 against 269,010. It
grows linearly, so ten times the rows is ten times the records. `DIVIDE BY` still reads less, $n + m$,
because it doesn't read `wanted` once per computer. It reads four times fewer, where before it read
seven hundred times fewer.

The lookup reads `n` computers and one record for each console found: 402 at 366 rows, against 13,542.

That's a semi-join: the `EXISTS` subquery, run as a join that keeps one side.

#takeaways(
  [A semi-join keeps the rows of one table with a match in another. An anti-join keeps those without.
   `EXISTS` and `NOT EXISTS` are how SQL writes them.],
  [When the subquery's equality names its table's key, each row does one `get`.],
  [When a correlated subquery uses the row around it only in equalities, it can run once, into a hash
   set that each row looks itself up in. That's decorrelation.],
  [A subquery that tests the row around it any other way still runs once per row.],
  [Measured: the double `NOT EXISTS` at 366 rows reads 1,464 records instead of 269,010, and grows
   linearly.],
)

#todo(
  [Decorrelate a subquery whose own subquery names only its rows, so the middle `NOT EXISTS` of
   division runs once too.],
  [Move a test that names only the row around a subquery out of it.],
  [A merge semi-join, from two sorted scans, for a store that is already in order.],
)
