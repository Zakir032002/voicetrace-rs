# VoiceTrace JSONL v1

Capture is opt-in for a single upgraded connection. Use the Day 2 loopback
client or the official smoke script to drive the server.

```bash
mkdir -p target/day3
cargo run --locked -p vt -- serve --local --bind 127.0.0.1:8080 \
  --once --summary target/day3/app.json --trace target/day3/session.jsonl
cargo run --locked -p vt -- audit target/day3/session.jsonl --json
```

## Format and ordering

| Record | Required fields | Optional fields |
| --- | --- | --- |
| Header | kind=header, version=1, source=synthetic or loopback, policy=gated, clock=us, deadline_us=120000, positive generation, stream=s1 | build_revision as a 40- or 64-character hexadecimal commit ID |
| Event | kind=event, seq, us, event | outcome only for session_end and required there. deadline_at_us only for clear_timeout. reason only for clear_write_unknown and b_write_unknown. |
| Footer | kind=footer, rows, dropped, sha256 | None |

Each object is UTF-8 JSON terminated by LF. The writer emits compact JSON.
The checksum covers the exact header and event bytes, including their line
terminators, and excludes the footer. The reader checks the checksum on the
original bytes. Whitespace edits therefore invalidate the checksum even if
the JSON still parses. The reader rejects unknown fields and kinds, duplicate
fields, broken framing, data after the footer, and unsupported versions.

The usable event names are `session_started`, `a1_written`, `a1_played`,
`interrupt`, `clear_requested`, `clear_written`, `ready_b`, `clear_ack_rx`,
`other_stream_ack_rx`, `stale_a1`, `ignored_marker`, `start_b`,
`first_b_written`, `b1_written`, `b1_played`, `stop_written`,
`peer_closed`, `clear_timeout`, `clear_write_unknown`, `b_write_unknown`,
and `session_end`. The optional write reason is `write_deadline` or
`send_or_flush_failed`. Session outcomes use the typed Day 2 outcome labels.

Sequence begins at 1 and defines observation order, including when ticks
tie. Ticks are nondecreasing microseconds on the monotonic session clock.
The first event is session_started at zero. A session accepted by the
application uses the same origin as the engine and summary. A failure while
waiting for start uses the upgrade as its origin. The last event is a
single session_end. The footer counts all event rows including session_end.

A clear request, successful flush, received acknowledgement, StartB
authorization and first successful B frame are distinct observations.
Matching, unsolicited and repeated acknowledgements are recorded before the
engine's decision. A mismatched stream produces other_stream_ack_rx without
the foreign identifier. A late clear timer wake records the current
observation tick in us and the engine's exact logical expiry in
deadline_at_us. For an on-time fixture without that optional field, us also
serves as the logical deadline.

## Capture and privacy

The transport constructs enum values at the socket and engine boundaries.
It preserves the Day 2 summary separately. The recorder accepts no raw text,
payloads or identifiers, and the auditor receives only typed trace records.
The stream alias is always s1 and generation is a process-local count. Call
and account IDs, peer stream IDs, headers, audio, DTMF, URLs, peer-supplied
timestamps and close reasons are absent. Relative event timing and outcomes
remain visible, so the format still exposes behavior. An unkeyed SHA-256
digest detects changes to file bytes and provides no producer authentication.

The session preallocates space for 256 observations. Once full it keeps the
recorded prefix and increments dropped for every lost event. The reader
allows at most 4,096 events, 4,096 bytes per line including LF and 2 MiB total.
A nonzero drop count yields INCONCLUSIVE. Capture adds no file I/O to the
socket path. After the session ends, the CLI writes, flushes and syncs an
adjacent temporary file, then publishes the file atomically without replacing
a preexisting name. The auditor rejects the reserved .vt-trace-stage- prefix.
A process crash can lose buffered observations or leave an unpublished file.
This is a bounded local capture, with no crash recovery or durable journal.

## Independent policy audit

`vt-audit` depends on `vt-trace` and serialization utilities. It validates
the whole file before evaluating policy, then folds rows in sequence. The
auditor has no dependency on the decision engine, WebSocket adapter or
summary. It derives the deadline from the successful clear receipt and
accepts a matching acknowledgement only after the receipt and strictly
before expiry. Readiness is independently observed. Both facts must be known
for authorization and for the first successful B frame.

| Exit | Verdict | Evidence |
| ---: | --- | --- |
| 0 | PASS normal_release | Valid release through b1, stop, peer close and completed outcome |
| 0 | PASS safe_hold | Verified timeout at the logical deadline, no timely confirmation or B authorization/write, clear_timeout outcome |
| 1 | FAIL | Proven ordering, uniqueness or progress violation |
| 2 | INCONCLUSIVE | Invalid or incomplete capture, drops, uncertain write, or incomplete session without a proven violation |

For early writes the primary witness is the first violating receipt. A
premature authorization has its own index. A later matching acknowledgement
gives an observed gap, including zero when ticks tie. Where there is no
such acknowledgement, the report carries null. A complete session claiming
success after both prerequisites but without a B receipt is stuck. A
disconnect without a proven violation remains incomplete. A missing footer
prevents policy evaluation even if the visible prefix appears to show an
early write or timeout. [Observed results](day-3-results.md)
