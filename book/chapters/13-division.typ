#import "../template/isss.typ": *

= Division <ch-division>

#status[Draft. Division, `AND`, `EXISTS` and `IN` subqueries are in `yabiir-sql`'s `catalog` module, and every
output is a real run of this chapter's programs.]

Every query so far has asked about rows that are there: the computers from 1982, the makers with a
console, the pairs that match. Some questions are about _all_ of something. Which makers sold a
computer in every year on a list? A maker qualifies by having rows for every year, and no single row
says that. Codd's algebra has an operator for this kind of question, _division_ (÷) @codd1972. SQL
doesn't have it.

== Every year on the list

`computers` has eleven rows, and `wanted` has two years:#footnote[The program is
#repo("book/code/ch13/src/main.rs"), the `sql` of @ch-foreign-keys. Every run in this chapter is from
#repo("book/code/ch13/run.sh"), and its output is in #repo("book/code/ch13/division.txt"). The code is
in #repo("crates/yabiir-sql/src/catalog.rs"). The programs of this chapter run every subquery once per
row, even where @ch-semi-join's planner would do less.]

#table(
  columns: (auto, auto, auto),
  [`maker`], [years in `computers`], [both of 1977 and 1985?],
  [apple], [1977, 1980, 1984], [no],
  [atari], [1979, 1979, 1985], [no],
  [commodore], [1977, 1982, 1985], [yes],
  [sinclair], [1982, 1984], [no],
)

The question: which makers have a computer from every year in `wanted`, which here means 1977 and 1985?
Only `commodore` does.

Take `R`, the pairs `(maker, year)` in `computers`, and `S`, the years in `wanted`. $R div S$ is the
set of makers `a` such that `(a, s)` is in `R` for every `s` in `S`. It's the opposite of ×. Multiplying
the makers by `S` gives every pair, and dividing those pairs by `S` gives the makers back.

The definition says "for every", and the algebra has no ∀. Division can still be written with the
other operators, though:

$ R div S = pi_"maker" (R) - pi_"maker" ((pi_"maker" (R) times S) - R) $

Read it from the inside:

- $pi_"maker" (R) times S$ is what the makers would have if each sold in every wanted year.
- Taking away $R$ leaves the pairs that are missing.
- Projecting those onto `maker` gives every maker missing at least one year.
- Those come off the list of all makers.

"For all" becomes "not missing any", which is why the definition needs −.#footnote[@ch-calculus goes
the other way: Codd's reduction of the calculus to the algebra turns each ∀ into a division.]

In SQL each operand is a query, and the outer − needs the answer of the inner one as a table to
project. A `FROM` can read a query's answer if it's given a name: a _subquery in `FROM`_, which SQL
calls a derived table. Its attributes are the query's, without the table in front, so `missing` has
`maker` and `year`. Written that way, the expression runs as it stands:

#output(title: "$ sql DIR \"SELECT maker FROM computers EXCEPT SELECT missing.maker FROM (SELECT m.maker, w.year FROM (SELECT DISTINCT maker FROM computers) m, wanted w EXCEPT SELECT maker, year FROM computers) missing\" --sorted", size: 6.8pt)[```
plan:
  Except (merge)
    Sort
      From computers (table 1)
        Project maker
          FullScan (scan: the table's keys)
    Sort
      Project missing.maker
        From (subquery) AS missing
          Except (merge)
            Sort
              Project m.maker, w.year
                Product (nested folds: each table once per row before it)
                  From (subquery) AS m
                    From computers (table 1)
                      Distinct
                        Project maker
                          FullScan (scan: the table's keys)
                  From wanted AS w (table 2)
                    FullScan (scan: the table's keys)
            Sort
              From computers (table 1)
                Project maker, year
                  FullScan (scan: the table's keys)
 maker
-----------
 commodore
(1 row)
rows visited: 41
```]

Read it from the bottom up, as the algebra:

- The four makers, `SELECT DISTINCT`, times the two years: eight pairs.
- The pairs in `computers` taken away, by the merge of @ch-tables, leave the missing ones.
- Their makers are taken from all the makers, by another merge.

It reads 41 records: `computers` three times, and `wanted` once for each maker.

A subquery in `FROM` is planned on its own, and can't name the query around it. Its rows are stored
nowhere, so they have no key. Its first attribute is only the first of its answer, and the planner
never does a `get` on it or takes its rows to be in key order. In a join it's read whole, and put in
a hash table, sorted, or used to look up the other side when that side is joined on its key.

It runs, but it builds every maker with every wanted year to find the few that are missing, and
sorts three times. The question is simpler than that. So yabiir-sql gets the operator itself.

== DIVIDE BY

The syntax is `DIVIDE BY` between two queries, in the place of a set operator. The right side's
attributes have to match the left side's last ones, by position and domain, as for `UNION`. The answer
has the rest of the left side's attributes:

#output(title: "$ sql DIR \"SELECT maker, year FROM computers DIVIDE BY SELECT year FROM wanted\" --sorted", size: 6.8pt)[```
plan:
  Divide (each group of the left side against the right)
    Sort
      From computers (table 1)
        Project maker, year
          FullScan (scan: the table's keys)
    Sort
      From wanted (table 2)
        Project year
          FullScan (scan: the table's keys)
 maker
-----------
 commodore
(1 row)
rows visited: 13
```]

`DIVIDE BY` isn't SQL. It's yabiir-sql's own, so we have something to measure SQL's way against.

Each side is sorted into a set, as for the set operators of @ch-tables. Sorted by `(maker, year)`, a
maker's rows are next to each other, each once. So one pass over the left side reads each maker's
group and counts the years that are in `wanted`. A maker whose count equals the size of `wanted` is in
the answer. Thirteen records are read: eleven computers and two years.

With nothing left over, there's nothing to divide into:

#output(title: "$ sql DIR \"SELECT maker FROM computers DIVIDE BY SELECT year FROM wanted\"")[```
error: the right side of DIVIDE BY has the attributes (year integer), which have to be the last of the left side's, and the left side has (maker text)
```]

== NOT EXISTS, twice

SQL has no division and no ∀. It has ∃, as `EXISTS (subquery)`, which is true when the subquery returns
a row. ∀ is "there isn't one that fails": $forall s : P(s) <=> not exists s : not P(s)$. Writing
division that way takes two pieces yabiir-sql didn't have: a `WHERE` with more than one test, joined by
`AND`, and a subquery that names the row being tested.

The first is the plain one:

#output(title: "$ sql DIR \"SELECT key FROM computers WHERE maker = 'atari' AND year = 1979\" --sorted", size: 6.8pt)[```
plan:
  Project computers.key
    Filter computers.maker = 'atari' AND computers.year = 1979
      From computers (table 1)
        FullScan (scan: the table's keys)
 computers.key
---------------
 atari-400
 atari-800
(2 rows)
rows visited: 11
```]

The second is a _correlated_ subquery. It names an attribute of the query around it, `c.maker`, so its
answer is different for each row of `c`. These are the computers whose maker sold something in 1985:

#output(title: "$ sql DIR \"SELECT c.key FROM computers c WHERE EXISTS (SELECT * FROM computers d WHERE d.maker = c.maker AND d.year = 1985)\" --sorted", size: 6.8pt)[```
plan:
  Project c.key
    Filter EXISTS (subquery 1)
      From computers AS c (table 1)
        FullScan (scan: the table's keys)
      Subquery 1 (run once per row, to its end)
        Filter d.maker = c.maker AND d.year = 1985
          From computers AS d (table 1)
            FullScan (scan: the table's keys)
 c.key
-----------
 amiga
 atari-400
 atari-800
 atari-st
 c64
 pet
(6 rows)
rows visited: 132
```]

The plan runs the subquery once for every row of `c`, with that row's `maker` in place of `c.maker`.
That's 11 records for `c`, and 11 for each of its 11 rows: 132. A name in the subquery is looked up in
its own `FROM` first, and then in the queries around it, so `maker` alone would mean `d.maker`.

Division is two of those, one inside the other. A maker qualifies if there's no wanted year for which
there's no computer of that maker from that year:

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
            Subquery 1 (run once per row, to its end)
              Filter d.maker = c.maker AND d.year = w.year
                From computers AS d (table 1)
                  FullScan (scan: the table's keys)
 c.maker
-----------
 commodore
(1 row)
rows visited: 275
```]

The same answer. The innermost subquery names two rows from outside it: `c` from two levels up and `w`
from one. It's the formula of the last section in another form. The middle subquery finds the wanted
years `c`'s maker is missing, and the outer `NOT EXISTS` keeps the makers that aren't missing any.

It reads 275 records to `DIVIDE BY`'s 13. For each of the 11 computers it reads the 2 wanted years, and
for each of those it reads all 11 computers again: $11 + 11 dot 2 + 11 dot 2 dot 11$.

== IN and NOT IN

SQL has a shorter way to write the simplest `EXISTS`: `IN`, with a subquery that gives one attribute.
A row passes when its value is one of the subquery's. yabiir-sql runs it as the `EXISTS` it stands
for, with the equality added to the subquery's `WHERE`, and the plan shows that:

#output(title: "$ sql DIR \"SELECT key FROM computers WHERE year IN (SELECT year FROM wanted)\" --sorted", size: 6.8pt)[```
plan:
  Project computers.key
    Filter EXISTS (subquery 1)
      From computers (table 1)
        FullScan (scan: the table's keys)
      Subquery 1 (run once per row, to its end)
        Project wanted.year
          Filter wanted.year = computers.year
            From wanted (table 2)
              FullScan (scan: the table's keys)
 computers.key
---------------
 amiga
 apple-ii
 atari-st
 pet
(4 rows)
rows visited: 33
```]

That's 11 records for `computers` and 2 for each of its rows. Like `EXISTS`, `IN` is a semi-join: a row
comes out once, however many rows of the subquery match it, where the join of @ch-join would give it
once for each. With a list of literals in place of the subquery, `IN` is the equalities joined by `OR`:

#output(title: "$ sql DIR \"SELECT key FROM computers WHERE year IN (1977, 1985)\" --sorted", size: 6.8pt)[```
plan:
  Project computers.key
    Filter (computers.year = 1977 OR computers.year = 1985)
      From computers (table 1)
        FullScan (scan: the table's keys)
 computers.key
---------------
 amiga
 apple-ii
 atari-st
 pet
(4 rows)
rows visited: 11
```]

`NOT IN` is `NOT EXISTS`, so division can be written with one of each. The middle subquery keeps the
wanted years that aren't among the maker's years:

#output(title: "$ sql DIR \"SELECT DISTINCT c.maker FROM computers c WHERE NOT EXISTS (SELECT * FROM wanted w WHERE w.year NOT IN (SELECT d.year FROM computers d WHERE d.maker = c.maker))\" --sorted", size: 6.2pt)[```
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
            Subquery 1 (run once per row, to its end)
              Project d.year
                Filter d.maker = c.maker AND d.year = w.year
                  From computers AS d (table 1)
                    FullScan (scan: the table's keys)
 c.maker
-----------
 commodore
(1 row)
rows visited: 275
```]

The plan is the one of the double `NOT EXISTS`, with a projection, and it reads the same 275 records.

In yabiir-sql, `NOT IN` and `NOT EXISTS` are always the same test, because every attribute of every row
has a value. In SQL they aren't. A `NULL` among the subquery's values makes `year <> NULL` unknown for
every year, so `year NOT IN (…)` is never true and the query returns nothing, while `NOT EXISTS`
returns what it did before. That's the trap of @app-bags. It also means a SQL planner can run `NOT IN`
as an anti-join only when it knows neither side holds a `NULL`.

== An empty list

With both rows deleted from `wanted`, every maker is the answer, both ways:

#output(title: "$ sql DIR \"SELECT maker, year FROM computers DIVIDE BY SELECT year FROM wanted\" --sorted", size: 6.8pt)[```
 maker
-----------
 apple
 atari
 commodore
 sinclair
(4 rows)
rows visited: 11
```]

That's the logic, not an accident. "Sold a computer in every year on the list" is true of anything when
the list is empty, because there's no year to fail on. The double `NOT EXISTS` agrees: its middle
subquery has no years to return, so every maker passes. The same `NOT EXISTS` query returns the same
four makers, reading 11 records.

== What it costs

`computers` is built from `n` rows for `n / 4` makers. Each maker has a row for each year from 1980 to
1983, except that every third maker has none for 1982, and `rows` counts what's left. `wanted` is 1980 and 1982, so two thirds of the
makers are the answer:#footnote[The program is #repo("book/code/ch13/src/bin/division-cost.rs"). Each
time is one run, and varies from run to run. The counts don't.]

#output(title: "$ division-cost DIR")[```
store     rows query        answer       read        ms
hashed      36 divide            6         84       0.1
hashed      36 not exists        6       4578       3.7
hashed     366 divide           66        744       0.4
hashed     366 not exists       66     408828     225.1
sorted      36 divide            6         38       0.0
sorted      36 not exists        6       2700       1.6
sorted     366 divide           66        368       0.2
sorted     366 not exists       66     269010     171.7
```]

In a sorted store, `DIVIDE BY` reads each table once: $n + m$ records, with `m` the size of `wanted`.
The double `NOT EXISTS` reads $n + n m + n^2 m$. At 366 rows that's 269,010 records against 368, and
ten times the rows is a hundred times the work, as for the product of @ch-product. In a hashed store
every scan is a fold over the whole store, so both read more.

Some of that is yabiir-sql being simple, and a better planner would cut it down:

- *An `EXISTS` subquery runs to its end.* One row is enough to answer it. What it computes is a
  _semi-join_: the rows of one table that have a match in the other.
- *The subqueries scan every row.* `d.maker = c.maker` is an equality between two tables, the join
  of @ch-join, hidden inside a subquery. A planner that turns `NOT EXISTS` into an _anti-join_ (the
  rows with no match) can choose a lookup for it, or run the subquery once.

@ch-semi-join does both, for the subqueries it can. What it can't change is the shape of the question.
"For all" is written as two negations around a correlated subquery, and the planner has to see a
division in it to run it as one.

As far as I can find, no widely used SQL system does. Claussen, Kemper, Moerkotte and Peithner wrote
in 1997 that users "are forced to 'work around' universal quantification by nesting not
exists-clauses", and that "most optimizers of commercial DBMS products cannot properly detect the
hidden universal quantifications" @claussen1997. Graefe and Cole had measured the algorithms that
divide directly two years before @graefe1995. What systems do instead is the anti-join. PostgreSQL
has turned each `NOT EXISTS` into one since version 8.4 @postgres84, and DuckDB removes every
correlated subquery @duckdb-subqueries by Neumann and Kemper's method @neumann2015, which makes the
double `NOT EXISTS` two anti-joins, not one division. SQLite 3.53.4 runs it as written, a correlated
subquery inside another, as yabiir-sql does here.

That's division: "for all", as an operator, and as SQL spells it without one.

#takeaways(
  [Division answers "for all": the rows of `R` that appear with every row of `S`.
   $R div S = pi(R) - pi((pi(R) times S) - R)$.],
  [With a subquery in `FROM`, the algebra's expression runs as SQL, as three set operators around a
   product.],
  [SQL has no division. It writes ∀ as ¬∃¬: a `NOT EXISTS` around a correlated subquery around another
   `NOT EXISTS`.],
  [A correlated subquery names attributes of the query around it, and runs once for each of that
   query's rows.],
  [`IN (subquery)` is `EXISTS` with an equality; `NOT IN` is `NOT EXISTS` only where there are no
   nulls, as in yabiir-sql.],
  [Dividing by an empty relation returns every candidate, because "for all" of nothing is true.],
  [Measured: at 366 rows, `DIVIDE BY` reads 368 records and the double `NOT EXISTS` reads 269,010. The
   first grows with `n`, the second with `n²`.],
)

