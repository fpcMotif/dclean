#!/bin/sh
# Runs the Rust end-to-end tests, unchanged, against the Blood program. Needs blood and cargo.
# The tests run in a copy, so nothing in this repository changes.
set -eu
cd "$(dirname "$0")/.."
tools/sync-default-tasks.sh --check
blood build dclean.main --release -o ./dclean
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
cp -R ../Cargo.toml ../Cargo.lock ../src ../tests ../tasks.default.toml "$work"
sed "s|env!(\"CARGO_BIN_EXE_dclean\")|\"$PWD/dclean\"|" ../tests/e2e.rs > "$work/tests/e2e.rs"
grep -q "\"$PWD/dclean\"" "$work/tests/e2e.rs"
CARGO_TARGET_DIR="${CARGO_TARGET_DIR:-$PWD/../target}" cargo test --manifest-path "$work/Cargo.toml" --test e2e
