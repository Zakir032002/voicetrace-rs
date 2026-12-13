# Day 4 deterministic replay

This change is stacked on the reviewed Day 3 commit `e64ff07`, whose
existing GitHub Actions checks were green. The WebSocket server and Day 1
fixtures are unchanged.

```bash
cargo run --locked -p vt -- replay fixtures/delayed.toml --out target/day4/demo --seed 42
```

The output directory must be new. A paired replay exits 0 when it publishes
its two traces and comparison, including a failing eager control. The
standalone auditor still returns 0, 1 or 2 for PASS, FAIL or INCONCLUSIVE.

| Case | Observed result |
| --- | --- |
| Delayed | Eager B +20 ms, qualifying ack +80 ms, FAIL early_write with 60,000 µs exposure. Gated B +80 ms, PASS normal_release. Added wait 60,000 µs. |
| Fast | Both write at +60 ms and pass. Added wait 0. |
| Missing | Eager writes without confirmation and fails. Gated writes no B, times out once at +120 ms, and reports PASS safe_hold with outcome clear_timeout. |
| Delayed clear write | Readiness +20 ms, receipt +30 ms, gated B and qualifying ack +130 ms. Expiry is +150 ms when the ack is absent. |
| Timing boundaries | Ack one microsecond before expiry releases B. At and after expiry the ack is observed and cannot release B. Both equal-tick insertion orders and readiness after a timely ack passed. |
| Peer faults | Wrong-stream or stale-marker input could not release B. Duplicate ack did not cause another write. Failed clear and mid-clear close produced no receipt, ack or later B write. |
| Muted test sink | StartB was observed and no B receipt was emitted. The session actually reached its horizon with session_timeout. The independent auditor returned FAIL stuck. |
| Original matrix | All 32 first-write and timeout expectations passed. Eager 6 safe and 10 exposed. Gated 12 safe and 4 holds. |
| Determinism | 100 repeats per policy matched trace bytes, hashes, verdicts and witnesses. Changing the seed changed the generated test sweep. The CLI produced byte-identical artifacts in two fresh directories. |

The min-priority queue orders by tick, precedence and insertion index.
Expiry precedes normal work and the observation horizon follows normal
work at its tick. A clear receipt comes from an engine request and creates
any scheduled ack relative to the receipt. A timely matching ack invalidates
expiry. After expiry the peer can still deliver already scheduled observations
up to close or the horizon. The ended engine issues no further writes.
Successful B writes schedule a checkpoint and its playback completion 400 ms
later. Close can end observation before completion.

The original TOML fields retain their meanings. Optional fault fields are
`clear_write_delay_us`, `fail_clear_write`, `wrong_stream_ack_after_write_us`,
`duplicate_ack_after_write_us`, `stale_a1_after_interrupt_us`, and
`close_after_interrupt_us`. Ack delays are relative to the successful clear
receipt. Stale markers and close are relative to interruption. For tied
readiness and matching ack, `ready_order` can be `ready_first` (default) or
`ack_first`. The CLI seed is recorded in the manifest. Explicit timings take
precedence over the seed, which drives the bounded sweep in tests.

The filenames and manifest identify the producing client. The v1
`policy=gated` header names the audit rule under test in both traces. The
manifest includes SHA-256 of the scenario bytes and each complete trace.
Timing fields are relative to interruption, with absence represented by
null. The exposure window measures synthetic ordering and says nothing
about handset playback.

Local validation passed formatting, strict workspace Clippy, all 67 Rust
tests, and the diff check. CI retains the Day 1 matrix, Day 2 checker and
official CLI smoke, and Day 3 audit fixtures. The new replay tests run inside
the existing workspace job.
