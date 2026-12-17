#!/bin/sh
# Fills a mail store through `mail`, shows its keys, values and schema record, reads it back, and
# opens it with changed schemas; then looks at it with the `yabiir-tables` inspector.
# Usage (from the repository root): book/code/appB/run.sh <empty-scratch-dir>
set -e
D="$1/store"
mkdir -p "$D"
cargo build -q --release --manifest-path book/code/appB/Cargo.toml
cargo build -q --release -p yabiir-tables-cli
B=book/code/appB/target/release
T=$(cargo metadata --format-version 1 --no-deps | sed 's/.*"target_directory":"\([^"]*\)".*/\1/')/release
m() { echo "\$ mail DIR $1"; $B/mail "$D" "$1" || true; echo; }
t() { echo "\$ yabiir-tables $1 DIR${3:+ $3}${4:+ $4}${5:+ $5}${6:+ $6}"; $T/yabiir-tables "$@" | sed "s|$D|DIR|g" || true; echo; }
m fill
m key
m values
m record
m newest
m all
m delete
m all
m open-v2
m open-without-bodies
t tables "$D"
m open-retired
t tables "$D"
m open-notes
m open-twice
t dump "$D" envelopes --limit 2
