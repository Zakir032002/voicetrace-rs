# Day 6 validation and measurements

## Correctness and reliability

Seed 42 generated 1,152 distinct timing scenarios, each validated and run
through eager and gated replay. The test oracle computes release, expiry,
closure, and ordering from the inputs. It compares those expectations
against recorded writes and timeouts, observed acknowledgements, and the
independent audit result. The test-only muted sink is checked separately
and fails progress with `stuck` at its observed horizon.

| Sweep result | Expected | Observed |
| --- | ---: | ---: |
| Policy runs | 2,304 | 2,304 |
| Pass | 1,152 | 1,152 |
| Fail | 704 | 704 |
| Inconclusive | 448 | 448 |
| False passes | 0 | 0 |
| False failures | 0 | 0 |
| Unexpected inconclusive | 0 | 0 |
| Unexpected mismatches | 0 | 0 |
| Unexpected panics | 0 | 0 |

The 448 inconclusive results were expected write failures or disconnections
without a proven ordering violation. The sweep covers both tied readiness
orders, expiry edges, delayed receipts, missing and repeated acknowledgements,
foreign streams, stale markers, and late readiness after a timely ack.
For every unexpected result, the harness saves the input TOML, seed,
expected and observed evidence, and a reproduction command. CI uploads
that evidence on failure.

The reducer ran all eight subsets at three timing configurations. Each
24-case sweep used **21 candidate evaluations and zero cache hits**. A second
sweep matched the output byte for byte, for 42 evaluations across both
passes. The cache-specific test exercised two unique evaluations and one
hit. Zero budget performed no candidate evaluations, unsupported baselines
were rejected, and the retained-input predicate kept an essential field.
One-minimality is scoped to the three supported optional fields.

Stress checks filled the 4,096-row recorder exactly, including session end,
and exceeded the cap by 1 and 200 records. Every overflow was counted and
audited as inconclusive. The queue rejected repeated work-limit violations
without growing. Sixteen stalled-writer/fresh-session pairs verified that
a timed-out writer attempts one clear, and a subsequent session can clear
and write B. Existing loopback and official CLI coverage remains in CI.

## Release benchmark

```bash
bash scripts/bench_day6.sh target/day6/bench 42
```

The recorded run used implementation commit
`3459d3f05750704f774e2b56c0856e8fb51e05ea` with a clean worktree,
Rust/Cargo 1.93.0, and the default optimized Cargo release profile
(`--locked --release`, default `opt-level=3`, no environment Rust flags).
The host reported x86-64 AMD EPYC 9V74, Debian 13, Linux 6.18.64,
five visible logical CPUs, a four-CPU cgroup quota, and a 32 GiB
memory cap. The raw JSON records the command, toolchain, environment,
seed, and measurements for all five trials. [Machine-readable results](day-6-benchmark.json)

Each mode processed 49,152 input events in 8,192 fresh sessions per
trial after two warm-up passes. Both modes used identical pre-generated
plans. A preflight compared the complete ordered engine outputs and
audited every serialized trace. Each traced pass recorded 122,880 rows
with zero drops. Trial order alternated between core first and traced first.

Event percentiles use a separate individually timed pass. Batch throughput
includes engine and recorder initialization and finalization, without an
event-by-event timer. Timer cost is measured separately and the event
percentiles are raw. Serialization and audit use separate batches of
8,192 traces and 9,379,840 serialized bytes.

| Mode | Event p50 | Event p95 | Event p99 | Batch ns/event | Batch events/s |
| --- | ---: | ---: | ---: | ---: | ---: |
| Core | 40 ns | 50 ns | 51 ns | 31.80 | 31.44 M |
| Core with capture | 50 ns | 60 ns | 70 ns | 50.11 | 19.96 M |
| Timer only | 20 ns | 30 ns | 31 ns | — | — |

The table reports medians across trials. The median of the five **paired**
batch differences was **+19.93 ns/event (+66.1%)**.

| Trial order | Core events/s | Traced events/s | Paired extra ns/event | Paired overhead |
| --- | ---: | ---: | ---: | ---: |
| Core, traced | 27.59 M | 14.72 M | 31.68 | 87.4% |
| Traced, core | 31.57 M | 21.41 M | 15.03 | 47.5% |
| Core, traced | 33.14 M | 19.96 M | 19.93 | 66.1% |
| Traced, core | 31.44 M | 20.87 M | 16.11 | 50.7% |
| Core, traced | 30.68 M | 18.22 M | 22.29 | 68.4% |

| Separate measurement | Result |
| --- | ---: |
| Serialization | 343,603 traces/s, 2.91 µs/trace |
| Independent audit with integrity verification | 120,013 traces/s, 8.33 µs/trace |
| Core process peak RSS | 2,800 KiB |
| Traced process peak RSS | 2,904 KiB |

The two RSS measurements are Linux `VmHWM` from separate fresh processes,
each running seven batch passes with no retained trace corpus. They include
the process and input plans. They measure peak resident memory for this
workload, with allocator and page-size effects.

## Verification and limits

```bash
cargo test --locked -p vt-lab --test day6_validation -- --nocapture
cargo test --locked -p vt-lab --example day6_bench
cargo fmt --all -- --check
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo test --workspace --locked
git diff --check
```

All 83 Rust tests passed. An initial benchmark test build needed a
percentile index type annotation. A separate log-summary script missed
namespaced test names after the workspace suite passed. The corrected
summary reused that passing run. Release measurements completed on the
first execution of the corrected harness. No benchmark threshold is used
in CI.

These are local compute measurements for a synthetic single-interruption
workload. The simulated timestamps, the WebSocket checks, and handset
playback are separate evidence. Shared-host scheduling and clock overhead
affect nanosecond measurements. The results cover this build and machine.
No live calls were used.
