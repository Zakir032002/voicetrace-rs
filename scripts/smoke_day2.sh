#!/usr/bin/env bash
set -euo pipefail

cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.."
repo=$PWD
mkdir -p target/day2
tools="$repo/target/day2/tools/node_modules/.bin"
vobiz=$(command -v "$tools/vobiz" || command -v vobiz) || {
    printf '%s\n' 'Install official @vobiz/cli@0.1.3 before running the smoke test.' >&2
    exit 1
}
version=$("$vobiz" --version)
if [[ $version != 0.1.3 ]]; then
    printf '%s\n' 'Smoke requires official Vobiz CLI 0.1.3.' >&2
    exit 1
fi
"$vobiz" streams test --help > /dev/null
printf 'Node %s, official Vobiz CLI %s\n' "$(node --version)" "$version"
# Compile outside the timed exchange.
cargo build --locked -p vt --target-dir "$repo/target"

run=$(mktemp -d "$repo/target/day2/run.XXXXXX")
printf 'Reports in %s\n' "$run"
server_pid=
cleanup() {
    if [[ -n $server_pid ]]; then
        kill "$server_pid" 2>/dev/null || true
        wait "$server_pid" 2>/dev/null || true
    fi
}
trap cleanup EXIT
trap 'exit 130' INT
trap 'exit 143' TERM
timeout --kill-after=2s 15s "$repo/target/debug/vt" serve --local --bind 127.0.0.1:0 \
    --once --summary "$run/app.json" --trace "$run/session.jsonl" > "$run/app.stdout" 2> "$run/app.stderr" &
server_pid=$!
ready=false
for ((i=0; i<60; i++)); do
    addr=$(sed -nE 's/^listening on http:\/\/(127\.0\.0\.1:[0-9]+)$/\1/p' "$run/app.stderr")
    if [[ -n $addr ]] && [[ $(curl --silent --fail --max-time 0.2 "http://$addr/healthz" 2>/dev/null) == ok ]]; then
        ready=true
        break
    fi
    if ! kill -0 "$server_pid" 2>/dev/null; then
        break
    fi
    sleep 0.05
done
if [[ $ready != true ]]; then
    printf '%s\n' 'Local vt service did not become ready.' >&2
    exit 1
fi

cli_status=0
server_status=0
printf 'Running vobiz streams test ws://%s/media --codec mulaw --sample-rate 8000 --seconds 5 --linger 1 --json\n' "$addr"
timeout --kill-after=2s 12s "$vobiz" streams test "ws://$addr/media" \
    --codec mulaw --sample-rate 8000 --seconds 5 --linger 1 --json \
    > "$run/cli.json" 2> "$run/cli.stderr" || cli_status=$?
wait "$server_pid" || server_status=$?
server_pid=
printf 'CLI exit=%d, vt exit=%d\n' "$cli_status" "$server_status"
python3 scripts/check_day2.py "$run/cli.json" "$run/app.json"
[[ $cli_status == 0 && $server_status == 0 ]]

"$repo/target/debug/vt" audit "$run/session.jsonl" --json > "$run/audit.json"
python3 - "$run/audit.json" <<'PY_AUDIT'
import json
import sys
from pathlib import Path

audit = json.loads(Path(sys.argv[1]).read_text())
if (audit["verdict"], audit["code"], audit["source"], audit["session_outcome"]) != (
    "PASS", "normal_release", "loopback", "completed"
):
    raise SystemExit("Official exchange did not produce a verified normal loopback trace")
print("Trace audit", audit["verdict"], audit["code"], "| session", audit["session_outcome"])
PY_AUDIT
