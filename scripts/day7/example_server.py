"""One-session Vobiz example target for an external test peer. See VoiceTrace-Day7.md.
Only synthetic providers are used. No playback/ordering verdict is computed here.
"""
import argparse
import asyncio
import hashlib
import json
import logging
import os
from pathlib import Path
import struct
import sys
from types import ModuleType, SimpleNamespace
from unittest.mock import patch

import websockets

COMMIT = "c91f8488acd411d54f2e27d13f5cba603c163a44"
DIGEST = "61451af2800815d35e9c61598dd1b25d0045fad36d37ea521551968b59ec60a4"
HOST = "127.0.0.1"


class FakeOpenAI:
    """Only the two provider calls are substituted. Agent conversion still runs."""
    def __init__(self, **kwargs):
        self.chat = SimpleNamespace(completions=SimpleNamespace(create=self.chat_result))
        self.audio = SimpleNamespace(speech=SimpleNamespace(create=self.speech))
        self.utterances = 0

    async def chat_result(self, **kwargs):
        await asyncio.sleep(0.020)
        return SimpleNamespace(choices=[SimpleNamespace(message=SimpleNamespace(content="B"))])

    async def speech(self, **kwargs):
        self.utterances += 1
        # Distinct synthetic PCM constants are tags, not a speech quality test.
        # 2 s of A is still pending when the example's 1.2 s timer expires.
        pcm = (struct.pack("<h", 512) * 48000 if self.utterances == 1
               else struct.pack("<h", -512) * 960)
        return SimpleNamespace(read=lambda: pcm)


async def local_stt(ws):
    chunk = await ws.recv()
    if not isinstance(chunk, bytes) or len(chunk) != 160:
        raise ValueError("expected one synthetic media frame")
    await ws.send(json.dumps({"type": "Results", "is_final": True,
                              "channel": {"alternatives": [{"transcript": "interrupt"}]}}))
    # Exactly one final transcript. Drain subsequent paced media without
    # triggering additional model calls or leaving an unbounded receive queue.
    async for _ in ws:
        pass


def envelope_fix(data):
    """In-memory candidate for the pinned example only. No timing changes."""
    changes = [
        ('                self.stream_id = data.get("streamId")\n'
         '                self.call_id = data.get("callId")',
         '                start = data.get("start", data)\n'
         '                if not isinstance(start, dict) or not start.get("streamId"):\n'
         '                    logger.warning("Missing stream ID in start event")\n'
         '                    return\n'
         '                self.stream_id = start["streamId"]\n'
         '                self.call_id = start.get("callId")'),
        ('                    "event": "playAudio",',
         '                    "event": "playAudio",\n'
         '                    "streamId": self.stream_id,'),
    ]
    src = data.decode()
    for old, new in changes:
        if src.count(old) != 1:
            raise ValueError("unexpected upstream layout")
        src = src.replace(old, new)
    if hashlib.sha256(src.encode()).hexdigest() != "b68873c3c47a958ccaeb8d8577c8ef374c5dbadf5616ec25a78715df24f8ade9":
        raise ValueError("unexpected ID-only candidate")
    return src.encode()


def load_agent(data, stt_url, mode, state):
    if hashlib.sha256(data).hexdigest() != DIGEST:
        raise ValueError("agent.py hash mismatch. Use the pinned raw file in DAY7.md")
    if mode != "original":
        data = envelope_fix(data)
    m = ModuleType("vobiz_test_subject")
    deps = {"openai": SimpleNamespace(AsyncOpenAI=FakeOpenAI),
            "dotenv": SimpleNamespace(load_dotenv=lambda: None)}
    with patch.dict(sys.modules, deps):
        exec(compile(data, "pinned-agent.py", "exec"), m.__dict__)
    m.DEEPGRAM_WS_URL = stt_url
    if mode != "gated":
        return m

    # Instrumented positive control for a single pending clear.
    class Gated(m.CallSession):
        """A one-clear positive control. No claim about concurrent interruptions."""
        async def _clear_audio(self):
            self.ack = asyncio.Event()
            await super()._clear_audio()
            self.deadline = asyncio.get_running_loop().time() + 0.120

        async def handle_message(self, raw):
            msg = json.loads(raw)
            if (msg["event"] == "clearedAudio" and msg.get("streamId") == self.stream_id
                    and hasattr(self, "ack")):
                self.ack.set()
            await super().handle_message(raw)

        async def _play_audio(self, data):
            if hasattr(self, "ack"):
                try:
                    async with asyncio.timeout_at(self.deadline):
                        await self.ack.wait()
                    if asyncio.get_running_loop().time() >= self.deadline:
                        raise TimeoutError
                except TimeoutError:
                    state["control_timeout"] = True
                    return
            await super()._play_audio(data)

    m.CallSession = Gated
    return m


def url(server):
    return f"ws://{HOST}:{server.sockets[0].getsockname()[1]}"


async def run(source, variant):
    """Write a JSON readiness line, accept one connection, then report control state."""
    state = {}
    finished = asyncio.Event()
    connected = False
    async with websockets.serve(local_stt, HOST, 0) as stt:
        agent = load_agent(source, url(stt), variant, state)

        async def session(ws):
            nonlocal connected
            if connected:
                await ws.close(1008, "one session only")
                return
            connected = True
            try:
                await agent.handle_connection(ws)
            finally:
                finished.set()

        async with websockets.serve(session, HOST, 0, max_size=65536,
                                    max_queue=32, close_timeout=2) as server:
            print(json.dumps({"event": "ready", "url": url(server) + "/media",
                              "variant": variant}), flush=True)
            await asyncio.wait_for(finished.wait(), timeout=30)
    print(json.dumps({"event": "finished", "variant": variant,
                      "control_timeout": state.get("control_timeout", False)}), flush=True)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--agent", required=True, type=Path, help="unmodified pinned agent.py")
    parser.add_argument("--variant", choices=("original", "envelope", "gated"), required=True)
    args = parser.parse_args()
    logging.disable(logging.CRITICAL)
    try:
        source = args.agent.read_bytes()
        if hashlib.sha256(source).hexdigest() != DIGEST:
            print("Wrong agent.py SHA-256. Check the pinned revision.", file=sys.stderr)
            return 2
        with patch.dict(os.environ, {}, clear=True):
            asyncio.run(run(source, args.variant))
    except (OSError, ValueError, TimeoutError) as exc:
        print("Example fixture failed:", type(exc).__name__, file=sys.stderr)
        return 2
    return 0


if __name__ == "__main__":
    sys.exit(main())
