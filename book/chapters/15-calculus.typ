#import "../template/isss.typ": *

= Algebra and Calculus <ch-calculus>

#status[Draft. The definitions, one worked example in both languages, safety, Codd's theorem and his
reduction, and yabiir-sql's queries as calculus formulas, with one run three ways.]

Codd gave the relational model two query languages: an _algebra_, which says how to compute an
answer, and a _calculus_, which says what the answer is @codd1971 @codd1972. Both describe the same
answers, and Codd proved that each can say everything the other can.

Every chapter so far has built an operator of the algebra, and a planner that picks one way to run
it. This one steps back to the other language. The algebra is a recipe, and SQL reads like the
calculus. Getting from one to the other is what the planners of this book have been doing.

== Algebra

An _algebra_ is a set of objects together with operations on them that are _closed_: every operation
takes objects of the set and returns an object of the same set. The integers with `+` and `×` are one:
add or multiply two integers and the result is an integer, which can be added or multiplied again.

In the relational algebra the objects are relations, and the operations are Codd's operators:
selection σ, projection π, union ∪, intersection ∩, difference −, Cartesian product ×, join ⋈ and
division ÷ @codd1972. Each takes one or two relations and returns a relation, so they compose into
expressions:

$ pi_("key", "value") (sigma_"true" ("store")) $

An expression reads inside out, as a recipe: start from `store`, keep the rows that satisfy the
condition, keep these attributes. Change the order of the steps and you have a different expression,
even when it returns the same answer — which is exactly the freedom a query optimizer uses.

== Calculus

In logic, a _calculus_ is a formal system of rules for writing and manipulating statements; the word
comes from the Latin for a small pebble, the kind once used for counting. It has nothing to do with
derivatives. The _predicate calculus_ is first-order logic: statements built from predicates, `and`,
`or`, `not`, and the quantifiers ∀ ("for all") and ∃ ("there exists").

The relational calculus writes a query as a set defined by a formula of the predicate calculus: _the
tuples $t$ such that …_. Codd's version ranges over tuples, the _tuple relational calculus_
@codd1971:

$ { t : t in "store" } $

— every tuple of `store`, which is `SELECT *`. There's no recipe in it, no order of steps: only the
condition the answer has to satisfy. Michel Lacroix and Alain Pirotte later defined a version whose
variables range over attribute values instead of whole tuples, the _domain relational calculus_
@lacroix1977:

$ { (k, v) : "store"(k, v) } $

== One query in both

The difference shows when a query says "for all". Take the oldest computer in the store: the row whose
year is no later than any other row's.

In the calculus that is one quantifier:

$ { t : t in "store" and forall u (u in "store" -> t."value" <= u."value") } $

The algebra has no ∀. It gets there through difference: take every row, and subtract the rows for
which some other row is older. Finding "some other row" means pairing the store with itself, so the
two copies need different names, $s$ and $u$ (the rename operator ρ):

$ "store" - pi_(s."key", s."value") (sigma_(s."value" > u."value") (rho_s ("store") times rho_u ("store"))) $

Both return the Apple II, 1977.#footnote[The program runs the formula, this expression and the
reduction below over a real store: #repo("book/code/ch15/src/main.rs"). Every run in this chapter is
from #repo("book/code/ch15/run.sh"), and its output is in #repo("book/code/ch15/calculus.txt").] The calculus says what the oldest computer _is_; the algebra builds
the set of computers that aren't the oldest and throws them away. Codd included division ÷ in the
algebra for this kind of query, so that "for all" has an operator of its own @codd1972.

== Safety

A formula can describe a set that no database could return. ${ t : not (t in "store") }$ is every
tuple that isn't in the store, which is every possible pair of byte strings except five.
That answer is infinite, and depends on what the possible values are rather than on what's stored.
The calculus is therefore restricted to _safe_ formulas, whose answers are built only from values
that appear in the database. Every algebra expression is safe by construction: its operators only
ever combine the relations they're given.

== Codd's theorem

In 1972 Codd proved that the algebra and the safe calculus are equally expressive @codd1972. Every
algebra expression has an equivalent calculus formula, which is the easy direction. Every safe
calculus formula has an equivalent algebra expression, and Codd gave an algorithm, his _reduction_,
that produces it.

That theorem gave him a yardstick. A query language is _relationally complete_ if it can express
every query the calculus can; the algebra is, by the theorem, and Codd proposed completeness as the
minimum any database language should meet @codd1972. 

Codd was convinced that the calculus was the better of the two for saying what a user wants, and the
same paper says why @codd1972. A calculus query describes the data by its properties. An algebra
query is a sequence of operations, one of many that would produce the same data, and "the properties
of the desired data tend to get hidden in the particular operation sequence … which the user
selects." He had in mind people interrogating a data base from a terminal, with a language that
needed no "programming loops or any other form of branched execution." He didn't expect most of them
to write the calculus itself — "the majority of users should not have to learn either the relational
calculus or algebra" — but because "requesting data by its properties is far more natural," a
calculus-oriented language was the right foundation for the friendlier languages users would type
@codd1972. SQL, designed at IBM by Donald Chamberlin and Raymond Boyce in 1974, became that language
@chamberlin1974.

Translating the calculus into the algebra was the system's job, not the user's, and that was the
point. Codd had opened his 1970 paper with it: "Future users of large data banks must be protected
from having to know how the data is organized in the machine" @codd1970. The databases of the day —
IBM's IMS, which stored records as trees, and the CODASYL network databases — were queried by
programs that followed links from record to record. Charles Bachman, whose IDS was the model for the
CODASYL databases, called his 1973 Turing lecture "The Programmer as Navigator" @bachman1973. The
navigator had to know how the data was stored, because the path through the storage _was_ the
query.

The translation was also where retrieval could be optimized. A calculus query, Codd wrote, "is an
ideal starting point for search optimization," while a system given an algebra expression could only
optimize each operation on its own, "a very limited form of optimization," or try to work out from
the sequence what the user had meant @codd1972. Choosing how to fetch the data — which index, which
order, which file first — had been the programmer's work. System R's optimizer, described by
Patricia Selinger and her colleagues in 1979, made it the system's @selinger1979.

== The reduction

Codd's algorithm has seven steps, and it builds a large relation first and cuts it down: "a Cartesian
product of these ranges is formed," then "the remaining product is whittled down by projection and
division to satisfy the quantification" @codd1972. On the oldest computer, with $t$ as the first
tuple variable and $u$ as the second, it goes like this. Codd addresses attributes by position, so
in the product of two copies of `store`, 2 is $t$'s year and 4 is $u$'s.

+ *Normalize.* Move the quantifiers to the front and put the rest in disjunctive normal form. Our
  formula is already in that form.
+ *Ranges.* Write a relation for each variable's range: $S_1 = R$ and $S_2 = R$, with $R$ the store.
+ *Product.* Form $S = S_1 times S_2$. A universally quantified variable ranges here over its whole
  _universe_, the union of every relation compatible with its range, so that "for all" still works
  when the range is empty. Our store has one relation, so that's $R$ again.
+ *Conditions.* Turn the formula without its quantifiers into a selection: $T_2 = S[2 <= 4]$.
+ *Quantifiers,* innermost first. An ∃ becomes a projection, and a ∀ becomes a division. Ours is a
  ∀ over $S_2$: $T_1 = T_2[(1,2,3,4) div (1,2)] S_2$ keeps each $t$ that $T_2$ pairs with _every_
  row of $S_2$.
+ *Target list.* Project what the query asked for: $T = T_1[1,2]$.
+ *Substitute* the equations into one another, for a single expression over the stored relations.

Run on the five rows of the store, each step gives a relation we can count:

#output(title: "$ oldest DIR")[```
calculus     (apple-ii, 1977)
difference   (apple-ii, 1977)

Codd's reduction
step 2  S1 = R, S2 = R                 5 and 5 tuples
step 3  S = S1 x S2                    25 tuples
step 4  T2 = S[2 <= 4]                 17 tuples
step 5  T1 = T2[(1,2,3,4) / (1,2)]S2   1 tuple
step 6  T = T1[1,2]                    (apple-ii, 1977)
```]

Of the 25 pairs, 17 have a first year no later than the second. Only the Apple II appears in the
first position with all five rows in the second, so division leaves it alone. The reduction proves the
theorem, and it's a slow way to run a query: it builds all 25 pairs to answer a question about five
rows. Making that cheaper is what a query optimizer is for.

== SQL as a calculus

SQL borrows from both. Its `UNION` and `EXCEPT` are the algebra's ∪ and −, and @ch-division added
yabiir-sql's own ÷. Its `SELECT … FROM … WHERE` is the calculus. Each name in `FROM` is a tuple
variable, the `WHERE` is the formula, and the `SELECT` list is the target. Here are yabiir-sql's
queries, written as tuple calculus:

#table(
  columns: (auto, 1fr),
  [yabiir-sql], [Tuple calculus],
  [`SELECT key FROM computers WHERE year = 1982`], [${ t."key" : t in "computers" and t."year" = 1982 }$],
  [`FROM computers a, consoles b WHERE a.maker = b.maker`], [${ (a, b) : a in "computers" and b in "consoles" and a."maker" = b."maker" }$],
  [`… AND …`, `… OR …`, `NOT …`], [$and$, $or$, $not$],
  [`year < 1982`, `a.year <= b.year`], [$t."year" < 1982$, $a."year" <= b."year"$],
  [`EXISTS (SELECT * FROM t u WHERE …)`], [$exists u (u in t and …)$],
  [`NOT EXISTS (…)`], [$not exists u (…)$],
)

SQL never lets a variable range over "everything". Every variable is tied to a table in its `FROM`, so
every formula a query can write is safe. Codd's own calculus language, ALPHA, did the same: each tuple
variable was declared to range over one relation @codd1971.

Codd's theorem assumes both languages have the same comparisons. yabiir-sql has `=`, `<>`, `<`, `<=`,
`>`, `>=` and `BETWEEN`, and `AND`, `OR` and `NOT` to combine them, so every connective of the
calculus has a word. `NOT` in front of a comparison turns into the opposite comparison, so
`NOT year = 1982` is planned as `year <> 1982`.

== For all, three ways

SQL has ∃ and no ∀. The division of @ch-division, the makers with a computer from every wanted year, is
a ∀ in the calculus:

$ { c."maker" : & c in "computers" and forall w (w in "wanted" -> \
  & exists d (d in "computers" and d."maker" = c."maker" and d."year" = w."year")) } $

Logic gives the way around it: $forall w (P -> Q)$ is $not exists w (P and not Q)$. "Every wanted year
has a computer" is "no wanted year lacks one":

$ { c."maker" : & c in "computers" and not exists w (w in "wanted" and \
  & not exists d (d in "computers" and d."maker" = c."maker" and d."year" = w."year")) } $

That's @ch-division's double `NOT EXISTS`, word for word. Codd's reduction takes the other road from
the same formula. Step 5 turns the ∀ into a division, and the result is `DIVIDE BY`. So one formula
has three plans in this book, over the same eleven computers:#footnote[The program is
#repo("book/code/ch15/src/bin/forall.rs").]

#output(title: "$ forall DIR")[```
wanted = 1977, 1985
                           read  answer
NOT EXISTS, once per row    275  commodore
NOT EXISTS, planned          30  commodore
DIVIDE BY                    13  commodore

wanted empty
NOT EXISTS, once per row     11  apple, atari, commodore, sinclair
NOT EXISTS, planned          11  apple, atari, commodore, sinclair
DIVIDE BY                    11  apple, atari, commodore, sinclair

oldest
NOT EXISTS, once per row    132  apple-ii, pet
NOT EXISTS, planned          77  apple-ii, pet
```]

- *Once per row* is the formula read literally, as @ch-division runs it: for each `c`, every `w`, and
  for each `w` every `d`.
- *Planned* is @ch-semi-join's planner. It finds that the inner ∃ uses `c` and `w` only in equalities,
  so it builds that set once. It also finds that the middle one depends only on `c.maker`, so it runs
  once per maker.
- *`DIVIDE BY`* is the reduction's plan: the ∀ is one operator, and each table is read once.

All three agree, and with `wanted` empty they agree that every maker qualifies. A ∀ over an empty
range is true. That's why Codd's reduction ranges a universally quantified variable over its whole
universe and not only its relation, as step 3 above says. It's also why division by an empty relation
returns everything.

The last two lines are the oldest computer from the start of the chapter, now in SQL. The ∀ becomes
¬∃¬ the same way: "no computer `u` fails $t."year" <= u."year"$":

```sql
SELECT t.key FROM computers t WHERE NOT EXISTS
  (SELECT * FROM computers u WHERE NOT t.year <= u.year)
```

There are two oldest, from 1977. The subquery compares `t.year` with `<`, not `=`, so there's no set
to build and no key to look up. The planner can only remember the answer for each value of `t.year`:
six years, eleven computers each, and the eleven of `t`, 77 records against 132.

The 275 and the 13 are the gap Codd described. A user who writes the formula has said what they want.
The plan a system chooses for it decides what it costs. The calculus left the system free to choose,
and that freedom is what Selinger's optimizer, and every planner in this book, used.

== Where the planners sit

A database system that runs SQL turns the query into an algebra expression, a tree of operators. Then
it rewrites that tree into a cheaper one that returns the same answer. The planners of this book are
small cases of that step. @ch-sql's planner goes from what a query says to `get` and `scan`.
@ch-join's chooses a lookup or a merge for σ over ×. @ch-semi-join's turns an ∃ into a semi-join and a
¬∃ into an anti-join. Each one works by fixed rules, without comparing costs.

That's the difference: the calculus states the answer, and the algebra computes it.

#takeaways(
  [An algebra is a set of objects with closed operations; the relational algebra's objects are
   relations, and its expressions are recipes.],
  [A calculus is a system of logical formulas; the relational calculus defines an answer as the set of
   tuples that satisfy one.],
  ["For all" is one quantifier in the calculus, and a difference (or a division) in the algebra.],
  [Only safe formulas are queries; every algebra expression is safe.],
  [Codd's theorem: the algebra and the safe calculus are equally expressive.],
  [His reduction builds a product, selects, then turns each ∃ into a projection and each ∀ into a
   division.],
  [Codd preferred the calculus: it states what the user wants, leaves storage to the system, and is
   the starting point for optimizing the retrieval.],
  [SQL's `SELECT … FROM … WHERE` is a calculus formula, with `EXISTS` for ∃. Every variable ranges
   over a table, so every query is safe.],
  [SQL has no ∀ and writes it as ¬∃¬. The same formula ran here as 275, 30 and 13 records read,
   depending only on the plan.],
)

// chapter-status:begin
// stage: research-done
// revision: 5
// body: 48d5635b3309
// activity: 2026-11-22 | r1 | stage | yabiir | note | migrated from Incipient; prose incomplete
// activity: 2026-11-22 | r1 | stage | yabiir | note | research-done -> early-draft
// activity: 2026-11-23 | r1 | stage | yabiir | note | author: chapters nobody has reviewed are research-complete
// chapter-status:end
