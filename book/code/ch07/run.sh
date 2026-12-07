#!/bin/sh
# Creates two tables through `sql`, fills them, and runs this chapter's statements: the catalog,
# the bytes of a CREATE TABLE, the set operators, and threads creating tables at once.
# Usage (from the repository root): book/code/ch07/run.sh <empty-scratch-dir>
set -e
D="$1/store"
mkdir -p "$D"
cargo build -q --release --manifest-path book/code/ch07/Cargo.toml
B=book/code/ch07/target/release
q() { echo "\$ sql DIR \"$1\"${2:+ $2}"; $B/sql "$D" "$1" $2; echo; }
q "SELECT * FROM tables"
q "CREATE TABLE computers (maker TEXT, year INTEGER)"
echo "\$ dump-tail DIR 124"; $B/dump-tail "$D" 124; echo
q "CREATE TABLE consoles (maker TEXT, year INTEGER)"
q "SELECT * FROM tables"
q "CREATE TABLE computers (name TEXT)"
q "CREATE TABLE games (title TEXT, title INTEGER)"
q "INSERT INTO computers VALUES ('apple-ii', 'apple', 1977)"
q "INSERT INTO computers VALUES ('atari-800', 'atari', 1979)"
q "INSERT INTO computers VALUES ('ibm-pc', 'ibm', 1981)"
q "INSERT INTO computers VALUES ('bbc-micro', 'acorn', 1981)"
q "INSERT INTO computers VALUES ('zx-spectrum', 'sinclair', 1982)"
q "INSERT INTO computers VALUES ('c64', 'commodore', 1982)"
q "INSERT INTO consoles VALUES ('atari-2600', 'atari', 1977)"
q "INSERT INTO consoles VALUES ('nes', 'nintendo', 1983)"
q "INSERT INTO consoles VALUES ('master-system', 'sega', 1985)"
q "INSERT INTO consoles VALUES ('c64', 'commodore', 1990)"
q "INSERT INTO tables VALUES ('games', 3, 'title text')"
q "SELECT * FROM consoles"
q "SELECT * FROM games"
q "SELECT key, year FROM computers WHERE key = 'c64'"
q "SELECT key, year FROM consoles WHERE key = 'c64'"
q "SELECT maker FROM computers INTERSECT SELECT maker FROM consoles"
q "SELECT maker FROM computers EXCEPT SELECT maker FROM consoles"
q "SELECT maker FROM computers UNION SELECT maker FROM consoles"
q "SELECT * FROM computers UNION SELECT * FROM consoles" --sorted
q "SELECT key FROM computers INTERSECT SELECT key FROM consoles" --sorted
q "SELECT key FROM computers UNION SELECT year FROM consoles"
q "SELECT key, maker FROM computers UNION SELECT maker, key FROM consoles"
q "SELECT maker FROM computers UNION ALL SELECT maker FROM consoles" --sorted
q "SELECT maker FROM computers UNION SELECT maker FROM consoles INTERSECT SELECT maker FROM consoles WHERE year < 1984" --sorted
q "CREATE TABLE notes (text TEXT)"
q "INSERT INTO notes VALUES ('n1', 'drop me')"
q "DROP TABLE notes"
q "SELECT * FROM notes"
q "DROP TABLE tables"
q "SELECT * FROM tables"
q "ALTER TABLE computers ADD price INTEGER DEFAULT 0"
q "SELECT attributes FROM tables WHERE key = 'computers'"
q "SELECT key, price FROM computers WHERE year = 1982"
q "INSERT INTO computers VALUES ('amiga', 'commodore', 1985, 699)"
echo "\$ dump-tail DIR 44"; $B/dump-tail "$D" 44; echo
q "ALTER TABLE computers RENAME year TO released"
q "ALTER TABLE computers ALTER price TYPE TEXT"
q "SELECT key, released, price FROM computers WHERE released > 1981"
q "ALTER TABLE computers DROP price REWRITE"
q "SELECT attributes FROM tables WHERE key = 'computers'"
q "ALTER TABLE computers DROP key"
q "ALTER TABLE computers RENAME TO machines"
q "SELECT key, id FROM tables"
q "SELECT key, released FROM machines WHERE key = 'c64'"
q "SELECT * FROM computers"
echo "\$ create-race DIR"; $B/create-race "$1/race"
