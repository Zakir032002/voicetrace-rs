# Day 2 results

Validation ran on 2026-12-13 UTC from the merged Day 1 base
`acc77131776080d6ac0eba96d2b7944175cee3cb`. The adapter leaves the Day 1 core
source, fixtures, checker, and test expectations intact.

| Tool | Local version |
| --- | --- |
| Rust | 1.93.0 (254b59607 2026-01-19), x86_64-unknown-linux-gnu, LLVM 21.1.8 |
| Cargo | 1.93.0 (083ac5135 2025-12-15) |
| Python | 3.12.14 |
| Node and npm | v24.22.3 and 11.19.1 |
| Official Vobiz CLI | Published @vobiz/cli 0.1.3, with streams test |

The npm registry reported Node >=22.12 for CLI 0.1.3. The hosted smoke job pins
Node 22.14.0 and uses the same CLI package. Vobiz's stream-event, clear-audio
and audio-format documentation URLs returned HTTP 403 locally. The official
source supplied the message shapes and simulator behavior. [Official CLI source](https://github.com/vobiz-ai/Vobiz-CLI/blob/main/src/commands/streams.ts#L45-L329)

## Reproduction and outcomes

```bash
set -euo pipefail

# Baseline, run on the merged Day 1 checkout before edits
rustc -Vv
cargo -V
python3 --version
cargo test --locked -p vt-core
cargo run --quiet --locked -p vt-core --example day1 -- --csv | python3 scripts/check_day1.py

# Install and inspect the official package
node --version
npm view @vobiz/cli@0.1.3 version engines
mkdir -p target/day2/tools
npm install --prefix "$PWD/target/day2/tools" --no-save --no-audit --no-fund @vobiz/cli@0.1.3
target/day2/tools/node_modules/.bin/vobiz --version
target/day2/tools/node_modules/.bin/vobiz streams test --help

# Full Day 2 validation after implementation
cargo fmt --all -- --check
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo test --workspace --locked
cargo run --quiet --locked -p vt-core --example day1 -- --csv | python3 scripts/check_day1.py
PYTHONDONTWRITEBYTECODE=1 python3 -m unittest discover -s scripts -p test_check_day2.py
bash scripts/smoke_day2.sh
git diff --check
```

| Check | Observed | Result |
| --- | --- | --- |
| Day 1 Rust and Python baseline | 20 tests and 32 rows passed before edits and at completion. Eager 6 correct / 10 risky. Gated 12 correct / 4 holds. | Pass |
| Formatting and Clippy | Clean with warnings denied. | Pass |
| Rust workspace | 37 tests passed, including 10 independent socket tests, 2 process tests and 5 wire unit tests. | Pass |
| Delayed acknowledgement | Readiness observed before matching acknowledgement at +80 ms. No B before the pong barrier. One B sequence after acknowledgement. | Pass |
| Silent peer | The peer sent nothing after clear. Engine recorded one timeout at tick 320000 µs, exactly +120000 µs from the receipt in virtual time. Zero B writes. | Pass |
| Timed and failed writes | Failed clear flush ended the attempt without a receipt or retry. Failed first B flush recorded authorization with zero successful B frames and starts. A 30 ms simulated flush preserved the +20 ms readiness plan and observed readiness after receipt. | Pass |
| Synthetic Python checker cases | 7 passed. Both valid event orders accepted. Empty success, early B, duplicate B, missing stop, wrong audio bytes and incomplete reports rejected. | Pass |
| Official CLI smoke | Both processes exited 0 and the checker verified all counters and ordering. | Pass |

The delayed socket test ran once with the adapter temporarily selecting
Eager. It failed with cargo exit 101 at the pre-ack pong barrier because an
application frame reached the socket. The gated production selection was
restored and the complete suite rerun. All ten socket tests also passed in
each of five additional runs.

The first local build could read the crates.io index but could not write to
the sandboxed Cargo cache. Populating it with `cargo fetch --locked` resolved
the setup issue. No test expectations changed.

## One official CLI run

The smoke script ran the following profile on an ephemeral IPv4 loopback port.

```bash
vobiz streams test ws://127.0.0.1:35033/media --codec mulaw --sample-rate 8000 --seconds 5 --linger 1 --json
```

| Observation | Count or result |
| --- | --- |
| Peer messages | 1 start, 12 media, 2 playedStream, 1 clearedAudio |
| Server commands observed by the CLI | 60 playAudio, 2 checkpoint, 1 clearAudio, 1 stop |
| App writes | 40 A frames, 20 B frames, 1 successful B start, 1 clear, 0 timeouts |
| Decoded audio | 9600 bytes across 60 frames |
| End state | completed, WebSocket close code 1000, zero echoes, errors or warnings |

The app received 12 inbound media chunks. It ended the profile early by
sending stop after b1, so the peer had no reason to send all 250 possible
chunks. CLI and app exited 0. The checker printed
`PASS local protocol and observed order | 60 audio frames | 9600 bytes`.

| Observation | Index | Local elapsed µs |
| --- | ---: | ---: |
| a1 write | 1 | 1270 |
| a1 acknowledgement | 2 | 2567 |
| Interrupt | 3 | 202639 |
| Clear write receipt | 4 | 202773 |
| Clear acknowledgement | 5 | 203020 |
| B readiness observed | 6 | 223609 |
| Engine StartB | 7 | 223609 |
| First successful B write | 8 | 223691 |
| b1 write | 9 | 224092 |
| b1 acknowledgement | 10 | 224257 |
| Stop write | 11 | 224286 |
| Peer Close | 12 | 224637 |

B readiness was planned for tick 222639 µs (+20 ms from the interrupt).
The scheduler observed it 970 µs after that planned tick in this run. The
acknowledgement preceded readiness, so the readiness event authorized release.
The table records one local execution and gives no latency guarantee.

## Hosted CI and scope

The existing Day 1 job now runs the expanded workspace suite and still checks
deterministic Day 1 CSV output. The separate Day 2 job runs the synthetic
checker tests and official smoke with the pinned dependencies and read-only
repository permissions. Both jobs passed on the push and pull request runs
for implementation commit `e1bf26e`. The hosted official exchange step
reported success. [Push CI](https://github.com/Zakir032002/voicetrace-rs/actions/runs/49141231314) · [Pull request CI](https://github.com/Zakir032002/voicetrace-rs/actions/runs/49141274619)

The CLI replies to a1 as soon as it receives the checkpoint. It can therefore
acknowledge A before the scripted interruption even though those samples
represent 800 ms of fixture audio. A successful local flush and the CLI's
response establish message ordering and compatibility in this profile. Live
provider behavior, network backpressure under load, audio loss, and handset
playback require separate measurements. The lab supports one local connection,
one clear cycle, and mono 8 kHz mu-law. No live call was made.
