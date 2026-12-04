#!/bin/sh
# Chapter 15's programs: the oldest computer from the calculus and from the algebra, and one formula
# with a "for all" run three ways.
# Usage (from the repository root): book/code/ch15/run.sh <empty-scratch-dir>
set -e
cargo build -q --release --manifest-path book/code/ch15/Cargo.toml
echo "\$ oldest DIR"; book/code/ch15/target/release/oldest "$1/store"
echo
echo "\$ forall DIR"; book/code/ch15/target/release/forall "$1/forall"
