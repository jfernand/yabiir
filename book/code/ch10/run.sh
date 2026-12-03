#!/bin/sh
# Fills two tables through `sql` and runs this chapter's products: every pair, the ambiguous key,
# qualified and renamed attributes, σ over ×, a table with itself, and what a product costs.
# Usage (from the repository root): book/code/ch10/run.sh <empty-scratch-dir>
set -e
D="$1/store"
mkdir -p "$D"
cargo build -q --release --manifest-path book/code/ch10/Cargo.toml
B=book/code/ch10/target/release
q() { echo "\$ sql DIR \"$1\"${2:+ $2}"; $B/sql "$D" "$1" $2; echo; }
q "CREATE TABLE computers (maker TEXT, year INTEGER)"
q "CREATE TABLE consoles (maker TEXT, year INTEGER)"
q "INSERT INTO computers VALUES ('apple-ii', 'apple', 1977)"
q "INSERT INTO computers VALUES ('atari-800', 'atari', 1979)"
q "INSERT INTO computers VALUES ('c64', 'commodore', 1982)"
q "INSERT INTO consoles VALUES ('atari-2600', 'atari', 1977)"
q "INSERT INTO consoles VALUES ('nes', 'nintendo', 1983)"
q "SELECT * FROM computers, consoles" --sorted
q "SELECT key FROM computers, consoles"
q "SELECT * FROM computers, computers"
q "SELECT computers.key, consoles.key FROM computers, consoles WHERE computers.maker = consoles.maker"
q "SELECT computers.key, consoles.key FROM computers, consoles WHERE computers.maker = consoles.maker" --sorted
q "SELECT computers.key, consoles.key FROM computers, consoles WHERE computers.maker = consoles.year"
q "SELECT older.key, newer.key FROM computers older, consoles AS newer WHERE older.year = newer.year" --sorted
q "SELECT first.key, second.key FROM computers first, computers second WHERE first.maker = 'atari'" --sorted
echo "\$ product-cost DIR"; $B/product-cost "$1/cost"
