# Day 8 multi-turn loopback

## Implementation

`two-clear-v1` adds two physical interruption cycles to the existing local
WebSocket peer. It accepts exactly two comma-separated acknowledgement holds
in `--ack-delays-ms`, each from 0 to 1,000 ms or `none`. The peer starts a
hold at valid clear receipt. It keeps reading during the hold and an in-flight
write. Only a successful send retires that clear and permits another cycle.
An overlapping clear retires pending playout but leaves the first
acknowledgement scheduled. The peer records the overlap and never assigns it
an acknowledgement. Markers due by clear receipt remain eligible to complete.

The independent auditor reconstructs windows from the sequence of observed
clears and completed sends. Each witness links back to `peer.jsonl` by
sequence and relative microsecond tick. B is cycle 1's replacement and C is
cycle 2's. The earliest such receipt is compared with the same cycle's send
begin and completion. A retired B is recorded separately in `retired_b_rx`.
Sequence resolves equal clock ticks. Missing evidence and send overlap cannot
establish safe ordering. Intentionally omitting a send can produce a failure
when replacement audio arrives, with a null timing gap. Protocol findings
remain separate from ordering findings. The decision uses fixture identity
and observed events without relying on frame counts or target-side state.

The deterministic `vt-lab` control uses a fresh gated `vt-core` engine for
each physical clear. It holds readiness for the latest logical interruption
until that clear is confirmed. In the overlap control B was ready at +20 ms,
C superseded it at +30 ms and became ready at +50 ms. One acknowledgement at
+80 ms released only C, at +80 ms. Stale local timer and write tokens cannot
advance a later cycle. Expiry at clear write completion +120 ms ends the
channel, including when an acknowledgement is observed at that same tick.

## Day 7 verification

The correction converts wire media timestamps to millisecond strings and
limits `playedStream` to `event` and `name`. Both focused wire regressions
passed. The unchanged Day 7 runner matched **7/7** on the corrected Day 7
branch and again on Day 8. It used Python 3.12.14, websockets 16.0 and the
pinned upstream example hash from [Day 7 results](day-7-results.md).

| Variant and hold | Exit | Observed code |
| --- | ---: | --- |
| Original, 80 ms | 1 | `missing_stream_id` |
| Envelope corrected, 0 ms | 0 | `observed_after_ack` |
| Envelope corrected, 80 ms | 1 | `observed_before_ack` |
| Envelope corrected, 250 ms | 1 | `observed_before_ack` |
| Gated, 80 ms | 0 | `observed_after_ack` |
| Gated, 250 ms | 2 | `no_b_observed` |
| Gated, none | 2 | `no_b_observed` |

## Day 8 verification

The focused auditor regression first failed with zero witnesses where it
required two. The same assertions passed after implementing window
reconstruction. The deterministic regression isolates a 60,000 µs gap
in cycle 2. The separate socket matrix launches the actual `vt` binary
against a controlled Rust application, verifies exact acknowledgement
and marker envelopes on the wire, and checks every report witness against
its source ledger row. It matched **8/8** predictions using 250 ms holds
where acknowledgements were enabled. All eight sessions observed 100 A
frames and 30 B frames, with one intentional extra B in the retirement
case. Cases that sent C observed two frames.

| Application behavior | Exit | Observed code |
| --- | ---: | --- |
| Gate B and C | 0 | `all_cycles_pass` |
| Send C early | 1 | `observed_before_ack` |
| Send B early | 1 | `observed_before_ack` |
| Omit ack 2, no C | 2 | `no_replacement_observed` |
| Send C despite omitted ack 2 | 1 | `observed_without_ack` |
| Overlap physical clears | 2 | `ambiguous_clear` |
| Finish cycle 1 only | 2 | `missing_cycle` |
| Send retired B after ack 2, then C | 1 | `retired_turn_audio` |

The points below are sequence / microseconds from the peer clock in one
verified run. The empty points were absent from the ledger.

| Case | Cycle | Clear | First B or C | Ack begin | Ack done | Early by µs |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| Gated | 1 | 104 / 7,941 | 108 / 259,540 | 106 / 259,162 | 107 / 259,200 | — |
| Gated | 2 | 139 / 260,387 | 143 / 511,610 | 141 / 511,416 | 142 / 511,448 | — |
| EarlyC | 1 | 104 / 13,710 | 108 / 265,298 | 106 / 265,067 | 107 / 265,100 | — |
| EarlyC | 2 | 139 / 266,515 | 141 / 266,525 | 145 / 517,662 | 146 / 517,697 | 251,137 |
| EarlyB | 1 | 104 / 15,058 | 106 / 15,085 | 137 / 266,889 | 138 / 266,926 | 251,804 |
| EarlyB | 2 | 139 / 267,251 | 143 / 518,774 | 141 / 518,519 | 142 / 518,562 | — |
| OmitSecondWithoutC | 1 | 104 / 15,645 | 108 / 266,828 | 106 / 265,979 | 107 / 266,006 | — |
| OmitSecondWithoutC | 2 | 139 / 267,336 | — | — | — | — |
| OmitSecondWithC | 1 | 104 / 15,259 | 108 / 266,207 | 106 / 265,999 | 107 / 266,046 | — |
| OmitSecondWithC | 2 | 139 / 266,859 | 141 / 266,869 | — | — | — |
| Overlap | 1 | 104 / 20,889 | 109 / 271,797 | 107 / 271,552 | 108 / 271,589 | — |
| FirstOnly | 1 | 104 / 33,201 | 108 / 284,416 | 106 / 284,157 | 107 / 284,203 | — |
| RetiredB | 1 | 104 / 15,637 | 108 / 267,488 | 106 / 267,309 | 107 / 267,356 | — |
| RetiredB | 2 | 139 / 268,003 | 144 / 519,607 | 141 / 519,260 | 142 / 519,285 | — |

In the early-C case, cycle 1's acknowledgement completed 198 µs before B.
C arrived 251,137 µs before acknowledgement 2 began. In the retirement
case the stale B had its own point at sequence 143 and 519,396 µs,
111 µs after acknowledgement 2 completed and 211 µs before C.

## Reproduce

Run the matrix with output visible and compare the two cycles on the
`EarlyC` line. The first cycle passes and the second reports its own gap.

```bash
cargo test --locked -p vt-audit first_cycle_passes_and_second_has_its_own_early_witness
cargo test --locked -p vt-lab coalescing
cargo test --locked -p vt --test external_peer two_clear -- --nocapture
cargo build --locked -p vt
target/day7/venv/bin/python scripts/day7/run_matrix.py --vt target/debug/vt --agent target/day7/agent.py --out target/day7/day8-check-01
cargo fmt --all -- --check
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo test --workspace --locked
git diff --check
```

With a controlled two-turn application already listening on loopback, try
the CLI directly. Use a fresh output path for each run.

```bash
target/debug/vt test ws://127.0.0.1:8000/media --profile vobiz-barge-in \
  --fixture two-clear-v1 --ack-delays-ms 80,80 --out target/day8/example
```

All 113 workspace tests passed, along with formatting, strict Clippy and
diff checks. The existing workspace CI runs the Rust matrix and
deterministic tests, and retains the official CLI smoke.

## Limits

The observation window is 1.75 s from the media trigger. Two maximum holds
can exceed it. The peer bounds message size, observations and queued
markers. Reports contain typed metadata and local marker aliases. The peer
exports no raw audio, stream identity, checkpoint names or endpoint. These
reports are separate from instrumented v1 traces and do not authenticate
what an external application actually heard or when it processed an ack.
The external peer cannot detect a logical interruption the application
never transmits. An old duplicate acknowledgement identical to a valid
acknowledgement for a later clear cannot be distinguished by a private
counter after that later clear is written. Loopback timings measure
peer observation and send progress.

The workspace contained the Day 8 specification alone. The suggested
Day 7 patch could not be checked directly, so the two specified corrections
were applied from the reviewed source and tested. The supplied Day 8
Python runner was unavailable, so the eight results above come from the
independent Rust loopback test. Verification with the supplied runner
remains pending.
