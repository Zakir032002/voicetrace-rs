# Inspect a voice interruption in one minute

[Quickstart](../README.md#run-the-demo) · [Recorded measurements](day-10-results.md) · [Protocol mapping](protocol.md)

## Follow the evidence

Start with the HTML report printed by `bash scripts/demo_day10.sh`. This walkthrough starts after the build.

| Time | Action | What it establishes |
| --- | --- | --- |
| 0–15 s | Compare cycle 1 in `stale_gate` and `both_gated`. | Both applications waited for the first acknowledgement. A one-cycle test would miss the difference. |
| 15–30 s | Compare cycle 2. Find the first C receipt and ACK 2 begin or completion. | In the failure, C reached the peer before the send began. In the control, it reached the peer after the send completed. |
| 30–45 s | Read the `retired_b` entry under the other cases. | Cycle 2 fails because B returned. C still has its own valid `observed_after_ack` ordering. |
| 45–60 s | Compare `second_ungated` with `second_silent`. | With ACK 2 omitted, observing C establishes a violation. Silence alone leaves the result inconclusive. Neither has a numeric gap. |

## Captured default run

![Generated report showing C arriving 80,632 µs before ACK 2 began in stale_gate and 252 µs after ACK 2 completed in both_gated.](assets/report.png)

This cropped Chromium screenshot uses the default controlled loopback run
at revision `41ef77046349e882438b6f2356026cf2656a9148`. The independent runner matched 8/8 predictions
with one pass, four failures and three inconclusive results. In this run,
early C arrived at sequence 141 and 84,814 µs, before ACK 2 began at
sequence 145 and 165,446 µs. In the control, ACK 2 completed at sequence 142
and 164,981 µs, before C at sequence 143 and 165,233 µs.

The terminal replay uses selected lines and time offsets recorded during
that same local run. Its elapsed time starts with the first case.
[Watch the recorded terminal output](assets/demo.gif)

The renderer and independent checker now verify retired B throughout
cycle 2, including frames received after the first C. Both regression
tests reproduced the contradiction using temporary copies of the
archived Day 10 Rust ledger. After the fix, all ten report tests
passed on the archived ledger and the fresh run. Rerendering the
fresh run reproduced the share folder byte for byte.

## Check the arithmetic

The [recorded run](day-10-results.md#clean-checkout-result) used a separate peer clock for each case. Sequence numbers resolve ties.

| Case | Earlier event | Later event | Difference |
| --- | --- | --- | ---: |
| `stale_gate` | C #141 at 84,611 µs | ACK begin #145 at 165,329 µs | 80,718 µs early |
| `both_gated` | ACK complete #142 at 164,836 µs | C #143 at 165,066 µs | 230 µs after |

A frame observed during an ACK send cannot establish either order. Comparing the two rows as a latency improvement would conflate two runs and two different timing boundaries.

To inspect your own evidence, run from the repository root with the demo environment active. Paste the path ending in `share/index.html` when prompted, omitting the word `Open`. The command verifies the bundle before printing selected metadata.

```bash
read -r -p 'Path to share/index.html > ' REPORT &&
RUN="$(dirname -- "$(dirname -- "$REPORT")")" &&
python scripts/day10/check_bundle.py "$RUN/day8" "$RUN/share" &&
python - "$RUN" <<'PY'
import json
import sys
from pathlib import Path

run = Path(sys.argv[1])
cases = json.loads((run / "share/summary.json").read_text())["cases"]
for name in ("stale_gate", "both_gated", "retired_b"):
    case = cases[name]
    second = case["cycles"][1]
    print(name, second["code"], second["replacement_ordering"])
    points = dict(second["witness"], retired_b=case["retired_b_rx"])
    rows = (run / "day8" / name / "peer.jsonl").read_bytes().splitlines()
    for seq, label, us in sorted((p["seq"], k, p["us"]) for k, p in points.items() if p):
        row = json.loads(rows[seq - 1])
        if (row["seq"], row["us"]) != (seq, us):
            raise SystemExit("Mismatched witness")
        print(f"  #{seq} {us:>8} us  {label}  {row['event']}")
PY
```

## Verify a shared report

Point this command at the share folder to check the saved digests for
HTML and JSON. Use GNU `sha256sum`.

```bash
(cd /path/to/share && sha256sum --check --strict SHA256SUMS)
```

Use a trusted copy of the manifest to verify the files you received.
Keep the original run directory to check the report's witnesses
against the event ledger.

## Architecture

The external peer and deterministic lab have separate inputs. The peer connects to an application and observes the socket. The lab controls a simulated clock and can replay a policy decision exactly.

```mermaid
flowchart TD
    A["Controlled Python application"] <-->|"Local WebSocket"| B["vt test and vt-wire"]
    B --> C["Ordered peer observations"]
    C --> D["vt-audit checks each clear window"]
    C --> E["peer.jsonl"]
    D --> F["report.json"]
    E --> G["Python runner checks predictions"]
    F --> G
    G --> H["Renderer and independent bundle check"]
    H --> I["HTML, summary JSON and SHA-256 manifest"]
```

The Rust peer receives the timing configuration. The independent Python application selects the behavior under test. A passing control must have the right replacement in the right window. Knowing that the previous cycle passed is insufficient.

| Component | Responsibility |
| --- | --- |
| [vt](../crates/vt) | CLI commands for external tests, serving, audit, replay and reduction |
| [vt-wire](../crates/wire) | WebSocket I/O, peer observations, framing and media diagnostics |
| [vt-trace](../crates/trace) | Evidence types and bounded trace format |
| [vt-audit](../crates/audit/Cargo.toml) | Independent interpretation of evidence without dependencies on core, wire or lab |
| [vt-core](../crates/core) | Deterministic release decisions in the reference client |
| [vt-lab](../crates/lab) | Synthetic schedules, paired replay and reduction |

### Two ways to handle the second clear

```mermaid
sequenceDiagram
    participant App as Controlled application
    participant Peer as Rust peer
    participant Log as Ordered observations
    App->>Peer: clearAudio for the second interruption
    Peer->>Log: Clear 2 received
    alt Reply released early
        App->>Peer: playAudio C
        Peer->>Log: First C received
        Peer->>Log: ACK 2 send begins
        Peer->>App: clearedAudio
        Peer->>Log: ACK 2 send completes
    else Gated control
        Peer->>Log: ACK 2 send begins
        Peer->>App: clearedAudio
        Peer->>Log: ACK 2 send completes
        App->>Peer: playAudio C
        Peer->>Log: First C received
    end
```

The arrows show event order at the peer in two different runs. The peer cannot see when application code reads the ACK or what a caller hears. B and C are identifiable because the controlled fixtures use tagged synthetic frames. The [simulator](day-4-results.md) replays synthetic scenarios. Reduction supports three optional fixture fields. External WebSocket ledgers have no automatic conversion to simulator inputs.

## Pinned Python example

This optional experiment uses the verified [upstream Python source](https://github.com/vobiz-ai/Vobiz-Python-Voice-API-Example/blob/c91f8488acd411d54f2e27d13f5cba603c163a44/agent.py) and local speech and model stand-ins. In the activated demo environment, use curl, FFmpeg and little-endian CPython 3.12 with `audioop`. Only the download requires network access after the standard setup.

```bash
(
  set -eu
  mkdir -p target/day10
  sample=$(mktemp -d target/day10/example.XXXXXXXX)
  rev=c91f8488acd411d54f2e27d13f5cba603c163a44
  curl -fsSL "https://raw.githubusercontent.com/vobiz-ai/Vobiz-Python-Voice-API-Example/$rev/agent.py" -o "$sample/agent.py"
  python scripts/day10/build_report.py verify-agent "$sample/agent.py"
  bash scripts/demo_day10.sh --agent "$sample/agent.py"
)
```

The runner checks all seven predictions. The report highlights the original, ID-corrected and gated variants at an 80 ms hold. Only the original uses the unmodified handler. Codec disagreements count input values. They do not estimate the percentage of speech affected.

## Connect a local application

Start a compatible loopback application separately, then substitute its numeric address and explicit port. Use a fresh output path.

```bash
mkdir -p target/manual
probe=$(mktemp -d target/manual/probe.XXXXXXXX)
cargo run --locked -p vt -- test ws://127.0.0.1:8000/media \
  --profile vobiz-barge-in --ack-delay-ms 80 --audio-diagnostics --out "$probe/results"
```

Read `peer.jsonl`, `report.json` and `audio.json`. Generic mode cannot infer turn identity from unknown audio. Duration uses the declared format. A WAVE candidate must fit in one payload. The [official CLI smoke](day-2-results.md) exercises the opposite
direction by connecting the vendor CLI to a local Rust service. To start
that service manually on a free port, use the following command. It exposes
GET `/healthz` and WebSocket GET `/media`.

```bash
cargo run --locked -p vt -- serve --local --bind 127.0.0.1:8080
```

## Engineering notes

| Area | Reference |
| --- | --- |
| Release rule and client timing | [Contract](../SPEC.md) · [Synthetic schedules](day-1-results.md) · [Loopback adapter](day-2-results.md) |
| Independent verification | [Trace format](trace-v1.md) · [Offline audit](day-3-results.md) |
| Reproducing a failure | [Paired replay](day-4-results.md) · [Reduction](day-5-results.md) |
| Performance | [Method, measurements and limitations](day-6-results.md) |
| WebSocket peer | [Pinned example](day-7-results.md) · [Two interruptions](day-8-results.md) |
| Media | [Codec comparison and diagnostics](day-9-results.md) |
| Reviewer demo | [Clean checkout, rerendering and validation](day-10-results.md) |
