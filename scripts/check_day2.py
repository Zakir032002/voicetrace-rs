"""Check a Vobiz CLI streams test report against the local vt session summary."""
import json
import sys
from pathlib import Path


def need(condition, label):
    if not condition:
        raise SystemExit("FAIL " + label)


def load(path):
    try:
        value = json.loads(Path(path).read_text(encoding="utf-8"))
    except (OSError, ValueError):
        raise SystemExit("FAIL unreadable report")
    need(type(value) is dict, "expected JSON object")
    return value


def number(obj, key):
    value = obj.get(key)
    need(type(value) is int and value >= 0, "invalid " + key)
    return value


def verify(cli, app):
    need(cli.get("ok") is True, "CLI result")
    need(cli.get("errors") == [] and cli.get("warnings") == [], "CLI diagnostics")
    need(number(cli, "echoed_frames") == 0, "echo")
    need(cli.get("stop_received") is True, "CLI missed stop")
    need(number(cli, "play_audio_bytes") == 9600, "audio bytes")
    need(number(cli, "received") == 64, "total client commands")
    events, sent = cli.get("events"), cli.get("sent")
    need(type(events) is dict and type(sent) is dict, "CLI counters")
    commands = {"playAudio": 60, "checkpoint": 2, "clearAudio": 1, "stop": 1}
    need(set(events) == set(commands), "command names")
    for key, value in commands.items():
        need(number(events, key) == value, "CLI " + key)
    for key, value in {"start": 1, "playedStream": 2, "clearedAudio": 1}.items():
        need(number(sent, key) == value, "peer " + key)
    media = number(sent, "media")
    need(1 <= media <= 250, "media count for five-second test")
    need(app.get("outcome") == "completed", "app outcome")
    need(app.get("policy") == "gated", "policy")
    need(1 <= number(app, "media_rx") <= media, "app media count")
    for key, value in {"a_frames": 40, "b_frames": 20, "b_starts": 1,
                       "clear_writes": 1, "timeouts": 0}.items():
        need(number(app, key) == value, key)
    order = app.get("order")
    need(type(order) is dict, "event indices")
    keys = ("a1_written", "interrupt", "clear_written", "clear_ack",
            "ready_b", "start_b", "first_b_written", "b1_written",
            "b1_played", "stop_written", "peer_closed")
    values = [number(order, k) for k in keys]
    need(len(set(values)) == len(values), "reused event index")
    for middle in ("clear_ack", "ready_b"):
        chain = ("a1_written", "interrupt", "clear_written", middle,
                 "start_b", "first_b_written", "b1_written", "b1_played",
                 "stop_written", "peer_closed")
        if middle == "ready_b":
            chain = tuple(k for k in chain if k != "clear_written")
        need(all(order[x] < order[y] for x, y in zip(chain, chain[1:])),
             "release order " + middle)
    need(type(app.get("a1_seen_before_interrupt")) is bool, "A status")
    print("PASS local protocol and observed order | 60 audio frames | 9600 bytes")


if __name__ == "__main__":
    need(len(sys.argv) == 3, "expected CLI.json and APP.json")
    verify(load(sys.argv[1]), load(sys.argv[2]))
