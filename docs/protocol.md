# Day 1 protocol boundary

| Stream message | Direction | Day 1 interpretation |
| --- | --- | --- |
| clearAudio | Client → stream peer | An adapter would translate RequestClear into this command. ClearWritten is a separate local receipt of a successful send. |
| clearedAudio | Stream peer → client | An acknowledgement can satisfy the gate after the receipt, on the current connection generation and stream, before the local deadline. |
| playedStream | Stream peer → client | A named playback checkpoint. The pending a1 belongs to A and is retired at interruption. It cannot confirm a clear or make B ready. |

A checkpoint concerns a particular playback marker. The clear gate concerns
confirmation of an outstanding command on the active stream. Matching the
stream and connection generation keeps prior sockets and unrelated streams
from authorizing B. Day 1 permits one physical clear because its modeled
acknowledgement carries no per-request identifier. Supporting overlapping or
repeated clears would require an explicit correlation or retirement rule.

The 120 ms deadline and wait-for-confirmation policy are lab choices. They
provide no provider latency guarantee. The driver records successful synthetic
writes, with no audio buffer, transport, or actual playback.

The CLI source was inspected for its simulator's command and event names.
The Vobiz documentation endpoints returned HTTP 403 from the cloud machine.
CLI not checked (the executable was unavailable).

- [Clear guidance](https://www.vobiz.ai/docs/xml/stream/clear-audio)
- [Stream events](https://www.vobiz.ai/docs/xml/stream/stream-events)
- [CLI source](https://github.com/vobiz-ai/Vobiz-CLI/blob/main/src/commands/streams.ts)
