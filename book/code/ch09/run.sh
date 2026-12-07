#!/bin/sh
# Fills two tables through `sql` and copies rows between them with INSERT … SELECT: the plan, the
# answer going in whole, the checks that refuse it, and a crash cut at every byte of a copy.
# Usage (from the repository root): book/code/ch09/run.sh <empty-scratch-dir>
set -e
D="$1/store"
mkdir -p "$D"
cargo build -q --release --manifest-path book/code/ch09/Cargo.toml
B=book/code/ch09/target/release
q() { echo "\$ sql DIR \"$1\"${2:+ $2}"; $B/sql "$D" "$1" $2; echo; }
q "CREATE TABLE computers (maker TEXT, year INTEGER)"
q "CREATE TABLE consoles (maker TEXT, year INTEGER)"
q "INSERT INTO computers VALUES ('apple-ii', 'apple', 1977)"
q "INSERT INTO computers VALUES ('atari-800', 'atari', 1979)"
q "INSERT INTO computers VALUES ('zx-spectrum', 'sinclair', 1982)"
q "INSERT INTO computers VALUES ('c64', 'commodore', 1982)"
q "INSERT INTO consoles VALUES ('atari-2600', 'atari', 1977)"
q "INSERT INTO consoles VALUES ('nes', 'nintendo', 1983)"
q "INSERT INTO consoles VALUES ('c64', 'commodore', 1990)"
q "CREATE TABLE classics (maker TEXT, year INTEGER)"
q "INSERT INTO classics SELECT * FROM computers WHERE year = 1982"
q "SELECT * FROM classics"
q "INSERT INTO classics SELECT * FROM consoles"
q "SELECT * FROM classics"
q "INSERT INTO classics SELECT * FROM consoles EXCEPT SELECT * FROM classics"
q "INSERT INTO classics SELECT * FROM consoles WHERE key = 'nes' UNION SELECT * FROM computers WHERE key = 'apple-ii'"
q "SELECT * FROM classics"
q "INSERT INTO classics SELECT * FROM classics"
q "CREATE TABLE makers (since INTEGER)"
q "INSERT INTO makers SELECT maker, year FROM consoles"
q "SELECT * FROM makers"
q "INSERT INTO makers SELECT year, maker FROM computers"
q "INSERT INTO makers (since, key) SELECT year, maker FROM computers WHERE key = 'zx-spectrum'"
q "INSERT INTO makers (key) SELECT maker FROM computers"
q "CREATE TABLE founded (since INTEGER DEFAULT 1900)"
q "INSERT INTO founded (key) SELECT maker FROM computers WHERE year < 1982"
q "INSERT INTO founded (key, since) VALUES ('ibm', 1911)"
q "SELECT * FROM founded"
echo "\$ insert-crash DIR"; $B/insert-crash "$1/crash"
