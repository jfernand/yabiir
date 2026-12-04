#!/bin/sh
# Fills three tables through `sql` and runs this chapter's subqueries, each as the planner chooses
# and once per row (--join=product): a lookup and a merge semi-join, a hash anti-join and semi-join,
# the division of Chapter 13, a test moved out of a subquery, and the costs.
# Usage (from the repository root): book/code/ch14/run.sh <empty-scratch-dir>
set -e
D="$1/store"
mkdir -p "$D"
cargo build -q --release --manifest-path book/code/ch14/Cargo.toml
B=book/code/ch14/target/release
q() { echo "\$ sql DIR \"$1\"${2:+ $2}${3:+ $3}"; $B/sql "$D" "$1" $2 $3; echo; }
s() { $B/sql "$D" "$1" > /dev/null; }
s "CREATE TABLE computers (maker TEXT, year INTEGER)"
s "CREATE TABLE wanted (year INTEGER)"
s "CREATE TABLE consoles (maker TEXT, year INTEGER)"
s "INSERT INTO computers VALUES ('apple-ii', 'apple', 1977)"
s "INSERT INTO computers VALUES ('apple-iii', 'apple', 1980)"
s "INSERT INTO computers VALUES ('mac', 'apple', 1984)"
s "INSERT INTO computers VALUES ('atari-400', 'atari', 1979)"
s "INSERT INTO computers VALUES ('atari-800', 'atari', 1979)"
s "INSERT INTO computers VALUES ('atari-st', 'atari', 1985)"
s "INSERT INTO computers VALUES ('pet', 'commodore', 1977)"
s "INSERT INTO computers VALUES ('c64', 'commodore', 1982)"
s "INSERT INTO computers VALUES ('amiga', 'commodore', 1985)"
s "INSERT INTO computers VALUES ('zx-spectrum', 'sinclair', 1982)"
s "INSERT INTO computers VALUES ('ql', 'sinclair', 1984)"
s "INSERT INTO wanted VALUES ('first', 1977)"
s "INSERT INTO wanted VALUES ('last', 1985)"
s "INSERT INTO consoles VALUES ('atari-2600', 'atari', 1977)"
s "INSERT INTO consoles VALUES ('c64', 'commodore', 1990)"
s "INSERT INTO consoles VALUES ('nes', 'nintendo', 1983)"
K="SELECT c.key FROM computers c WHERE EXISTS (SELECT * FROM consoles k WHERE k.key = c.key)"
q "$K" --sorted --join=product
q "$K" --sorted --join=lookup
q "$K" --sorted
q "SELECT c.key FROM computers c WHERE NOT EXISTS (SELECT * FROM consoles k WHERE k.maker = c.maker)" --sorted
Y="SELECT c.key FROM computers c WHERE EXISTS (SELECT * FROM computers d WHERE d.maker = c.maker AND d.year = 1985)"
q "$Y" --sorted
N="SELECT DISTINCT c.maker FROM computers c WHERE NOT EXISTS (SELECT * FROM wanted w WHERE NOT EXISTS (SELECT * FROM computers d WHERE d.maker = c.maker AND d.year = w.year))"
q "$N" --sorted
q "SELECT c.key FROM computers c WHERE EXISTS (SELECT * FROM consoles k WHERE k.maker = c.maker AND c.year = 1979)" --sorted
echo "\$ semi-cost DIR"; $B/semi-cost "$1/cost"
