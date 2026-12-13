"""Generate synthetic v1 audit fixtures. Optional second argument runs a built vt."""
import hashlib
import json
import subprocess
import sys
from pathlib import Path


def line(obj):
    return (json.dumps(obj, separators=(",", ":"), ensure_ascii=True) + "\n").encode()


def encode(events, outcome="completed", dropped=0, gap=False):
    header = dict(kind="header", version=1, source="synthetic", policy="gated",
                  clock="us", deadline_us=120000, generation=1, stream="s1")
    parts = [line(header)]
    events = events + [(events[-1][0], "session_end")]
    for i, (us, event) in enumerate(events, 1):
        row = dict(kind="event", seq=i + int(gap and i >= 4), us=us, event=event)
        if event == "session_end":
            row["outcome"] = outcome
        parts.append(line(row))
    body = b"".join(parts)
    footer = dict(kind="footer", rows=len(events), dropped=dropped,
                  sha256=hashlib.sha256(body).hexdigest())
    return body + line(footer)


def cases():
    pre = [(0, "session_started"), (1000, "a1_written"), (201000, "interrupt"),
           (201000, "clear_requested"), (201000, "clear_written")]
    ready, ack = (221000, "ready_b"), (281000, "clear_ack_rx")
    release = [(281000, "start_b"), (281000, "first_b_written")]
    tail = [(282000, "b1_written"), (283000, "b1_played"),
            (284000, "stop_written"), (285000, "peer_closed")]
    normal = pre + [ready, ack] + release + tail
    good = encode(normal)
    early = pre + [ready, (221000, "start_b"), (221000, "first_b_written"), ack] + tail
    late = pre + [ready, (321000, "clear_ack_rx"), (321000, "start_b"),
                  (321000, "first_b_written")]
    hold = pre + [ready, (321000, "clear_timeout")]
    return {
        "safe": (0, good),
        "ack_first": (0, encode(pre + [(211000, "clear_ack_rx"),
                          (281000, "ready_b")] + release + tail)),
        "early": (1, encode(early)),
        "same_tick_early": (1, encode(pre + [ready] + release + [ack] + tail)),
        "wrong_stream": (1, encode(pre + [ready, (261000, "other_stream_ack_rx")]
                                  + release + tail)),
        "duplicate_start": (1, encode(pre + [ready, ack, release[0]] + release + tail)),
        "at_deadline": (1, encode(late, "disconnected")),
        "safe_hold": (0, encode(hold, "clear_timeout")),
        "stuck": (1, encode(pre + [ready, ack], "completed")),
        "truncated": (2, good[:good.rfind(b'{"kind":"footer"')]),
        "bad_hash": (2, good.replace(b'"us":1000,', b'"us":1001,', 1)),
        "gap": (2, encode(normal, gap=True)),
        "dropped": (2, encode(normal, dropped=1)),
        "partial_write": (2, encode(pre + [ready, ack, release[0],
                                (281000, "b_write_unknown")], "audio_write_failed")),
        "time_reversed": (2, encode(pre + [ack, ready] + release + tail)),
        "invalid_early": (2, encode(early, dropped=1)),
    }


def main():
    root = Path(sys.argv[1])
    root.mkdir(parents=True, exist_ok=True)
    for name, (expected, data) in cases().items():
        path = root / (name + ".jsonl")
        path.write_bytes(data)
        if len(sys.argv) == 2:
            print(name, "expected", expected)
            continue
        run = subprocess.run([sys.argv[2], "audit", str(path), "--json"],
                             capture_output=True, timeout=5, check=False)
        if run.returncode != expected:
            raise SystemExit(f"{name} expected {expected}, got {run.returncode}")
        report = json.loads(run.stdout)
        if report["verdict"] != ("PASS", "FAIL", "INCONCLUSIVE")[expected]:
            raise SystemExit(f"{name} unexpected verdict")
        if not report.get("code"):
            raise SystemExit(f"{name} missing reason code")
        if name == "early" and (report.get("witness_seq") != 8 or
                                report.get("ack_seq") != 9 or
                                report.get("early_by_us") != 60000):
            raise SystemExit("early case missing precise evidence")
        if name == "safe_hold" and report["code"] != "safe_hold":
            raise SystemExit("timeout must be explicit")
        print(name, run.returncode, report["code"])


if __name__ == "__main__":
    main()
