# Day 9 audio validation

## Codec differential

`vt_wire::encode_mulaw_audioop_312` specifies the CPython 3.12
`audioop` rounding profile. The converter widens PCM16 before the
signed shift, takes the magnitude in the resulting 14-bit domain, then
applies bias, clipping, segment and mantissa extraction, and the sign
mask. Tests cover zero, sign, segment boundaries, saturation, monotone
decoded magnitudes on both signs, and a SHA-256 of the entire 65,536-byte
table. The existing synthetic fixture tags continue to identify the
established A, B and C test turns.

The extracted checker verifies the pinned Python source hash
`61451af2800815d35e9c61598dd1b25d0045fad36d37ea521551968b59ec60a4`
before evaluating its two conversion functions. It encodes every signed
PCM16 input in ascending order from −32,768 to 32,767. FFmpeg receives
the same single-channel little-endian PCM. Our execution used little-endian
CPython **3.12.14** and FFmpeg **7.1.5-0+deb13u1**. The handoff's earlier
measurement used CPython 3.12.16 and FFmpeg 7.1.6.

| Encoder | Differed from audioop, all 65,536 inputs | Differed where both references agreed, 65,024 inputs | Distinct output bytes |
| --- | ---: | ---: | ---: |
| Rust | 0 | 0 | 255 |
| Python audioop | 0 | 0 | 255 |
| FFmpeg | 512 | 0 | 255 |
| Pinned Python example | 59,680 | 59,168 | 192 |

Rust matched all 65,536 audioop bytes. FFmpeg and audioop disagreed on
512 code points and agreed on 65,024. The checker reports both sets.
The Rust digest was
`81d633c9e6972a18c74a58720b96cb8ca0bdd096d4060b646dd708c3b846019a`.
Flipping one bit in the Rust table at PCM zero produced one mismatch
and made the unchanged checker exit 1.

For zero PCM, the example produced `0xFB` and Rust, audioop and FFmpeg
produced `0xFF`. Repeating either output 160 times yields a 20 ms
payload by the declared frame format. The wire test observed both
as in-range frames. Codec conformance comes from the known PCM input
and comparison above. The code-point sweep gives no speech-quality
measurement.

## Wire diagnostics

Supply `--audio-diagnostics` to `vt test` for a metadata-only
`audio.json` beside `peer.jsonl` and `report.json`. Parsed
`playAudio` frames contribute at receipt. The peer verifies the
declared `audio/x-mulaw` and 8 kHz format, checks the encoded bound,
and decodes Base64 once. Decoded payloads must have 1 to 8,192 bytes.
Unsupported format, invalid Base64, empty payload and oversized payload
have distinct counters. Unsupported declarations are counted before
payload inspection. Malformed JSON or invalid envelope field types stay
in the existing protocol report.

For a plausible complete RIFF/WAVE payload the report counts a
container candidate. Detection checks the RIFF size, WAVE signature,
chunk sizes and padding, format metadata, and data alignment. Candidate
bytes are excluded from the nominal raw-duration summary. A complete
container must fit in one payload. A RIFF prefix, split or inconsistent
header can still contribute to the nominal duration when the declared raw
format and Base64 validate. The scanner keeps no bytes across frames.
Durations use the declaration and decoded byte count. For supported
µ-law, 160 bytes yields 20,000 µs and 480 yields 60,000 µs. The
20–60 ms range is advisory. [Audio format reference](https://www.vobiz.ai/docs/xml/stream/audio-formats)

The controlled socket test observed 13 `playAudio` frames. It recorded
one unsupported format, one invalid Base64 payload, one empty payload,
one oversized payload and one complete WAVE candidate. Of the eight
remaining frames, four were short, three in range and one long.
The observed nominal range was 1,500–60,125 µs. Split and malformed
WAVE controls produced zero additional candidates. The test compared
reports and exit codes with diagnostics enabled and disabled. A valid
wire-only advisory run retained a protocol pass.

The sidecar stores only counts and duration extrema. The integration
test checks that stream identity, endpoint, marker canaries and test
payloads stay out of exported evidence. The ledger and session report
supply termination and protocol context. The peer derives duration
from the declared format, so independently validating the sender's
channel layout, real sample rate or what a caller heard requires other
evidence.

## Reproduce

Use the cached Python 3.12 environment with websockets 16.0 and the verified
example from Day 7. See Day 7 for the pinned download and verification
commands if the file is absent. [Day 7 reproduction](day-7-results.md)

```bash
mkdir -p target/day9
cargo run --quiet --locked -p vt-wire --example mulaw_table > target/day9/rust.mulaw
target/day7/venv/bin/python scripts/day9/check_codec.py --agent target/day7/agent.py --rust-table target/day9/rust.mulaw > target/day9/measured.json
python3 - <<'PY'
from pathlib import Path
data = bytearray(Path('target/day9/rust.mulaw').read_bytes())
data[32768] ^= 1
Path('target/day9/negative.mulaw').write_bytes(data)
PY
result=0
target/day7/venv/bin/python scripts/day9/check_codec.py --agent target/day7/agent.py --rust-table target/day9/negative.mulaw > target/day9/negative.json || result=$?
test "$result" -eq 1
cargo test --locked -p vt --test external_peer audio_diagnostics -- --nocapture
```

With a controlled application listening on a numeric loopback address,
enable diagnostics in a fresh output directory.

```bash
cargo run --locked -p vt -- test ws://127.0.0.1:8000/media \
  --profile vobiz-barge-in --audio-diagnostics --out target/day9/manual-01
```

On the Day 9 revision, all 121 workspace Rust tests passed, including
the eight-case Rust WebSocket matrix. Formatting, strict Clippy and
diff checks passed. The unchanged Day 8 Python runner matched 8/8 and
the pinned Day 7 Python matrix matched 7/7.

The existing CI runs the exhaustive offline Rust digest, the controlled
audio check, the Rust and Python Day 8 matrices and the official CLI
smoke. FFmpeg and the pinned example are needed for the separate,
opt-in differential command above.

```bash
cargo fmt --all -- --check
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo test --workspace --locked
git diff --check
cargo build --locked -p vt
target/day7/venv/bin/python scripts/day8/run_day8.py --vt target/debug/vt --out target/day9/day8-01
target/day7/venv/bin/python scripts/day7/run_matrix.py --vt target/debug/vt --agent target/day7/agent.py --out target/day9/day7-01
```
