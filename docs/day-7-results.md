# Day 7 external Vobiz peer

The Day 7 branch starts from main at
`5b233e8cb8b46d01039ef168c344a32c73011105`, after PR #6. The Rust peer
connects directly to a numeric loopback address. The Python files under
`scripts/day7/` are the supplied target and independent acceptance runner,
copied without changes.

## Run the pinned matrix

```bash
mkdir -p target/day7
python3.12 -m venv target/day7/venv
target/day7/venv/bin/python -m pip install websockets==16.0
curl -fsSL https://raw.githubusercontent.com/vobiz-ai/Vobiz-Python-Voice-API-Example/c91f8488acd411d54f2e27d13f5cba603c163a44/agent.py -o target/day7/agent.py
printf '%s\n' '61451af2800815d35e9c61598dd1b25d0045fad36d37ea521551968b59ec60a4  target/day7/agent.py' | sha256sum -c -
cargo build --locked -p vt
target/day7/venv/bin/python scripts/day7/run_matrix.py --vt target/debug/vt --agent target/day7/agent.py --out target/day7/run-01
```

Use a fresh output path each time. The recorded verification used Python
3.12.14, websockets 16.0, and the exact pinned source hash. Only the target's
synthetic local providers were active. The upstream source and generated
reports remain under ignored `target/`. The Rust peer never sees the
prediction file or the Python target's internal timeout signal.

## Observed matrix

The final run matched **7/7** predictions. Timing columns are elapsed
microseconds from the peer's valid clear receipt. A dash means the
observation was absent.

| Example variant | Configured ack | Exit and code | First B | Ack begin | Ack done | B before ack |
| --- | ---: | --- | ---: | ---: | ---: | ---: |
| Original | 80 ms | 1 missing_stream_id | — | — | — | — |
| ID correction | 0 ms | 0 observed_after_ack | 21,117 | 66 | 104 | — |
| ID correction | 80 ms | 1 observed_before_ack | 21,383 | 80,705 | 80,752 | 59,322 |
| ID correction | 250 ms | 1 observed_before_ack | 21,462 | 251,013 | 251,073 | 229,551 |
| Gated control | 80 ms | 0 observed_after_ack | 82,004 | 81,443 | 81,495 | — |
| Gated control | 250 ms | 2 no_b_observed | — | 251,417 | 251,473 | — |
| Gated control | None | 2 no_b_observed | — | — | — | — |

In the original case, the peer counted 100 A frames and two B frames
with 102 missing stream IDs. First B was observed at sequence 204 and
1,245,202 µs from the connection clock. There was no valid clear to use
as a timing origin. Ordering remained inconclusive.

The corrected 80 ms case recorded clear #104 at 1,222,065 µs, B #106
at 1,243,448 µs, ack begin #110 at 1,302,770 µs, and ack completion
#111 at 1,302,817 µs. The gap measures two observations at the peer.
The gated target's local 120 ms control timed out in the 250 ms and
omitted cases. The peer independently reported only that it saw no B.

### 60-second walkthrough

1. Run the matrix and open the original report. The tagged audio appears
   in the counts, but the missing stream ID takes priority and there
   is no valid clear.
2. Compare the ID-only runs. With an immediate acknowledgement, B arrives
   after the peer's send. With an 80 ms or 250 ms hold, B is visible while
   the peer is still withholding the acknowledgement.
3. Compare the gated control. The same 80 ms hold yields B after the send.
   At 250 ms and with no response, the external observation alone cannot
   establish why B is absent.

## Boundaries and verification

The socket accepts only `ws` with a numeric loopback address and explicit
port. The handshake uses an already-connected socket and never follows
redirects. Connect and handshake waits are each capped at two seconds.
The peer allows three seconds for startup and observes for about 1.75 s
after sending its first media frame, within a six-second session limit.
Individual writes and closing are bounded. The peer caps message and frame
size at 64 KiB, the ledger at 1,024 observations, and the marker queue at
32 entries. There is one write in flight. Connection errors and exported
observations contain typed metadata only.

For valid audio, the virtual playout tail advances by 125 µs per decoded
byte from the later of receipt or the previous tail. Clear cancels markers
still pending at receipt. A marker due at that instant is eligible to
complete. The separate ack timer does not advance playout. Readable
traffic is processed before further progress on an in-flight send.
A receipt between ack send begin and completion is inconclusive.
Sequence resolves equal microsecond timestamps.

The independent audit reports protocol and ordering separately. A pass
requires tagged B after the peer completed its send, with sufficient
capture and protocol evidence. It does not establish when the application
read the ack. Generic mode leaves turn identity unknown. The single-clear
scope, fixture tags, and measured loopback timing provide no handset
playback, audible clipping, production failure, or provider latency evidence.

The socket regression first failed with exit 2 where witnessed early B
required exit 1. The same test passed after implementing the ordering
evaluator. All 100 Rust tests, formatting, strict Clippy and diff checks
passed locally. The existing workspace CI includes the Rust tests. The
independent Python matrix runs separately from that suite. The core,
client trace v1 format, and auditor dependency boundary are preserved.
