#!/usr/bin/env bash
set -euo pipefail

agent=
case $# in
    0) ;;
    2)
        if [[ $1 != --agent || -z $2 ]]; then
            printf 'Usage: bash scripts/demo_day10.sh [--agent /path/to/agent.py]\n' >&2
            exit 2
        fi
        agent=$2
        if [[ $agent != /* ]]; then agent="$PWD/$agent"; fi
        ;;
    *)
        printf 'Usage: bash scripts/demo_day10.sh [--agent /path/to/agent.py]\n' >&2
        exit 2
        ;;
esac

root=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.." && pwd)
cd "$root"
export CARGO_NET_OFFLINE=true PYTHONDONTWRITEBYTECODE=1 RUSTUP_AUTO_INSTALL=0

setup_python='Activate a Python 3.12 virtual environment and run python -m pip install websockets==16.0.'
if ! command -v python >/dev/null || ! python - <<'PY'
import sys
from importlib.metadata import PackageNotFoundError, version
from importlib.util import find_spec

try:
    ready = (sys.version_info[:2] == (3, 12) and version("websockets") == "16.0"
             and find_spec("websockets") is not None)
except PackageNotFoundError:
    ready = False
sys.exit(0 if ready else 1)
PY
then
    printf '%s\n' "$setup_python" >&2
    exit 1
fi

if ! command -v git >/dev/null || ! command -v cargo >/dev/null || ! rustc -V >/dev/null; then
    printf 'Install Git and the Rust toolchain in rust-toolchain.toml, then run cargo fetch --locked.\n' >&2
    exit 1
fi

run_step() {
    local label=$1 status
    shift
    "$@" || {
        status=$?
        printf '%s failed (exit %s).\n' "$label" "$status" >&2
        exit "$status"
    }
}

record_flags=()
if [[ -n $agent ]]; then
    if ! command -v ffmpeg >/dev/null || ! python -c 'import sys; from importlib.util import find_spec; sys.exit(not (sys.byteorder == "little" and find_spec("audioop")))'; then
        printf 'The pinned example mode requires FFmpeg and little-endian Python 3.12. See docs/day-9-results.md.\n' >&2
        exit 1
    fi
    run_step 'Pinned agent validation' python scripts/day10/build_report.py verify-agent "$agent"
    record_flags+=(--pinned)
fi

mkdir -p target/day10
run=$(mktemp -d "$root/target/day10/run.XXXXXXXX")
run_step 'Run provenance' python scripts/day10/build_report.py record "$run" "${record_flags[@]}"
run_step "Offline vt build (run cargo fetch --locked if dependencies are missing, log $run/cargo.jsonl)" \
    cargo build --locked -p vt --message-format=json-render-diagnostics > "$run/cargo.jsonl"
# Cargo reports the actual executable, including paths chosen by Cargo config.
vt=$(run_step 'Locate the built vt binary' python - "$run/cargo.jsonl" <<'PY'
import json
import os
import sys

with open(sys.argv[1], encoding="utf-8") as log:
    for line in log:
        message = json.loads(line)
        if (message.get("reason") == "compiler-artifact"
                and message["target"]["name"] == "vt"
                and "bin" in message["target"]["kind"]
                and (exe := message["executable"])
                and os.access(exe, os.X_OK)):
            print(exe)
            break
    else:
        sys.exit("Cargo did not report an executable for vt")
PY
)

run_step 'Day 8 independent runner' python scripts/day8/run_day8.py --vt "$vt" --out "$run/day8"
run_step 'Rust codec table (run cargo fetch --locked if dependencies are missing)' \
    cargo run --quiet --locked -p vt-wire --example mulaw_table > "$run/rust.mulaw"
if [[ -n $agent ]]; then
    run_step 'Pinned example loopback' python scripts/day7/run_matrix.py --vt "$vt" --agent "$agent" --out "$run/day7"
    run_step 'Pinned codec comparison' python scripts/day9/check_codec.py \
        --agent "$agent" --rust-table "$run/rust.mulaw" > "$run/codec.json"
fi

run_step 'Bundle renderer' python scripts/day10/build_report.py render "$run" "$run/.share"
run_step 'Independent bundle check' python scripts/day10/check_bundle.py "$run/day8" "$run/.share"
mv -- "$run/.share" "$run/share"
printf 'Open %s/share/index.html\n' "$run"
