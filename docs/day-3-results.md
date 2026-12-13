# Day 3 results

PR #2 was merged into main at `947c364f1371661da233c5552ecf60ad2d19c34c`.
Day 3 branched from that revision. Its files matched the reviewed Day 2 head.
The baseline passed 37 Rust tests, all 32 Day 1 CSV schedules, seven Python
checker tests, and an official Vobiz CLI 0.1.3 run. Local validation ran on
2026-12-13 UTC with Rust and Cargo 1.93.0, Python 3.12.14 and Node v24.22.3.

## Reproduce the checks

```bash
set -euo pipefail
cargo fmt --all -- --check
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo test --workspace --locked
cargo run --quiet --locked -p vt-core --example day1 -- --csv | python3 scripts/check_day1.py
PYTHONDONTWRITEBYTECODE=1 python3 -m unittest discover -s scripts -p test_check_day2.py
cargo build --locked -p vt --target-dir target
python3 scripts/day3_cases.py target/day3/cases target/debug/vt
bash scripts/demo_day3.sh
bash scripts/smoke_day2.sh
git diff --check
cargo tree --locked -p vt-audit --edges normal
```

All listed checks passed locally. The Day 1 engine, fixtures and checker,
and the Day 2 checker and its tests, match the base. The Rust workspace
ran 55 tests. That includes 20 core, 11 wire loopback, 5 wire unit,
7 trace codec, 6 audit policy, 2 CLI unit, and 4 CLI process tests.
The normal dependency tree for vt-audit contained vt-trace and
serialization/digest utilities, with no vt-core or vt-wire.

The first Clippy run with the new process tests found an unused import.
Removing it resolved the warning with warnings still denied. Dependency
resolution needed one locked fetch to populate the read-only Cargo cache.
The local CLI package was available and the hosted smoke job continues to
install its pinned version.

## Controlled timing and capture

| Check | Observed evidence |
| --- | --- |
| Tightened delayed acknowledgement | Readiness tick 220000 and acknowledgement tick 280000. No B before either pong barrier. B was written once, after both observations. Serialized trace returned PASS normal_release and its receipt ticks agreed with the summary. |
| Silent peer | No confirmation and zero B frames. Clear timeout at logical tick 320000. Serialized trace returned PASS safe_hold with session outcome clear_timeout. |
| Deadline tie | An acknowledgement at expiry released zero B frames. |
| Repeated inputs | The captured ledger retained three matching acknowledgements, including one before the clear receipt, and separate wrong-stream and ignored marker events. The valid exchange still passed. |
| Captured early mutation | A copy of the controlled socket ledger was marked synthetic, moved B before the acknowledgement, and received a fresh checksum. The auditor returned FAIL early_write and 60000 µs exposure. The live trace stayed gated. |
| Uncertain writes | Injected clear and first-B flush errors recorded uncertain writes without crediting a receipt. Both audits returned INCONCLUSIVE uncertain_write. |
| Privacy | Successful, invalid-audio, and early-close runs excluded raw and Base64 canaries from the trace, summary, stderr and both audit formats. A malicious unknown field with a valid digest was rejected without echoing it. |
| Persistence and integrity | A prior target was preserved, colliding output paths were rejected, and a staged file could not pass. The codec rejected invalid framing, unsupported versions, duplicate fields, missing end, bad clocks, over-limit input and drops. |

The test with 20 ms and 60 ms advances ran before instrumentation, along
with the silent and exact-deadline regressions. The original delayed test
also ran with capture after instrumentation.
All 11 loopback tests passed in five additional runs.

## Independent synthetic cases

| Case | Exit | Audit code |
| --- | ---: | --- |
| safe | 0 | normal_release |
| ack_first | 0 | normal_release |
| early | 1 | early_write |
| same_tick_early | 1 | early_write |
| wrong_stream | 1 | early_write |
| duplicate_start | 1 | duplicate_start |
| at_deadline | 1 | early_write |
| safe_hold | 0 | safe_hold |
| stuck | 1 | stuck |
| truncated | 2 | missing_footer |
| bad_hash | 2 | bad_digest |
| gap | 2 | sequence_gap |
| dropped | 2 | dropped_records |
| partial_write | 2 | uncertain_write |
| time_reversed | 2 | time_reversed |
| invalid_early | 2 | dropped_records |

The supplied generator and checker verified all 16 fixtures against the
compiled binary. The original early file and a copy under a different
ordinary filename both exited 1 with byte-identical audit JSON.

```json
{"verdict":"FAIL","code":"early_write","source":"synthetic","session_outcome":"completed","witness_seq":8,"ack_seq":9,"early_by_us":60000,"decision_seq":7}
```

Authorization #7 and successful B write #8 precede acknowledgement #9
in observation order. The 60000 µs gap is a synthetic exposure window.
The same-tick fixture also failed with a measured gap of zero.

## One official Vobiz CLI exchange

The published Vobiz CLI 0.1.3 and the Rust app both exited 0. One
connection produced cli.json, app.json, session.jsonl and audit.json.
The Day 2 checker verified 64 commands and 9600 bytes over 40 A frames
and 20 B frames. The CLI sent one start, 12 media chunks, two marker
replies, and one clear acknowledgement. It reported zero errors or
warnings and close code 1000. The audited trace contained 15 events,
zero drops and a completed outcome.

| Observation | Sequence | Local tick (µs) |
| --- | ---: | ---: |
| Interrupt | 4 | 201861 |
| Clear request | 5 | 201872 |
| Clear write receipt | 6 | 201925 |
| Clear acknowledgement | 7 | 202183 |
| Readiness | 8 | 222750 |
| Engine StartB | 9 | 222755 |
| First successful B write | 10 | 222831 |
| Peer close | 14 | 224300 |
| Session end | 15 | 224360 |

```text
PASS local protocol and observed order | 60 audio frames | 9600 bytes
Trace audit PASS normal_release | session completed
```

## Hosted CI and limits

CI keeps both original jobs. The main job adds the independent audit
matrix and demo. The official smoke job keeps the Day 2 checker and also
audits the trace of its single Vobiz CLI exchange. Both jobs passed on the
push and pull request runs for implementation commit `fa8e925`. GitHub
reported a runtime deprecation annotation for existing action versions.
[Push CI](https://github.com/Zakir032002/voicetrace-rs/actions/runs/49148239660) · [Pull request CI](https://github.com/Zakir032002/voicetrace-rs/actions/runs/49148290552)

All measurements concern synthetic fixtures or a local WebSocket. No
live call was made. Timing metadata remains visible, file digests do not
authenticate their producers, and a crash can lose unflushed events. See
the [trace contract](trace-v1.md) for bounds and evidence semantics.
