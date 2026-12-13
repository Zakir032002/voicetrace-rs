#!/usr/bin/env bash
set -euo pipefail

cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.."
cargo build --locked -p vt --target-dir target
mkdir -p target/day3
run=$(mktemp -d "$PWD/target/day3/demo.XXXXXX")
binary="$PWD/target/debug/vt"
python3 scripts/day3_cases.py "$run" "$binary" > "$run/cases.log"

expect_audit() {
    local expected=$1 file=$2 status=0
    "$binary" audit "$run/$file.jsonl" || status=$?
    if [[ $status != "$expected" ]]; then
        printf 'Unexpected audit exit code for %s\n' "$file" >&2
        return 1
    fi
}

expect_audit 0 safe
expect_audit 1 early
expect_audit 2 truncated
