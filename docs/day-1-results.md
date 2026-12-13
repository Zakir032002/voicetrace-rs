# Day 1 results

Local validation ran on 2026-12-13 UTC. The workspace pins Rust 1.93.0 with
rustfmt and Clippy. The core has no runtime dependencies. The example and
tests use Serde and TOML for fixture loading.

```text
$ rustc -Vv
rustc 1.93.0 (254b59607 2026-01-19)
binary: rustc
commit-hash: 254b59607d4417e9dffbc307138ae5c86280fe4c
commit-date: 2026-01-19
host: x86_64-unknown-linux-gnu
release: 1.93.0
LLVM version: 21.1.8
$ cargo -V
cargo 1.93.0 (083ac5135 2025-12-15)
$ python3 --version
Python 3.12.14
```

CLI not checked. The executable was unavailable. The provider documentation
requests returned HTTP 403. The open source simulator was available for
inspection. See the [protocol mapping](protocol.md).

## Red and green evidence

```bash
cargo test --locked -p vt-core --test scenarios delayed_fixture_releases_only_after_confirmation
```

The initial run compiled and exited 101 with the eager baseline behind both
policies. The gated assertion failed with actual 20000 and expected 80000.
The same command passed one test after implementing the gate. The expectations
were unchanged. The complete suite also asserts that the eager delay case is
a risk and that gating releases at absolute tick 280000.

## Local validation

```bash
set -euo pipefail
cargo fmt --all -- --check
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo test --workspace --locked
cargo run --locked -p vt-core --example day1
mkdir -p target/day1
cargo run --quiet --locked -p vt-core --example day1 -- --csv > target/day1/one.csv
cargo run --quiet --locked -p vt-core --example day1 -- --csv > target/day1/two.csv
cmp target/day1/one.csv target/day1/two.csv
python3 scripts/check_day1.py < target/day1/one.csv
git diff --check
```

All commands above passed. The Rust suite ran 20 integration tests and no
library unit or doc tests. Both CSV files were byte-identical. The first
dependency download hit a read-only Cargo home under sandboxing. The validator
ran successfully after the locked dependencies were populated in that cache.

| Fixture | Eager B (µs) | Gated B (µs) | Gate wait or outcome |
| --- | ---: | ---: | --- |
| Fast | +60000 | +60000 | 0 µs added |
| Delayed | +20000 | +80000 | 60000 µs added |
| Missing | +20000 | No write | Timeout at +120000 µs |

| Policy | Expected correct / risk / hold / stuck | Observed correct / risk / hold / stuck |
| --- | --- | --- |
| Eager | 6 / 10 / 0 / 0 | 6 / 10 / 0 / 0 |
| Gated | 12 / 0 / 4 / 0 | 12 / 0 / 4 / 0 |

The independent checker printed:

```text
eager ok=6 risk=10 hold=0
gated ok=12 risk=0 hold=4
PASS 32/32 rows
```

A separate copy of the CSV changed the gated delayed first release from 80000
to 20000. The checker exited 1 and reported the exact mismatch on line 24.
The Rust observer independently rejected a muted valid release as stuck, a
duplicate synthetic B write, and an apparent hold with the timeout removed.

## Design decisions and limits

- At absolute tick 200000 the driver feeds the interrupt, observes the clear
  request, and supplies the write receipt. At 220000 B becomes ready. The
  eager transition emits StartB immediately. The gated state retains readiness
  until the matching acknowledgement at 280000. The driver records the
  successful synthetic write separately in each run.
- Safety asks whether a B write followed valid confirmation. A silent client
  can satisfy safety vacuously. Progress checks whether a required write
  happened on its triggering input. A timeout hold needs its own observed
  effect at the logical expiry. Uniqueness checks the number of writes.
- The receipt establishes that a clear was written and starts the
  acknowledgement budget. Starting the timer at the request would charge the
  peer for local write delay. A failed write terminates the attempt.
- The engine processes each input in insertion order. Equal timestamps still
  identify two events. In either ready/ack order, only the second input has
  both facts available. Expiry wins at the exact deadline.
- This covers a single interruption cycle on one stream and demonstrates
  client ordering and logical wait in synthetic schedules. Claiming handset
  behavior, audible loss, or real acknowledgement latency would require an
  instrumented live call and transport/playback observations. Day 2's
  integration boundary is a local WebSocket adapter that supplies actual
  write receipts and protocol events, plus an official CLI compatibility test.
