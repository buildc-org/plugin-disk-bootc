#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")"

if [ "${1:-}" = "--fix" ]; then
    cargo fmt
    echo "lint: formatted the source"
    exit
fi

cargo fmt --check || {
    echo "lint: the source is unformatted. Run ./lint.sh --fix" >&2
    exit 1
}
echo "lint: the source is formatted"

cargo deny --locked check bans licenses sources
echo "lint: the dependency policy accepts the locked graph"

cargo clippy --locked --all-targets -- -D warnings
echo "lint: clippy accepts every target"

cargo nextest run --locked
echo "lint: the program does what it did"
