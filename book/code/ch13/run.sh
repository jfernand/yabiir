#!/bin/sh
# Fills two tables through `sql` and runs this chapter's divisions: DIVIDE BY, the double NOT EXISTS
# of SQL, the subqueries and AND they're built from, IN and NOT IN, the algebra's expression with
# subqueries in FROM, an empty divisor, and the costs.
# Usage (from the repository root): book/code/ch13/run.sh <empty-scratch-dir>
set -e
D="$1/store"
mkdir -p "$D"
cargo build -q --release --manifest-path book/code/ch13/Cargo.toml
B=book/code/ch13/target/release
q() { echo "\$ sql DIR \"$1\"${2:+ $2}"; $B/sql "$D" "$1" $2; echo; }
s() { $B/sql "$D" "$1" > /dev/null; }
s "CREATE TABLE computers (maker TEXT, year INTEGER)"
s "CREATE TABLE wanted (year INTEGER)"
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
q "SELECT maker, year FROM computers" --sorted
q "SELECT * FROM wanted" --sorted
q "SELECT maker, year FROM computers DIVIDE BY SELECT year FROM wanted" --sorted
q "SELECT maker FROM computers DIVIDE BY SELECT year FROM wanted"
q "SELECT key FROM computers WHERE maker = 'atari' AND year = 1979" --sorted
q "SELECT c.key FROM computers c WHERE EXISTS (SELECT * FROM computers d WHERE d.maker = c.maker AND d.year = 1985)" --sorted
N="SELECT DISTINCT c.maker FROM computers c WHERE NOT EXISTS (SELECT * FROM wanted w WHERE NOT EXISTS (SELECT * FROM computers d WHERE d.maker = c.maker AND d.year = w.year))"
q "$N" --sorted
q "SELECT key FROM computers WHERE year IN (SELECT year FROM wanted)" --sorted
q "SELECT key FROM computers WHERE year IN (1977, 1985)" --sorted
q "SELECT DISTINCT c.maker FROM computers c WHERE NOT EXISTS (SELECT * FROM wanted w WHERE w.year NOT IN (SELECT d.year FROM computers d WHERE d.maker = c.maker))" --sorted
q "SELECT maker FROM computers EXCEPT SELECT missing.maker FROM (SELECT m.maker, w.year FROM (SELECT DISTINCT maker FROM computers) m, wanted w EXCEPT SELECT maker, year FROM computers) missing" --sorted
s "DELETE FROM wanted WHERE key = 'first'"
s "DELETE FROM wanted WHERE key = 'last'"
q "SELECT maker, year FROM computers DIVIDE BY SELECT year FROM wanted" --sorted
q "$N" --sorted
echo "\$ division-cost DIR"; $B/division-cost "$1/cost"
