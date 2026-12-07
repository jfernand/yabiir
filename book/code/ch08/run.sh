#!/bin/sh
# A secondary index's cost and benefit, a crash at every byte of an insert, the race on an update,
# an inverted index over yabiir's own source at v0.9.1, and an index the catalog records.
# Usage (from the repository root): book/code/ch08/run.sh <empty-scratch-dir>
set -e
cargo build -q --release --manifest-path book/code/ch08/Cargo.toml
B=book/code/ch08/target/release
echo "\$ index-times DIR"; $B/index-times "$1/times"; echo
echo "\$ index-crash DIR"; mkdir -p "$1/crash"; $B/index-crash "$1/crash"; echo
echo "\$ index-race DIR"; mkdir -p "$1/race"; $B/index-race "$1/race"; echo
mkdir -p "$1/src"
git archive v0.9.1 crates/yabiir/src | tar -x -C "$1/src"
echo "\$ inverted DIR crates/yabiir/src tombstone version"
$B/inverted "$1/inverted" "$1/src/crates/yabiir/src" tombstone version
echo
# The catalog records an index, and the planner uses it: 60 computers, two for each year.
D="$1/sql"
mkdir -p "$D"
q() { echo "\$ sql DIR \"$1\" --sorted"; $B/sql "$D" "$1" --sorted; echo; }
s() { $B/sql "$D" "$1" --sorted > /dev/null; }
s "CREATE TABLE computers (maker TEXT, year INTEGER)"
i=0
while [ $i -lt 60 ]; do
  s "INSERT INTO computers VALUES ('c$i', 'maker-$((i % 6))', $((1970 + i * 7 % 30)))"
  i=$((i + 1))
done
q "SELECT key, maker FROM computers WHERE year = 1982"
q "CREATE INDEX ON computers (year)"
q "SELECT attributes FROM tables WHERE key = 'computers'"
q "SELECT key, maker FROM computers WHERE year = 1982"
q "SELECT key FROM computers WHERE year BETWEEN 1980 AND 1981"
q "SELECT key FROM computers WHERE year >= 1990"
q "UPDATE computers SET year = year + 1 WHERE year = 1998"
q "DELETE FROM computers WHERE year = 1999"
q "DROP INDEX ON computers (year)"
q "SELECT attributes FROM tables WHERE key = 'computers'"
q "SELECT key, maker FROM computers WHERE year = 1982"
q "ALTER TABLE computers ADD price INTEGER DEFAULT 0 INDEXED"
q "UPDATE computers SET price = 595 WHERE key = 'c7'"
q "SELECT key, price FROM computers WHERE price > 0"
