# VoiceTrace-RS

[![CI](https://github.com/Zakir032002/voicetrace-rs/actions/workflows/ci.yml/badge.svg?branch=main)](https://github.com/Zakir032002/voicetrace-rs/actions/workflows/ci.yml)
[Walkthrough](docs/walkthrough.md) · [Architecture](docs/walkthrough.md#architecture) · [Results](docs/day-10-results.md) · [Benchmarks](docs/day-6-results.md)

A Rust WebSocket test peer for voice agents that use the Vobiz streaming protocol. It delays or withholds a clear acknowledgement while continuing to receive audio, then reports which reply arrived and when.

A caller interrupts reply A. The application asks to clear the queued audio before starting B. Then the caller interrupts again. **Does the application wait for a fresh acknowledgement before sending C?**

![Two local runs. Reply C arrived 80.718 ms before ACK 2 began in the failing case and 0.230 ms after ACK 2 completed in the control.](docs/assets/second-interruption.svg)

[Recorded loopback results](docs/day-10-results.md) · Each row is a separate run with a controlled Python application. Timings vary. The peer measures wire order. Handset playback and application ACK-read time remain unmeasured.

## Run the demo

From a clone of this repository, use Bash, Git, Python 3.12 with venv and the [pinned Rust toolchain](rust-toolchain.toml). The first setup downloads dependencies.

```bash
python3.12 -m venv .venv
source .venv/bin/activate
python -m pip install websockets==16.0
cargo fetch --locked
bash scripts/demo_day10.sh
```

The script starts its own loopback applications and runs offline after setup. No Vobiz account, phone number or existing server is required. Open the printed `share/index.html` path in a browser.

```text
8/8 predictions matched. Observed 1 PASS, 4 FAIL, 3 INCONCLUSIVE.
Bundle matches all 8 reports. Early C and retired B witnesses checked.
```

**Why four failures?** The suite deliberately sends audio out of order. A successful run must detect each fault and preserve uncertainty when evidence is missing.

| Open this case | What to check |
| --- | --- |
| `stale_gate` | B waits correctly. C beats the second acknowledgement. |
| `both_gated` | Both replies arrive after their own acknowledgement completes. |
| `retired_b` | C arrives in order, but a frame of B returns after the second clear. The cycle fails. |
| `second_silent` | Neither C nor ACK 2 appears. The peer cannot tell why the application stayed silent. |

The [one-minute walkthrough](docs/walkthrough.md) follows the report down to individual events. The share folder contains HTML, JSON and checksums. Keep raw ledgers and local build files outside the shared bundle. [Verify a shared report](docs/walkthrough.md#verify-a-shared-report)

## Choose an experiment

| Goal | How to run it |
| --- | --- |
| Exercise two interruptions | Run the demo above. [All eight cases](docs/day-8-results.md) |
| Test the pinned Vobiz Python example | Follow the [optional setup](docs/walkthrough.md#pinned-python-example) for seven cases with local stand-ins and a fresh codec comparison. |
| Probe a local application | [Connect the peer](docs/walkthrough.md#connect-a-local-application) to a numeric loopback URL. Generic audio has no trusted turn labels. |
| Compare two release policies | [Replay a synthetic schedule](docs/day-4-results.md) and [reduce a failing fixture](docs/day-5-results.md). |
| Check wire compatibility | [Run the official CLI smoke test](docs/day-2-results.md) against the local Rust service. |

## What the checks cover

- **Wire order.** In a [separate pinned-example run](docs/day-10-results.md#optional-pinned-example), the original handler omitted stream IDs. After a local ID correction, the peer received B 59.334 ms before it began the delayed ACK. With an additional gate, B arrived 0.289 ms after ACK completion.
- **Encoding.** The Rust converter matched CPython 3.12 `audioop` across all 65,536 signed PCM16 inputs. FFmpeg differed from that reference on 512. The default demo checks a saved digest. [Codec comparison and framing limits](docs/day-9-results.md)
- **Simulation.** A [seeded validation sweep](docs/day-6-results.md) exercised 1,152 schedules under two policies. The associated benchmark measures local compute. Network and playback latency require separate measurements.

Independent project using synthetic audio and local WebSocket traffic. Results describe the tested fixtures and pinned revisions.

[Protocol mapping](docs/protocol.md) · [Trace format](docs/trace-v1.md) · [Engineering notes and command index](docs/walkthrough.md#engineering-notes)
