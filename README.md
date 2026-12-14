# VoiceTrace-RS

Test how a voice application handles an interruption over a real local
WebSocket. Compare a premature replacement reply with a gated control,
then inspect the clear, audio receipt, and acknowledgement witnesses.

## Run the reviewer demo

Use Bash, Git, the Rust toolchain in `rust-toolchain.toml`, and Python 3.12.
The demo was tested with Rust 1.93.0, CPython 3.12.14, and websockets 16.0.
Install the Python dependency and cache the locked Rust dependencies once.

```bash
python3.12 -m venv .venv
source .venv/bin/activate
python -m pip install websockets==16.0
cargo fetch --locked
bash scripts/demo_day10.sh
```

The demo runs eight controlled loopback cases and checks the saved µ-law
digest offline. Open the printed `share/index.html` path directly.
The share folder includes a JSON summary and a SHA-256 manifest. Raw
ledgers and the codec table stay alongside it in the run directory.

The optional `bash scripts/demo_day10.sh --agent /path/to/agent.py`
also runs the pinned Python example and compares the codec with Python
and FFmpeg. See the walkthrough for the source pin and report commands.
[Day 10 results and walkthrough](docs/day-10-results.md)

## Day 9 audio validation

```bash
cargo run --locked -p vt -- test ws://127.0.0.1:8000/media \
  --profile vobiz-barge-in --audio-diagnostics --out target/day9/manual-01
```

Use a controlled loopback application and a fresh output directory.
The optional `audio.json` summarizes format and payload errors,
plausible WAVE containers, and nominal frame duration. For codec
conformance, compare every PCM16 input with Python and FFmpeg.
[Measurements and reproduction commands](docs/day-9-results.md)

## Day 7 external WebSocket peer

```bash
cargo run --locked -p vt -- test ws://127.0.0.1:8000/media \
  --profile vobiz-barge-in --ack-delay-ms 80 --out target/day7/manual-01
```

Use an explicit numeric loopback URL and a fresh output directory. The peer
writes `peer.jsonl` and `report.json`. Generic runs report wire behavior with
unknown turn attribution. The pinned Python example uses an opt-in fixture
whose synthetic audio tags identify A and B on the wire.
[Run the seven-case matrix and see measured results](docs/day-7-results.md)

## Day 6 correctness and benchmarks

On Linux, run the opt-in release benchmark with the pinned Rust toolchain
and Python 3. Use a fresh output directory.

```bash
bash scripts/bench_day6.sh target/day6/bench 42
```

The runner writes per-trial latency, throughput, tracing overhead, separate
process peak RSS, and build metadata to `benchmark.json`. These are local
compute measurements. The seeded correctness sweep and the small benchmark
sanity test run with `cargo test --workspace --locked`.
[Methodology and measured results](docs/day-6-results.md)

## Day 5 reduce and report

```bash
cargo run --locked -p vt -- demo --out target/day5/demo
cargo run --locked -p vt -- shrink fixtures/noisy.toml --out target/day5/reduced.toml --seed 42 --budget 250
```

Use fresh output paths. The demo exports the original and reduced scenarios,
both paired replays, `finding.json`, and a self-contained `report.html`.
The noisy example reduces from three optional inputs to zero. Replay either
exported TOML directly with `vt replay`. [Day 5 results](docs/day-5-results.md)

## Day 4 deterministic replay

```bash
cargo run --locked -p vt -- replay fixtures/delayed.toml --out target/day4/demo --seed 42
```

Use a fresh output directory for each run. The delayed fixture produced an
eager B write at +20 ms and a gated B write at +80 ms. The independent auditor
reported `FAIL early_write` for eager and `PASS normal_release` for gated,
with 60,000 µs of added gate wait. Both traces and `comparison.json` are
written to the output directory. [Day 4 results and fault inputs](docs/day-4-results.md)

## Day 3 offline audit

From the repository root, use the pinned Rust toolchain and Python 3.

```bash
bash scripts/demo_day3.sh
```

The demo generates independent synthetic fixtures under `target/day3` and
runs the Rust auditor.

```text
PASS normal_release | Synthetic | session Completed
FAIL early_write | Synthetic | receipt #8 | acknowledgement #9 | 60000 us exposure | premature authorization #7 | session Completed
INCONCLUSIVE missing_footer
```

To capture a real loopback exchange, install the Day 2 prerequisites below
and run `bash scripts/smoke_day2.sh`. Its reported run directory contains
`cli.json`, `app.json`, `session.jsonl`, and `audit.json` from the same official
CLI session. The offline command is `cargo run --locked -p vt -- audit PATH --json`.
It returns 0 for PASS, 1 for FAIL and 2 for INCONCLUSIVE.

- [Trace v1 contract and privacy boundaries](docs/trace-v1.md)
- [Day 3 measured results and verification commands](docs/day-3-results.md)

## Day 2 loopback demo

On Linux, use rustup with the repository's Rust 1.93.0 toolchain, Node 22.12
or newer with npm, Python 3, Bash, curl and GNU timeout. Install the official
Vobiz CLI into the ignored tools directory.

```bash
mkdir -p target/day2/tools
npm install --prefix "$PWD/target/day2/tools" --no-save --no-audit --no-fund @vobiz/cli@0.1.3
```

Run the complete local exchange from the repository root.

```bash
bash scripts/smoke_day2.sh
```

```text
CLI exit=0, vt exit=0
PASS local protocol and observed order | 60 audio frames | 9600 bytes
```

The smoke test starts the service on a free loopback port and verifies the
official CLI's commands, marker replies, and close. Rust loopback tests use
a separate client to delay or withhold confirmation and verify precisely
when B can reach the socket. See [Day 2 measured results](docs/day-2-results.md).

To start the service directly, use `cargo run --locked -p vt -- serve --local --bind 127.0.0.1:8080`.
It serves GET `/healthz` and WebSocket GET `/media`.

## Day 1 synthetic experiment

```bash
cargo run --locked -p vt-core --example day1
```

```text
delayed: ready +20000, ack +80000; eager +20000 (risk), gated +80000 (ok)
  added gate wait: 60000 µs
eager ok=6 risk=10 hold=0
gated ok=12 risk=0 hold=4
```

Day 1 models client decisions with virtual time. Day 2 uses actual WebSocket
frames on loopback. A live call, handset playback, and audio-loss
measurement remain outside the experiment.

- [Day 1 contract](SPEC.md)
- [Day 1 measured results](docs/day-1-results.md)
- [Protocol mapping](docs/protocol.md)
