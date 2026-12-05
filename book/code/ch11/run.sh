#!/bin/sh
# Fills three tables through `sql` and runs this chapter's joins: a lookup by key, a merge of two
# ordered scans, a sort-merge, a hash join, the method forced by --join, a maker that isn't there,
# a test moved below the product, the same join with more consoles, three tables in the order the
# planner chooses, and the costs.
# Usage (from the repository root): book/code/ch11/run.sh <empty-scratch-dir>
set -e
D="$1/store"
mkdir -p "$D"
cargo build -q --release --manifest-path book/code/ch11/Cargo.toml
B=book/code/ch11/target/release
q() { echo "\$ sql DIR \"$1\"${2:+ $2}${3:+ $3}"; $B/sql "$D" "$1" $2 $3; echo; }
q "CREATE TABLE computers (maker TEXT, year INTEGER)"
q "CREATE TABLE consoles (maker TEXT, year INTEGER)"
q "CREATE TABLE makers (since INTEGER)"
q "INSERT INTO computers VALUES ('apple-ii', 'apple', 1977)"
q "INSERT INTO computers VALUES ('atari-800', 'atari', 1979)"
q "INSERT INTO computers VALUES ('zx-spectrum', 'sinclair', 1982)"
q "INSERT INTO computers VALUES ('c64', 'commodore', 1982)"
q "INSERT INTO consoles VALUES ('atari-2600', 'atari', 1977)"
q "INSERT INTO consoles VALUES ('nes', 'nintendo', 1983)"
q "INSERT INTO consoles VALUES ('c64', 'commodore', 1990)"
q "INSERT INTO makers VALUES ('apple', 1976)"
q "INSERT INTO makers VALUES ('atari', 1972)"
q "INSERT INTO makers VALUES ('commodore', 1954)"
q "INSERT INTO makers VALUES ('nintendo', 1889)"
J="SELECT computers.key, makers.since FROM computers, makers WHERE computers.maker = makers.key"
q "$J"
q "$J" --sorted
q "$J" --join=merge
q "$J" --sorted --join=merge
q "$J" --sorted --join=product
q "SELECT computers.key, consoles.year FROM computers, consoles WHERE computers.key = consoles.key" --sorted
q "SELECT computers.key, consoles.key FROM computers, consoles WHERE computers.maker = consoles.maker" --sorted --join=merge
q "SELECT computers.key, consoles.key FROM computers, consoles WHERE computers.maker = consoles.maker" --sorted
q "SELECT computers.key, consoles.key FROM computers, consoles WHERE computers.maker = consoles.maker" --sorted --join=lookup
A="SELECT first.key, second.key FROM computers first, computers second WHERE first.maker = 'atari'"
q "$A" --sorted --join=product
q "$A" --sorted
for i in 0 1 2 3 4 5 6 7 8 9; do q "INSERT INTO consoles VALUES ('console-$i', 'nobody', 1990)"; done
q "SELECT computers.key, consoles.year FROM computers, consoles WHERE computers.key = consoles.key" --sorted
K="SELECT consoles.key, consoles.year, makers.since FROM consoles, computers, makers WHERE consoles.key = computers.key AND computers.maker = makers.key"
q "$K" --sorted
q "$K"
q "$K" --sorted --join=product
echo "\$ join-cost DIR"; $B/join-cost "$1/cost"
