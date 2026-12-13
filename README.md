# VoiceTrace-RS

A voice agent is playing reply A when the caller interrupts. The agent requests
a playback clear and prepares reply B. If B is ready first, should the client
send it before the clear is confirmed?

```bash
cargo run --locked -p vt-core --example day1
```

```text
delayed: ready +20000, ack +80000; eager +20000 (risk), gated +80000 (ok)
  added gate wait: 60000 µs
eager ok=6 risk=10 hold=0
gated ok=12 risk=0 hold=4
```

Times are synthetic microseconds relative to interruption. The comparison
tests the ordering of client decisions and synthetic writes. It makes no
claim about audio loss, handset playback, or provider performance.

The Rust core accepts one typed event at a time and emits timestamped effects.
The fixture driver supplies virtual time and records synthetic B writes.
An offline observer checks release safety, progress, uniqueness and timeout
effects. The Python checker independently verifies each CSV row.

```bash
cargo test --workspace --locked
set -o pipefail
cargo run --quiet --locked -p vt-core --example day1 -- --csv | python3 scripts/check_day1.py
```

- [Day 1 contract](SPEC.md)
- [Protocol mapping](docs/protocol.md)
- [Measured results and reproduction commands](docs/day-1-results.md)
