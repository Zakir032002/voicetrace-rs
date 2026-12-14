#!/usr/bin/env bash
set -euo pipefail

cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.."
out=${1:-target/day6/bench}
seed=${2:-42}
if [[ $# -gt 2 || ! $seed =~ ^[0-9]+$ ]]; then
    printf '%s\n' 'Usage: bash scripts/bench_day6.sh [fresh-output-directory] [integer-seed]' >&2
    exit 2
fi

mkdir -p -- "$(dirname -- "$out")"
mkdir -- "$out"
# Use the pinned toolchain and the repository's default release profile.
env -u RUSTFLAGS -u CARGO_ENCODED_RUSTFLAGS \
    cargo build --locked --release -p vt-lab --example day6_bench --target-dir target
binary=target/release/examples/day6_bench
"$binary" measure "$seed" > "$out/trials.json"
# Run alone in fresh processes, with no retained serialization or audit buffers.
"$binary" rss-core "$seed" > "$out/rss-core.json"
"$binary" rss-traced "$seed" > "$out/rss-traced.json"

python3 - "$out" <<'PY'
import json
import os
import platform
import subprocess
import sys
from pathlib import Path

out = Path(sys.argv[1])


def command(*args):
    return subprocess.check_output(args, text=True).strip()


def read(relative):
    return json.loads((out / relative).read_text())


def system_file(path):
    file = Path(path)
    return file.read_text().strip() if file.is_file() else None


cpuinfo = Path("/proc/cpuinfo").read_text()
model = next(
    (line.split(":", 1)[1].strip() for line in cpuinfo.splitlines() if line.startswith("model name")),
    platform.machine(),
)
report = {
    "version": 1,
    "environment": {
        "commit": command("git", "rev-parse", "HEAD"),
        "dirty_worktree": bool(command("git", "status", "--porcelain")),
        "rustc": command("rustc", "-Vv"),
        "cargo": command("cargo", "-V"),
        "build": "cargo build --locked --release -p vt-lab --example day6_bench --target-dir target",
        "rustflags_from_environment": False,
        "os": platform.freedesktop_os_release()["PRETTY_NAME"],
        "kernel": platform.release(),
        "architecture": platform.machine(),
        "cpu_model": model,
        "logical_cpus_visible": os.cpu_count(),
        "cpu_affinity_count": len(os.sched_getaffinity(0)),
        "cgroup_cpu_max": system_file("/sys/fs/cgroup/cpu.max"),
        "cgroup_memory_max": system_file("/sys/fs/cgroup/memory.max"),
    },
    "paired_trials": read("trials.json"),
    "peak_rss": [read("rss-core.json"), read("rss-traced.json")],
}
with (out / "benchmark.json").open("x", encoding="utf-8") as result:
    json.dump(report, result, indent=2)
    result.write("\n")
PY
printf 'Benchmark results saved to %s/benchmark.json\n' "$out"
