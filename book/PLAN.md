# Plan — *Append Only*

The book goes one step at a time. Each step adds one relational operator, or one piece of DML, and
the **smallest change to yabiir's API** that can run it, the way Chapter 0 runs `SELECT *` with
`open` and `fold` alone. Nothing arrives before something needs it: no tables before there are two
relations, no structured values before a query needs a second attribute, no index before a query is
too slow without one.

Scope is Codd's: the algebra of *Relational Completeness of Data Base Sublanguages* (1972) — union,
intersection, difference, Cartesian product, restriction, projection, join, division — plus the
calculus it is equivalent to, and set-at-a-time insert, update and delete. Set semantics throughout,
no `NULL` (Appendix A says why). What SQL added on top for commercial reasons is listed at the end, as
out of scope.

Open decisions are marked **Decision:**.

---

## The sequence: reads and writes, woven

*(Author's decision, 2026-11-21.)* There's no separate DML part. Each command arrives with the new
thing its implementation needs, next to the query that needs it: `INSERT` with attributes and domains,
`DELETE` and `UPDATE` once rows have fields, `INSERT … SELECT` with the second table, foreign keys with
the join. Step numbers are stable names (D1–D5 were the old DML part); the order below is the order of
the book.

Codd's rule for writes is the same as for reads: they're *set-at-a-time* — insert, update and delete
operate on relations, not on one record at a time (Rule 7 of his 1985 twelve rules, "high-level
insert, update, and delete"). The sequence starts one record at a time anyway, because that's what
the engine does, and reaches the set-at-a-time form at D2 and D4.

### 1. π — Projection *(Chapter 0, done)*

- **What:** keep some attributes of a relation, drop the rest. `SELECT value`.
- **Codd:** 1970 and 1972. Removes duplicate tuples: the result is a set.
- **yabiir needs:** `open`, `fold`.
- **Status:** Chapter 0 runs `SELECT *` ≡ π<sub>key,value</sub>(σ<sub>true</sub>(store)), and
  introduces σ alongside π, with the condition every row satisfies. The store is one table with fields
  `key` and `value`.
- **Decision:** the first projection that drops the key (`SELECT value`) is where duplicates first
  appear. Codd's π returns a set there; the book should implement that, not SQL's bag.

### 2. σ — Restriction (selection), on the key

- **What:** keep the tuples that satisfy a condition. `WHERE`. Codd called it *restriction*; textbooks
  say *selection* and write σ.
- **The step:** the first condition that drops rows, and the obvious one: `SELECT * WHERE key =
  'zx-spectrum'`. (σ<sub>true</sub> is already in Chapter 0.)
- **yabiir needs:** `get`. σ<sub>key = k</sub> is one keydir lookup instead of a fold over everything.
- **Status:** Chapter 1, *Selection by Key*, done (2026-11-11). It absorbed the old keydir chapter:
  the entry format, the keydir and hash indices, plus both translations measured on a million rows.

### 3. σ — Restriction, on ranges of the key

- **What:** `WHERE key BETWEEN 'a' AND 'c'`, `WHERE key LIKE 'zx-%'` (prefix), and the comparison
  operators < ≤ > ≥ on the key.
- **yabiir needs:** an ordered keydir and `scan(range)` — the `BTreeMap` change, `yabiir-btree`.
- **Old material:** the current Chapter 2 (sorted indices, range scans) belongs here.
- **Status:** yabiir 0.6.0 has the ordered keydir (`KeyOrder::Sorted`) and `Engine::scan`, and 0.9
  `Engine::scan_page` (a page of a range, either direction);
  Chapter 2 (sorted indices) explains it, and Chapter 3 ("From SQL to get/scan") parses
  `BETWEEN` and plans it as a range scan.

### 3a. From SQL to get/scan *(Chapter 3, incipient)*

- **What:** what happens between the text of a query and the calls on the store: parse → AST →
  plan → execute. Parsing waved at; the tree, a rule-based planner and a push executor walked
  through, with `EXPLAIN`-style plans from real runs.
- **yabiir needs:** the `yabiir-sql` crate: `parse`, `Select`, `plan`, `Plan`, `execute`.
  Grows with each step: every new piece of grammar adds AST variants, plan operators and rules.

### 4. Values with attributes — the record gets structure

Not an operator, but π and σ need it to mean anything beyond one value.

- **What:** a value holds several attributes — (key, name, maker, year, price) — so `SELECT maker,
  year` is a real projection and `WHERE year = 1982` is a restriction on something other than the key.
- **Codd:** *domains*: every attribute draws its values from a named domain (a type). This is where
  domains come in, and where a value that doesn't fit its domain is rejected.
- **yabiir needs:** a value encoding — a codec in a layer above the engine; the engine is unchanged.
  This is the "turn the value into a record" question, answered at the point the book needs it.
- σ on a non-key attribute is a full `fold` again. That's deliberate: it sets up step 10.
- **Status:** Chapter 4, *Attributes and INSERT*, drafted (2026-11-21), with D1. `yabiir-sql`'s `table`
  module has the schema, the codec, the parser, the planner and `INSERT`; the schema is given by the
  program, and the catalog arrives with the second table (step 5).

### D1. `INSERT` — one tuple

- `INSERT INTO computers VALUES ('amiga', 'commodore', 1985)`.
- **The point:** `INSERT` and `put` are not the same. `put` overwrites; `INSERT` must *fail* if the key
  exists — the primary key is the identity of the tuple, and a relation can't hold two with the same
  key (*entity integrity*, Codd).
- **yabiir needs:** an insert-if-absent. yabiir 0.9 has it: a `write_batch` of
  `Op::Check { cond: Cond::Absent }` and the `Op::Put`. The book shows first why `get` then `put`
  races, then the batch that doesn't.
- **Status:** in Chapter 4, because a row with attributes needs something that writes it. The race is
  measured (`book/code/ch04/src/bin/insert-race.rs`).

### D2. `DELETE` — by key, then by condition

- `DELETE FROM store WHERE key = 'c64'` → one tombstone.
- `DELETE FROM store WHERE year = 1982` → σ, then one tombstone per match, in one batch: the first
  set-at-a-time write.
- **yabiir needs:** `delete`, and `write_batch` with `Cond::Version` on each match, so a crash can't
  leave the statement half done and a row changed after the scan isn't removed. Where the space goes
  is `merge`.
- **Status:** Chapter 5, *DELETE*, drafted (2026-11-22). The crash and the race are measured
  (`book/code/ch05/`). It stays with `=` and `BETWEEN`; other comparisons wait until a chapter needs them.

### D3. `UPDATE` — non-key attributes, then the key

- `UPDATE computers SET price = 299 WHERE key = 'c64'` → read, modify, append a new version.
- On an append-only store, every update is a new record and the old one is garbage until `merge`.
- Updating the **key** is a delete plus an insert, and the book says so: the key is the identity.
- **Status:** Chapter 6, *UPDATE*, drafted (2026-11-22), with assignments from a literal or
  `field + integer`, and since 2026-12-05 any expression (see *Expressions* below). The lost update and the crash during a change of key are measured
  (`book/code/ch06/`).
- **The race:** two concurrent read-modify-writes lose one update. The fix is a compare-and-put:
  read with `get_versioned`, write a batch with `Cond::Version(v)` on the key, retry if the check
  fails (yabiir 0.9). It's the smallest transaction-shaped thing the book needs; multi-statement
  transactions are out of this plan's scope.

### 5. ∪ ∩ − — Union, intersection, difference

- **What:** two relations with the same attributes (*union-compatible*), combined as sets. `UNION`,
  `INTERSECT`, `EXCEPT`.
- **The step:** this is the first operator that needs **two relations**, so it's where *tables*,
  `FROM`, `CREATE TABLE` and the **catalog** enter the book.
- **Tables:** one store, with a table id in front of every key.
- **The catalog** *(author's decision, 2026-11-22)*: one more table in the same store, with a reserved
  id, holding each table's name, id, attributes and domains. `FROM` resolves a name through it, and rows
  are decoded with the schema it records, so a program can no longer bring the wrong one. The database
  describes itself with its own tables (Rule 4 of Codd's 1985 twelve rules). `CREATE TABLE` is a
  `write_batch`: `Cond::Absent` on the name, and a version check on the counter that hands out ids.
  No `ALTER TABLE` and no migrations.
- **`DROP TABLE`** (added 2026-12-05): one batch deletes the catalog row with a version check, then
  the rows and index entries go in unchecked pages; ids are never reused, so leftovers are garbage
  nobody reads. Refused while another table's foreign key references the table. `CREATE TABLE …
  REFERENCES t` rewrites `t`'s catalog row with a version check, so a concurrent drop can't miss the
  new reference (tested by a race; without the rewrite it fails on the first round).
- **yabiir needs:** two ordered scans, merged in one pass: union, intersection and difference of two
  sorted key streams are three variations of the same merge loop.
- **Note:** `UNION` is the set operator. `UNION ALL` is SQL's bag version: added later (2026-12-05) as a
  concatenation, because the chapter's todo asked for it, with a pointer to Appendix A.
- **Status:** Chapter 7, *Tables and the Catalog*, drafted (2026-12-02). `yabiir-sql`'s `catalog`
  module stores rows at `(table id, key)`, keeps the catalog as table 0 (`tables`, attributes stored
  as text, as SQLite's `sqlite_schema` keeps `CREATE` text), and merges two sorted sides for the set
  operators, skipping the sort when a sorted store already gives key order. The race between
  concurrent `CREATE TABLE`s is measured (`book/code/ch07/`).
  Later (2026-12-05): `Query` is a tree. `INTERSECT` binds tighter than `UNION`/`EXCEPT`, left to
  right within a level; `DIVIDE BY` tightest, between two `SELECT`s. A merge's answer feeds another
  merge without a sort.

### D4. Set-at-a-time `INSERT … SELECT`

- `INSERT INTO classics SELECT … FROM computers WHERE year < 1983` — relational assignment: the
  result of a query, inserted as a relation. Closes the loop back to Part 1.
- **Status:** Chapter 9, *INSERT … SELECT*, drafted (2026-12-03). `catalog::Database::insert_rows`
  runs the query to the end, then writes its answer as one batch with an `Absent` check per key, so a
  duplicate refuses every row and a crash leaves all or none (measured, `book/code/ch09/`). The chapter
  uses `year = 1982`, written before `<` existed.
  Later (2026-12-05): `INSERT INTO t (attributes) query`, a `Reorder` node in the plan; the list has to
  name every attribute, the key too, since there's no NULL or default.
  Later (2026-12-05): the batch also checks every row the query read (noted in `Extent` with its
  value, including rows a test dropped): re-read with its version, a changed value re-runs the query,
  otherwise `Version` (or `Absent` for an empty `get`) goes first in the batch. Phantoms in scanned
  ranges aren't caught, and an empty answer writes nothing and checks nothing.

### 10. Secondary indices

Not an operator: the fix for step 4's slow σ on non-key attributes.

- **yabiir needs:** an index table per indexed attribute, maintained on every write — in the same
  `write_batch` as the record (0.9), so a crash can't separate them.
- **Status:** Chapter 8 drafted (2026-11-22), and moved after tables (2026-12-03). `yabiir-sql`'s `index` module keeps a table and its
  indices in one sorted store, on composite keys (`key` module), and the costs are measured. The
  planner doesn't choose an index yet.
- **Placement:** after D2, D3 and tables: an index is one more table, and it has to be maintained on
  insert, update and delete. It's Chapter 8, after tables and the set operators.
- **The catalog records indices** (2026-12-05): `CREATE INDEX ON t (a)` (and `a … INDEXED` in
  `CREATE TABLE`) adds a word to the table's catalog text (`indexed`, or `indexing` while built).
  Entries share the foreign-key layout `(−1 − id, attribute, value, key)`. Built online in three
  steps (mark `indexing`; per-row version-checked entry pages; mark `indexed`), made safe by every
  write checking its table's catalog row version and re-planning on `CatalogChanged`. The planner
  uses a complete declared index in a sorted store for a literal `=`/range test when entries × 3
  (counted in the keydir) < the table's rows, in single-table queries and below joins. Later:
  `DROP INDEX` and DELETE/UPDATE through an index; a foreign key's entries are read like an index's.

### 6. × — Cartesian product, and ρ — rename

- **What:** every tuple of one relation paired with every tuple of another. `FROM a, b`.
- **ρ:** both relations have a `key`; the product needs them told apart. Rename isn't in Codd's 1972
  algebra (he addressed attributes by position and domain); textbooks added ρ for exactly this. It
  appears here as a footnote-sized tool, not a section of its own.
- **yabiir needs:** a fold nested inside a fold. Deliberately expensive, as the motivation for join.
- **Status:** Chapter 10, *Cartesian Product*, drafted (2026-12-03). `FROM a, b [AS x]`, qualified
  names, and `WHERE a.x = b.y` in `catalog`; the plan is nested folds, σ and π on top, with no push-down
  yet. The cost (`n + n²` records sorted, about twice that hashed) is measured in `book/code/ch10/`.

### 7. ⋈ — Join

- **What:** σ applied to ×, written as one operator: θ-join (any condition), equi-join (equality), and
  natural join (equality on the attributes the two relations share).
- **The step:** a second relation keyed by the same thing, or by a value of the first — `makers`
  keyed by maker name, joined on the `maker` attribute of `computers`. That's a foreign key, named
  but not enforced until step D5 (Chapter 12).
- **yabiir needs:** nothing new: an index nested-loop join is a `fold` over one side and a `get` on the
  other; a merge join is two ordered scans. The book measures both against step 6's product.
- **Status:** Chapter 11, *Joins*, drafted (2026-12-03). `catalog` plans an equality between two
  tables as a lookup join (the other side's key), a merge join (no sort when both are keys in a
  sorted store), or a sort-merge, by fixed rules; `Database::with_join` forces one. Measured against
  the product in `book/code/ch11/` (a short run, not a campaign: n ≤ 10,000, product only at 1,000).
  Later (2026-12-04): a test of one table against a literal is pushed into its leaf, below the
  product (Chapter 10's todo); `--join=product` means the plan as written.
  Later (2026-12-05): every such test moves down, the key's first as the leaf's condition, the rest as
  `Filter` nodes over it.

### D5. Integrity constraints — foreign keys

  Later (2026-12-05): three tables or more are joined in a left-deep order chosen by System R's
  dynamic programming over subsets. Each step is a lookup (equality on the new table's key) or a
  hash join (smaller side built), or a product with no equality; fewer products always win. Cost =
  records read (a get as two) + rows hashed + rows probed; row estimates use System R's guesses
  (key test 1 row, other = a tenth, else a third; non-key equality 1/larger table). No merge steps
  and no bushy trees. `--join` still applies only to two tables; with it, three or more are nested
  folds.
- **Domains** (step 4) and the **primary key** (D1) are enforced from Chapter 4, where they arrive; `UPDATE`
  checks domains too (D3).
- **Foreign keys** (*referential integrity*, Codd): `computers.maker` must name a key of `makers`;
  inserting an unknown maker, or deleting a maker that's still referenced, fails.
- **Decision:** without `NULL`, a foreign key can't be "unknown", so every tuple must reference
  something real. That's the Codd-without-nulls position, and it's the consistent one for this book.
- **Status:** Chapter 12, *Foreign Keys*, drafted (2026-12-03). `CREATE TABLE … (a TEXT REFERENCES t)`
  is stored in the catalog's row. Inserts and updates hold the row they name, deletes and key changes
  scan the catalog and every referencing table; all checks go in the statement's batch. The insert
  *touches* the referenced row (rewrites it under a version check), because an `Exists` check loses a
  race to a delete: measured in `book/code/ch12/` (416 of 1,000 rounds dangling with `Exists`, 0 with
  the touch, 37 bytes more per insert). No cascade, no self-reference.
  Later (2026-12-04): each foreign key has an index, entries `(-1 - table id, attribute, value, key)`
  written in the row's batch. In a sorted store a delete checks the first entry of one range (about
  20 µs from 1,000 to 100,000 rows, against 7.7 ms by scan at 10,000); a hashed store still scans.
  44 bytes more per insert.
  Later (2026-12-05): a table can reference itself. A row may name itself (the first row has to,
  without NULL); a row named only by itself can be deleted; two rows that name each other can't. A
  touch is left out for any row the batch writes (it put back the old value of a row the same
  `UPDATE` changed), so an `INSERT … SELECT` of rows that name each other goes in.
  Later (2026-12-05): `REFERENCES t ON DELETE CASCADE`, in the catalog's text. A delete takes the
  rows that name it through a cascading key, recursively, in its batch, each under a version check;
  a non-cascading key on the way refuses the delete. `Deleted.cascaded` counts them. No
  `ON UPDATE CASCADE`.
  Later (2026-12-04): in a sorted store the planner chooses lookup or merge, for joins and
  semi-joins, by records read, from exact row counts (`Engine::count`, a walk of the keydir that
  reads no record). A `get` counts as 2 records, a sort as 1 per row. No plan in the book changes;
  Chapter 11 shows a join turning to a lookup when ten consoles are added (5 records against 17).
  Later (2026-12-04): hash join (`Join::Hash`, `--join=hash`): the smaller side into a hash table,
  the other read once in its order. The planner takes it for an equality with no key in a hashed
  store, and by cost in a sorted one (both tables plus the smaller); Chapter 11's sort-merge example
  is now a hash join, and `join-cost` measures it.

### 8. ÷ — Division

- **What:** the "for all" query: the makers that sold a computer in *every* year of a given set.
- **Codd:** in the 1972 algebra, because without it the algebra can't say "for all" directly.
- **SQL:** has no `DIVIDE`; it's written with a double `NOT EXISTS`, and the book shows both.
- **yabiir needs:** nothing new; it's built from the operators above.
- **Status:** Chapter 13, *Division*, drafted (2026-12-04). `catalog` has `AND` in `WHERE`,
  `[NOT] EXISTS` subqueries that name the rows around them (run once per row, to the end), and a
  non-SQL `DIVIDE BY` between two queries (sort, then one pass over the groups). Measured in
  `book/code/ch13/`: at 366 rows, 368 records for `DIVIDE BY` against 269,010 for the double
  `NOT EXISTS`. `[NOT] IN (subquery)` (2026-12-05) is `[NOT] EXISTS` with the equality added, so
  Chapter 14's planner takes it too; `IN (literals)` is `OR`. A subquery in `FROM` (2026-12-05):
  `(query) [AS] name`, planned on its own (not correlated, no LATERAL), attributes named without the
  table prefix (repeats refused, no column-alias list). Its rows have no key, so no `get` reads it, no
  push-down into it, and it's never taken as key-ordered; its row count for costs is a guess from its
  tables' counts. The algebra's ÷ runs as written in Chapter 13 (41 records).
- **Then:** Chapter 14, *Semi-joins and Anti-joins*, drafted (2026-12-04). An `EXISTS` whose only
  tests on the rows around it are equalities runs as a lookup (the subquery's key) or once into a hash
  set; anything else still runs per row. `--join=product` turns it off, and Chapter 13's programs are
  pinned to that. Measured in `book/code/ch14/`: division by double `NOT EXISTS` at 366 rows reads
  1,464 records instead of 269,010.
- **Then (2026-12-04):** Chapter 14's todos. The planner finds every attribute of the rows around a
  subquery that it names, at any depth; a correlated subquery runs once per value of those and the
  answer is remembered for the statement. A test that names only the row around a subquery moves out
  of it. key = key in a sorted store is a merge semi-join (Chapter 11's rule). Division by double
  `NOT EXISTS` now reads 932 records at 366 rows.
  Later (2026-12-05): the grouped correlated subquery, for division. A subquery whose only test
  (besides its own) is a `NOT EXISTS` run as a hash anti-join tied to its rows and to the row around
  is planned as `Semi::Divide`: the subquery's values into a set, the inner's values grouped by the
  outer attributes, both once; a row passes when its group has every value (or the set is empty).
  734 records at 366 rows. Only that shape; other correlated subqueries still run once per value.

### 9. The relational calculus

- **What:** the same queries said declaratively — "the tuples *t* such that …" — instead of as a
  sequence of operators. Codd's 1972 theorem: the algebra and the calculus are equally expressive
  (*relational completeness*).
- **Why here:** SQL's `SELECT … FROM … WHERE` reads like the calculus and runs like the algebra. Once
  the reader has built every operator, this chapter shows the translation from one to the other —
  which is what a query planner does.
- **Status:** Appendix B, *Algebra and Calculus*, promoted to Chapter 15 (2026-12-04), code moved to
  `book/code/ch15/`. Extended with yabiir-sql's queries as tuple calculus (`FROM` variables,
  `EXISTS` as ∃, safety by range), what it can't write (`OR`, `NOT` on a comparison, `<`), and the
  division formula run three ways: double `NOT EXISTS` per row (275 records), planned (30), `DIVIDE BY`
  (13).
- **Then (2026-12-04):** `<>`, `<`, `<=`, `>`, `>=`, `NOT BETWEEN`, `NOT` and `OR` in `catalog`
  (and `<`… in single-table `WHERE`s, which `DELETE` and `UPDATE` share). `NOT` on a comparison is
  planned as the opposite comparison. Chapter 15 now writes the oldest computer as SQL (132 records
  per row, 77 planned, memoized per `t.year`); the todos of Chapters 5 and 15 on comparisons are done.

---

## Out of scope

Kept out because they aren't part of Codd's model, or contradict it:

- Bags: `UNION ALL`, `SELECT` without set semantics as the default, multiset aggregates.
- `NULL`, three-valued logic, and everything that exists only to cope with them: outer joins,
  `COALESCE`, `IS [NOT] NULL`, `NULLS FIRST`.
- `ORDER BY`, `LIMIT`/`FETCH FIRST`, `OFFSET`: a relation has no order. The book can mention that
  results get *presented* sorted, as an output step after the algebra.
- `MERGE`, upsert dialects, sequences and identity columns, triggers, stored procedures, window
  functions, recursive queries.

**Decision:** aggregates (`COUNT`, `SUM`, `GROUP BY`). They aren't in the 1972 algebra, but they're
basic enough that a reader will ask. Options: leave them out; or add one short step after division as
an extension, with grouping defined over sets so it doesn't smuggle bags back in.

---

## yabiir's API, step by step

| Step | Query or statement | New in the API |
| --- | --- | --- |
| 1 | `SELECT *` (π) | `open`, `fold` |
| 2 | `WHERE key = k` (σ) | `get` |
| 3 | `WHERE key BETWEEN …` (σ) | ordered keydir, `scan` |
| 3a | text → tree → plan | `yabiir-sql` crate: parser, AST, planner, executor; `Engine::key_order` |
| 4 | attributes in values | value codec (layer above the engine) |
| D1 | `INSERT` | `put`; insert-if-absent as `write_batch` with `Cond::Absent` (0.9) |
| D2 | `DELETE` | one `write_batch` of `Op::Delete`, each with `Cond::Version` (0.9) |
| D3 | `UPDATE` | read-modify-write: `get_versioned`, then `write_batch` with `Cond::Version` (0.9) |
| 5 | `CREATE TABLE`, `UNION` / `INTERSECT` / `EXCEPT` | tables (key prefix); catalog as a table; merge of two scans |
| 10 | faster σ on attributes | index tables, maintained in one `write_batch` with the record (0.9) |
| 6–8 | ×, ⋈, ÷ | nothing new |

## Benchmarks on a quiet machine (2026-12-05)

- Ch02 `ordered-maps`: B-tree 765/619/2176 ns (insert/get/scan 100), crossbeam skip list
  1630/1676/12123, sorted vector 274 (bulk sort)/953/1286; a vector kept sorted costs 35 µs per
  insert at 100k keys.
- Ch04 `decode-cost`: read 608 ns/row, read+decode 651, query 787, decode alone 43.
- Ch05 `merge-cost`: 72 ms with nothing dead (100k live rows), +2.6 ms per dead MB; 10 MB/s back at
  10% dead, 261 at 90%.
- Ch12 `touch-conflicts`: one shared maker with the touch stays at ~142k inserts/s with 0.87
  retries/insert at 8 writers; existence check reaches ~210k. Retries counted by the hidden
  `table::retries()`.

## Schema changes (2026-12-05)

- `ALTER TABLE t ADD a domain DEFAULT lit | DROP a | RENAME a TO b | ALTER a TYPE domain [REWRITE]`.
  Lazy by default: attributes get stable ids, the catalog records `layout n` and `was m (id domain, …)`
  for earlier layouts, and a row written after the first change starts `fe` + u32 layout. Old rows read
  through their layout (defaults for missing ids, conversion for changed domains). `REWRITE` re-encodes
  rows in earlier layouts page by page with version checks, then drops the `was` clauses. Index entries
  are named by attribute id. `RENAME TO` moves the catalog row and rewrites tables referencing it (2026-12-07).
  `ADD … DEFAULT d INDEXED` and `ADD … DEFAULT d REFERENCES t [ON DELETE CASCADE]` mark the attribute
  `indexing` in the catalog batch (a foreign key also checks that `d` names a row of `t`, and touches
  `t`'s catalog row), then build entries as `CREATE INDEX` does; until then deletes find referencing
  rows by a scan. A foreign key added to an empty table needn't name a row with its default: the
  ALTER marks the table `altering` (inserts wait), counts again, and the batch checks the marked
  version and drops the mark (2026-12-09, Chapter 12). TYPE of an indexed attribute takes the index out in its catalog batch, deletes the
  entries, and builds them again in the new domain (2026-12-08, Chapter 8); a foreign key's is refused.
- `CREATE TABLE` takes `DEFAULT literal` (not on the key); `INSERT INTO t (attributes) VALUES …` and
  `… SELECT` fill the attributes left out from their defaults (2026-12-07, Chapter 9).


## Expressions (2026-12-05)

- `crates/yabiir-sql/src/expr.rs`: `+ - * / %`, `||`, `length upper lower trim substr replace abs`,
  `CAST(e AS domain)`, `CASE WHEN … THEN … ELSE … END`; tests with `= <> < <= > >=`, `[NOT] BETWEEN`,
  `AND`, `OR`, `NOT`. Bound to attribute positions with every domain checked before a row is read;
  arithmetic is checked, and division by zero or overflow stops the statement (there's no `NULL`).
- Used by `UPDATE … SET`, `INSERT … VALUES` (constants only), and every `WHERE`: the store layer's
  `SELECT`/`DELETE`/`UPDATE` plan rows by the first attribute-vs-literal conjunct and put the rest in a
  `Filter` over it; the SQL layer has `Filter::Expr`. Chapter 6, *Expressions*.
- Computed columns in the select list, named by `AS` or by the expression as written, in both
  layers (`Plan::Compute`, `ProductPlan::compute`). An `IN` subquery
  can return a computed column: the test compares it with the attribute around it (`Filter::Expr`).

## Typed tables (2026-12-16)

Appendix B, *Typed Tables*, covers `yabiir-tables`: tables declared in Rust (`TableDef`, fixed `u16`
ids), the tagless key encoding with its `00 01` string terminator, per-value codecs with lz4, atomic
batches across tables, the schema record and the open-time check (mismatches, retired ids), the lock,
and the `yabiir-tables` inspector. Chapter 2's "Tables as key ranges" points to it. Every output is
from `book/code/appB/run.sh`. Not reviewed by the author.
