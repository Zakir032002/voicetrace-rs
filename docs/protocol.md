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

## Day 2 WebSocket adapter

| Input or decision | Adapter action | Evidence |
| --- | --- | --- |
| start and first media | Validate the JSON and inbound mono 8 kHz mu-law. Keep the opaque wire stream ID and assign a fresh generation and a per-engine numeric alias. | A valid first media message begins the 40-frame A batch. |
| checkpoint a1 | Write and flush the checkpoint, then arm the scripted interrupt for 200 ms later. | A matching playedStream(a1) goes to the engine. The official CLI answers immediately, so it can be observed before the interruption. |
| Interrupt → CancelA, RequestClear | Retire any A work and write one clearAudio. Feed ClearWritten only after send and flush return successfully. | The clear deadline starts at the local receipt. Failure or a partial write feeds ClearWriteFailed and ends the attempt. |
| ReplyReady(B) and clearedAudio | Feed readiness at the observation tick once the 20 ms readiness timer is due. Map the first matching wire acknowledgement during the clear window to the current engine connection. | The engine alone authorizes B. The adapter schedules AdvanceTo for a silent peer and records the engine's timeout effect. |
| StartB → playAudio and checkpoint b1 | Write 20 B frames and the B checkpoint. Record the first B frame only after its local write succeeds. | The effect and the successful write have distinct observation indices. B's marker has separate adapter correlation. |
| playedStream(b1) and WebSocket Close | Accept b1 only while waiting for that written marker. Write one stop, wait for the peer's normal Close, and flush the close response. | Early disconnect and missing b1 have distinct incomplete outcomes. An inbound JSON stop is unnecessary. |

Each successful write is a local transport observation. The CLI's checkpoint
responses and the loopback reports provide protocol evidence. They do not
measure audible playback.

The HTTP and upgrade stage is limited to two seconds and 16 concurrent HTTP
connections. Each service permits one upgraded session at a time. Start,
application sends, the full session, b1, and normal shutdown have independent
bounds. Upgraded WebSocket frames and reassembled messages are capped at
64 KiB. Inbound audio may have variable chunk size up to 8 KiB decoded. Outgoing
frames each carry 160 decoded bytes in 216 characters of padded Base64.

The Vobiz documentation requests returned HTTP 403 during Day 2. The adapter
uses the official CLI source for the frame shapes and was exercised against
published CLI 0.1.3. [Official CLI frame builders and test handler](https://github.com/vobiz-ai/Vobiz-CLI/blob/main/src/commands/streams.ts#L45-L329)
