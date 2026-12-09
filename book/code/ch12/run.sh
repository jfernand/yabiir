#!/bin/sh
# Creates a table with a foreign key through `sql`, and runs this chapter's statements: rows that
# name a maker that isn't there, deletes and updates of a maker that's still named, the join of
# Chapter 11 with nothing left out, a table that references itself, ON DELETE CASCADE, the race between an insert and a delete, and what a delete
# of a maker costs with the index of computers.maker and without it.
# Usage (from the repository root): book/code/ch12/run.sh <empty-scratch-dir>
set -e
D="$1/store"
mkdir -p "$D"
cargo build -q --release --manifest-path book/code/ch12/Cargo.toml
B=book/code/ch12/target/release
q() { echo "\$ sql DIR \"$1\"${2:+ $2}"; $B/sql "$D" "$1" $2; echo; }
q "CREATE TABLE makers (since INTEGER)"
q "CREATE TABLE computers (maker TEXT REFERENCES makers, year INTEGER)"
q "SELECT * FROM tables"
q "CREATE TABLE games (maker INTEGER REFERENCES makers)"
q "CREATE TABLE games (maker TEXT REFERENCES publishers)"
q "INSERT INTO makers VALUES ('apple', 1976)"
q "INSERT INTO makers VALUES ('atari', 1972)"
q "INSERT INTO makers VALUES ('commodore', 1954)"
q "INSERT INTO computers VALUES ('apple-ii', 'apple', 1977)"
q "INSERT INTO computers VALUES ('atari-800', 'atari', 1979)"
q "INSERT INTO computers VALUES ('c64', 'commodore', 1982)"
q "INSERT INTO computers VALUES ('zx-spectrum', 'sinclair', 1982)"
q "UPDATE computers SET maker = 'sinclair' WHERE key = 'c64'"
q "DELETE FROM makers WHERE key = 'commodore'"
q "UPDATE makers SET key = 'cbm' WHERE key = 'commodore'"
q "UPDATE makers SET since = 1955 WHERE key = 'commodore'"
q "CREATE TABLE wanted (maker TEXT, year INTEGER)"
q "INSERT INTO wanted VALUES ('pet', 'commodore', 1977)"
q "INSERT INTO wanted VALUES ('bbc-micro', 'acorn', 1981)"
q "INSERT INTO computers SELECT * FROM wanted"
q "SELECT key FROM computers"
q "INSERT INTO makers VALUES ('sinclair', 1961)"
q "INSERT INTO computers VALUES ('zx-spectrum', 'sinclair', 1982)"
q "SELECT computers.key, makers.since FROM computers, makers WHERE computers.maker = makers.key" --sorted
q "DELETE FROM computers WHERE key = 'atari-800'"
q "DELETE FROM makers WHERE key = 'atari'"
q "CREATE TABLE models (follows TEXT REFERENCES models)"
q "INSERT INTO models VALUES ('apple-i', 'apple-i')"
q "INSERT INTO models VALUES ('apple-ii', 'apple-i')"
q "INSERT INTO models VALUES ('apple-iii', 'apple-ii')"
q "INSERT INTO models VALUES ('lisa', 'apple-iv')"
q "DELETE FROM models WHERE key = 'apple-i'"
q "DELETE FROM models WHERE key = 'apple-iii'"
q "DELETE FROM models WHERE key = 'apple-ii'"
q "DELETE FROM models WHERE key = 'apple-i'"
q "INSERT INTO models VALUES ('pet', 'pet')"
q "INSERT INTO models VALUES ('vic-20', 'pet')"
q "UPDATE models SET follows = 'vic-20' WHERE key = 'pet'"
q "DELETE FROM models WHERE key = 'pet'"
q "DELETE FROM models WHERE key = 'vic-20'"
q "CREATE TABLE ports (computer TEXT REFERENCES computers ON DELETE CASCADE, name TEXT)"
q "INSERT INTO ports VALUES ('c64-user', 'c64', 'user port')"
q "INSERT INTO ports VALUES ('c64-cartridge', 'c64', 'cartridge port')"
q "SELECT * FROM tables" --sorted
q "DELETE FROM computers WHERE key = 'c64'"
q "SELECT key FROM ports"
q "ALTER TABLE wanted ADD made_by TEXT DEFAULT 'acorn' REFERENCES makers"
q "ALTER TABLE wanted ADD made_by TEXT DEFAULT 'commodore' REFERENCES makers"
q "DELETE FROM makers WHERE key = 'commodore'"
q "CREATE TABLE orders (year INTEGER)"
q "ALTER TABLE orders ADD made_by TEXT DEFAULT 'none' REFERENCES makers"
q "INSERT INTO orders (key, year) VALUES ('o-1', 1982)"
q "INSERT INTO orders VALUES ('o-2', 1982, 'apple')"
echo "\$ reference-race DIR"; $B/reference-race "$1/race"
echo
echo "\$ delete-cost DIR"; $B/delete-cost "$1/delete-cost"
echo
echo "\$ touch-conflicts DIR"; $B/touch-conflicts "$1/touch"
