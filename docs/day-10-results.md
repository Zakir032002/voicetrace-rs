# Day 10 reviewer demo

## 60-second walkthrough

1. Activate a Python 3.12 environment with websockets 16.0. Cache dependencies
   with `cargo fetch --locked`, then run `bash scripts/demo_day10.sh`.
2. Open the printed `share/index.html`. Compare `stale_gate` with
   `both_gated`. In the first case C arrived before ACK 2 began. In the
   control C arrived after ACK 2 completed.
3. Open `retired_b`. Cycle 2 fails for retired B and separately reports
   the ordering of C. For `second_ungated`, C arrives while ACK 2 is
   withheld and the numeric interval is absent.
4. Inspect `share/summary.json` for the exact cycle witnesses. Each sequence
   refers to a row in that case’s `day8/CASE/peer.jsonl`. The ledger remains
   outside the share folder.

## Clean checkout result

The default and optional modes were tested from a clean detached checkout of
`7a5bb6081ccfc25e37f51f5e640a5596589f907d`, the implementation commit on
the corrected Day 9 base. Rust and Cargo were 1.93.0, CPython was 3.12.14,
and websockets was 16.0. The setup used a fresh `.venv` and
`cargo fetch --locked`. Cargo reported the executable from a
`CARGO_TARGET_DIR` outside that checkout. The wrapper kept Cargo offline
after setup and the independent runner started its own ephemeral loopback
applications.

The default run matched all eight predictions and the independent bundle
checker confirmed the original reports and selected ledger witnesses.
The observed verdicts were one pass, four failures and three inconclusive
cases. Each timing below is an observation at the local peer. A positive
early value measures the time to ACK begin. A positive after value measures
the time since ACK completion.

| Case | Verdict | Cycle 1 | Cycle 2 |
| --- | --- | ---: | ---: |
| `stale_gate` | FAIL | B 238 µs after | C 80,718 µs early |
| `both_gated` | PASS | B 302 µs after | C 230 µs after |
| `first_early` | FAIL | B 81,382 µs early | C 213 µs after |
| `retired_b` | FAIL | B 332 µs after | C 375 µs after, retired B observed |
| `second_ungated` | FAIL | B 234 µs after | C observed without ACK |
| `second_silent` | INCONCLUSIVE | B 287 µs after | C absent |
| `overlap` | INCONCLUSIVE | Ambiguous clear | — |
| `one_cycle` | INCONCLUSIVE | B 386 µs after | — |

In `stale_gate`, C arrived at sequence 141 and 84,611 µs. ACK 2 began at
sequence 145 and 165,329 µs. In `both_gated`, ACK 2 completed at sequence
142 and 164,836 µs, before C at sequence 143 and 165,066 µs.
In `retired_b`, retired B was sequence 143, between ACK 2 completion
at sequence 142 and C at sequence 144.

The 65,536-byte offline codec table matched the saved-reference digest
`81d633c9e6972a18c74a58720b96cb8ca0bdd096d4060b646dd708c3b846019a`.
The default run skipped the pinned example and fresh Python and FFmpeg comparison.

## Optional pinned example

Verify the pinned Python source using the Day 7 instructions and supply its
path explicitly. This mode also requires FFmpeg and little-endian CPython
3.12 with audioop. [Day 7 source pin and download](day-7-results.md)

```bash
bash scripts/demo_day10.sh --agent /path/to/agent.py
```

The optional run matched the Day 8 matrix and bundle check again. The
independent Day 7 runner matched all seven pinned-example predictions.
At an 80 ms acknowledgement hold the original envelope failed for
`missing_stream_id`. With stream IDs corrected, B arrived 59,334 µs
before ACK began. With the local gate, B arrived 289 µs after ACK completed.
These observations are from the pinned example, which runs separately
from the controlled two-cycle application.

The differential used FFmpeg 7.1.5-0+deb13u1 and CPython 3.12.14.
The references agreed on 65,024 inputs and disagreed on 512. The Python
example differed on 59,168 agreed inputs. Rust matched audioop on all
65,536 inputs. A file with the wrong agent hash was rejected before the
wrapper started a run.

## Reproduce or check an existing run

The wrapper prints the full output path. Set `RUN` to the directory
containing `run.json`, `day8/`, `rust.mulaw` and `share/`.

```bash
python3.12 -m venv .venv
source .venv/bin/activate
python -m pip install websockets==16.0
cargo fetch --locked
bash scripts/demo_day10.sh

python scripts/day10/check_bundle.py "$RUN/day8" "$RUN/share"
(cd "$RUN/share" && sha256sum -c SHA256SUMS)
python scripts/day10/build_report.py render "$RUN" "$RUN/re-render"
diff -qr "$RUN/share" "$RUN/re-render"
PYTHONDONTWRITEBYTECODE=1 python scripts/day10/test_bundle.py "$RUN"
```

Both bundle files and the manifest were identical on rerender from the same
inputs. The eight focused tests covered modified witnesses, missing cases,
privacy canaries, unexpected nested fields, a one-byte codec mutation, the
independent retired B and C witnesses, deterministic output, and an edited
bundle with a recalculated manifest. The checker rejected the rehashed
tampering against the original evidence.

```bash
cargo fmt --all -- --check
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo test --workspace --locked
git diff --check
```

All 121 Rust workspace tests, formatting, strict Clippy, and diff checks
passed locally. The report CI step reuses the existing Python Day 8 matrix
and also runs its eight report tests. The official CLI smoke stays in its
own job.

## Limits

Fresh socket runs can produce different timings. Measurements describe
clear and audio receipt and ACK send progress at the peer. The two local
experiments use synthetic inputs. Handset playback, speech quality,
production impact, and the instant the application reads an acknowledgement
require separate evidence.
