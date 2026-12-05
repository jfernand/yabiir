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

== By lookup, and by merge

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

#output(title: "$ sql DIR \"SELECT c.key FROM computers c WHERE EXISTS (SELECT * FROM consoles k WHERE k.key = c.key)\" --sorted --join=lookup", size: 6.8pt)[```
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

In a sorted store, both tables come out of their scans in key order, and an equality of keys is a
merge with no sort, as in @ch-join. Without `--join`, that's what the planner picks:

#output(title: "$ sql DIR \"SELECT c.key FROM computers c WHERE EXISTS (SELECT * FROM consoles k WHERE k.key = c.key)\" --sorted", size: 6.8pt)[```
plan:
  Project c.key
    Filter EXISTS (subquery 1)
      From computers AS c (table 1)
        FullScan (scan: the table's keys)
      Subquery 1 (semi-join by merge on k.key = c.key: both in key order)
        From consoles AS k (table 3)
          FullScan (scan: the table's keys)
 c.key
-------
 c64
(1 row)
rows visited: 14
```]

The consoles are read once, before the computers. Then a cursor moves through them as the computers
go by, and a computer is kept when the cursor stops on its key. That's 14 records, two more than the
lookup, because the merge reads every console and the lookups found only one. With more consoles
that match, the merge reads no more and saves a probe of the keydir per computer. The planner weighs
them as @ch-join's does, from the row counts the keydir gives: three consoles read against eleven
`get`s, each counted as two records. With a handful of computers and thousands of consoles, it takes
the lookup.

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
runs once into a set of `(maker, year)` pairs. The middle subquery is different. Its only test is the
inner `NOT EXISTS`, and that one names `c.maker`, so the middle's answer depends on the computer
around it. The planner finds that out by looking through the subquery for every attribute of the
rows around it that it names, at any depth.

So it can't run the middle once as it stands. What it can do with what's above is run it once per
`c.maker`: two computers by the same maker get the same answer, and the plan remembers it. That reads
30 records.

Taken together, though, the two subqueries ask one question: is any wanted year missing from the years
of the computer's maker? That's division, and the shape gives it away. The middle subquery's only test
is a `NOT EXISTS` run as a hash anti-join, and that anti-join's equalities tie it to the middle's rows,
`d.year = w.year`, and to the row around, `d.maker = c.maker`. Then the planner runs both once,
grouped. The wanted years go in a set. The computers are grouped by maker, each maker with the set of
its years that are wanted, and a maker whose set is as big as the wanted one has them all. Each
computer around looks its maker up there:

#output(title: "$ sql DIR \"SELECT DISTINCT c.maker FROM computers c WHERE NOT EXISTS (SELECT * FROM wanted w WHERE NOT EXISTS (SELECT * FROM computers d WHERE d.maker = c.maker AND d.year = w.year))\" --sorted", size: 6.2pt)[```
plan:
  Distinct
    Project c.maker
      Filter NOT EXISTS (subquery 1)
        From computers AS c (table 1)
          FullScan (scan: the table's keys)
        Subquery 1 (division: every w.year among the d.year of each d.maker = c.maker, run once)
          From wanted AS w (table 2)
            FullScan (scan: the table's keys)
          From computers AS d (table 1)
            FullScan (scan: the table's keys)
 c.maker
-----------
 commodore
(1 row)
rows visited: 24
```]

The 11 computers around, the 2 wanted years, and the 11 computers once more to group them: 24 records,
against 30 run once per maker and 275 per row. When nothing is wanted, every maker passes, as in
@ch-division. The grouping is `DIVIDE BY`'s pass over each maker's rows, with a hash table in place of
the sort. What still sets the two apart is the scan around: the query asks about each computer and
reads them all, where `DIVIDE BY` reads the pairs once.

The planner knows only this shape. With `d.year > w.year` in place of the equality, the inner
subquery isn't a hash anti-join, there's no division, and the middle runs once per maker as before.
The answers are remembered for one statement only, since the next one may find other rows.

== Moving a test out

A test in a subquery that names only the row around it doesn't depend on the subquery at all:

#output(title: "$ sql DIR \"SELECT c.key FROM computers c WHERE EXISTS (SELECT * FROM consoles k WHERE k.maker = c.maker AND c.year = 1979)\" --sorted", size: 6.8pt)[```
plan:
  Project c.key
    Filter EXISTS (subquery 1)
      From computers AS c (table 1)
        FullScan (scan: the table's keys)
      Subquery 1 (hash semi-join on k.maker = c.maker: run once, only for rows with c.year = 1979)
        From consoles AS k (table 3)
          FullScan (scan: the table's keys)
 c.key
-----------
 atari-400
 atari-800
(2 rows)
rows visited: 14
```]

`c.year = 1979` moves out of the subquery, and is checked on each computer first. What's left of the
subquery uses the computer only in `k.maker = c.maker`, so it's a hash semi-join. It reads 14
records, the computers and the consoles once, where running it per row read 44. The test still decides
the answer for `NOT EXISTS`: a computer that fails it has no matching row, so it's kept.

It's the push-down @ch-product left as a todo, inside out. There a test on one table moves below the
product, here a test on the outer row moves out of the subquery. Either way, a test runs as soon as
the attributes it names are there.

== What they cost

The data of @ch-division's `division-cost`, in a sorted store, and a `consoles` table that holds the key
of every tenth computer. Running each subquery once per row is only measured at the smallest
size, and the lookup only for the second query:#footnote[The program is #repo("book/code/ch14/src/bin/semi-cost.rs"). Each time is one run, and
varies from run to run. The counts don't.]

#output(title: "$ semi-cost DIR")[```
  rows query     how         answer       read        ms
   366 division  per row         66     269010     229.7
   366 division  planner         66        734       0.7
   366 by key    per row         36      13542      12.2
   366 by key    lookup          36        402       0.5
   366 by key    planner         36        402       0.3
  3666 division  planner        666       7334       7.7
  3666 by key    lookup         366       4032       4.3
  3666 by key    planner        366       4032       3.0
 36666 division  planner       6666      73334      77.2
 36666 by key    lookup        3666      40332      44.9
 36666 by key    planner       3666      40332      31.6
```]

Division as a double `NOT EXISTS` now reads $2 n + m$ records: the computers around, the computers
again for the groups, and the wanted years once. At 366 rows that's 734 against 269,010, and it grows
linearly. `DIVIDE BY` reads $n + m$, 368: half, where it was seven hundred times fewer.

Every console here names a computer, so the lookup and the merge read the same records: `n`, and one
per console. The merge is still faster, by about a third: it walks the consoles once, where the lookup
probes the keydir and reads a record for each.

That's a semi-join: the `EXISTS` subquery, run as a join that keeps one side.

#takeaways(
  [A semi-join keeps the rows of one table with a match in another. An anti-join keeps those without.
   `EXISTS` and `NOT EXISTS` are how SQL writes them.],
  [When the subquery's equality names its table's key, each row does one `get`.],
  [When a correlated subquery uses the row around it only in equalities, it can run once, into a hash
   set that each row looks itself up in. That's decorrelation.],
  [A subquery that needs the row around it any other way runs once for each value of the attributes it
   names, and a test that names only that row moves out of it.],
  [A `NOT EXISTS` whose only test is a hash anti-join tied to its rows and to the row around is a
   division, and runs once, grouped.],
  [Measured: the double `NOT EXISTS` at 366 rows reads 734 records instead of 269,010, and grows
   linearly.],
)

