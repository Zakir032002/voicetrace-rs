"""Independent controlled WebSocket application and assertions for the proposed two-clear-v1 profile.

Requires Python 3.12 and websockets 16.0. No Vobiz account, application source or media.
Only the application knows the scenario. The peer receives the URL, profile and two delays.
"""
import argparse
import asyncio
import base64
import json
import sys
from pathlib import Path

import websockets

# name, ack delays in ms, expected overall exit, verdict reason, ordered cycle reasons.
AFTER = "observed_after_ack"
EARLY = "observed_before_ack"
CASES = [
    ("both_gated", "80,80", 0, "all_cycles_pass", [AFTER, AFTER]),
    ("stale_gate", "80,80", 1, EARLY, [AFTER, EARLY]),
    ("first_early", "80,80", 1, EARLY, [EARLY, AFTER]),
    ("second_silent", "80,none", 2, "no_replacement_observed", [AFTER, "no_replacement_observed"]),
    ("second_ungated", "80,none", 1, "observed_without_ack", [AFTER, "observed_without_ack"]),
    ("overlap", "80,80", 2, "ambiguous_clear", None),
    ("one_cycle", "80,80", 2, "missing_cycle", [AFTER]),
    ("retired_b", "80,80", 1, "retired_turn_audio", [AFTER, "retired_turn_audio"]),
]
TAGS = {"a": 0xDE, "b": 0x5E, "c": 0x3C}
CANARY = "private-day8-marker-"


def check(ok, why):
    if not ok:
        raise ValueError(why)


async def application(ws, scenario):
    start = json.loads(await ws.recv())
    check(start["event"] == "start" and "streamId" not in start, "nested start")
    sid = start["start"]["streamId"]
    pending = set()
    played = set()
    n_ack = 0
    stamps = []

    async def send(event, **fields):
        await ws.send(json.dumps(dict(event=event, streamId=sid, **fields)))

    async def audio(tag, frames, checkpoint=True):
        payload = base64.b64encode(bytes([TAGS[tag]]) * 160).decode()
        for _ in range(frames):
            await send("playAudio", media=dict(contentType="audio/x-mulaw", sampleRate=8000, payload=payload))
        if checkpoint:
            name = CANARY + tag
            pending.add(name)
            await send("checkpoint", name=name)

    def receive(text):
        nonlocal n_ack
        msg = json.loads(text)
        kind = msg["event"]
        if kind == "media":
            check(msg["streamId"] == sid, "media stream mismatch")
            value = msg["media"]["timestamp"]
            check(isinstance(value, str) and value.isdigit(), "wire timestamp must be a numeric string")
            stamps.append(int(value))
            check(stamps[-1] >= stamps[0] and stamps[-1] - stamps[0] <= 6000, "expected wire milliseconds")
        elif kind == "clearedAudio":
            check(msg["streamId"] == sid, "wrong ack stream")
            n_ack += 1
        elif kind == "playedStream":
            check(set(msg) == {"event", "name"}, "playedStream must contain only event and name")
            check(msg["name"] in pending, "cancelled, duplicate or unknown marker")
            pending.remove(msg["name"])
            played.add(msg["name"])
        else:
            raise ValueError("unexpected peer event")
        return kind

    async def until(kind):
        while receive(await ws.recv()) != kind:
            pass

    async def clear():
        pending.clear()
        await send("clearAudio")

    await audio("a", 100)
    await until("media")
    await clear()
    if scenario == "overlap":
        await clear()
    else:
        if scenario == "first_early":
            await audio("b", 30)
        await until("clearedAudio")
        if scenario != "first_early":
            await audio("b", 30)
        if scenario != "one_cycle":
            await clear()
            if scenario in ("stale_gate", "second_ungated"):
                await audio("c", 2)
            elif scenario != "second_silent":
                await until("clearedAudio")
                if scenario == "retired_b":
                    await audio("b", 1, checkpoint=False)
                await audio("c", 2)

    async for raw in ws:
        receive(raw)
    if scenario == "overlap":
        check(n_ack <= 1, "ambiguous clears must not both be acknowledged")
        return
    expected = 1 if scenario in ("one_cycle", "second_ungated", "second_silent") else 2
    check(n_ack == expected, "wrong ack count")
    check(len(stamps) >= 2, "no paced media")
    expected_played = set() if scenario == "second_silent" else {CANARY + ("b" if scenario == "one_cycle" else "c")}
    check(played == expected_played, "wrong checkpoint retirement or completion")


def verify(case, rc, doc, rows):
    name, delays, expected, reason, codes = case
    check(rc == expected, "unexpected process exit")
    check(doc["verdict"] == ["PASS", "FAIL", "INCONCLUSIVE"][expected], "wrong verdict")
    check(doc["code"] == reason and doc["source"] == "external_loopback", "wrong reason or source")
    check(doc["dropped"] == 0 and 0 < len(rows) <= 1024, "incomplete evidence")
    check(all(r["seq"] == i for i, r in enumerate(rows, 1)), "ledger sequence")
    check(all(a["us"] <= b["us"] for a, b in zip(rows, rows[1:])), "ledger clock")
    check(CANARY not in json.dumps([doc, rows]), "marker leaked")
    clears = [r["seq"] for r in rows if r["event"] in ("clear_rx", "additional_clear_rx")]
    check(len(clears) == (1 if name == "one_cycle" else 2), "wrong number of clears")
    if name == "overlap":
        check(not any(r["event"] == "ack_done" and r["seq"] < clears[1] for r in rows),
              "overlap control did not overlap")
        check(not any(c["code"] == AFTER for c in doc["cycles"]), "ambiguous clear credited")
        return
    check([c["code"] for c in doc["cycles"]] == codes, "cycle verdicts")
    last = 0
    for index, cycle in enumerate(doc["cycles"], 1):
        check(cycle["cycle"] == index, "wrong cycle label")
        points = cycle["witness"]
        clear, begin, done, rx = (points[k] for k in ("clear_rx", "ack_begin", "ack_done", "first_rx"))
        tag = "b" if index == 1 else "c"
        for pt, kind in ((clear, "clear_rx"), (begin, "ack_begin"), (done, "ack_done"), (rx, "audio_rx")):
            if pt is None:
                continue
            check(last < pt["seq"] <= len(rows), "stale witness from another cycle")
            row = rows[pt["seq"] - 1]
            check(row["event"] == kind and row["us"] == pt["us"], "witness not in ledger")
            if kind == "audio_rx":
                check(row["turn"] == tag, "wrong replacement identity")
        check(clear is not None and clear["seq"] == clears[index - 1], "wrong clear")
        end = clears[index] - 1 if index < len(clears) else len(rows)
        window = rows[clear["seq"]:end]
        for kind, pt in [("ack_begin", begin), ("ack_done", done), ("audio_rx", rx)]:
            observed = [r["seq"] for r in window if r["event"] == kind
                        and (kind != "audio_rx" or r.get("turn") == tag)]
            if kind == "audio_rx":
                observed = observed[:1]
            check(observed == ([] if pt is None else [pt["seq"]]), "wrong first receipt or ack")
        delay = delays.split(",")[index - 1]
        if delay == "none":
            check(begin is None and done is None, "invented ack")
        else:
            check(clear["seq"] < begin["seq"] < done["seq"], "invalid acknowledgement order")
            check(begin["us"] - clear["us"] >= int(delay) * 1000, "ack before scheduled delay")
        expected_gap = None
        if cycle["code"] == EARLY:
            check(clear["seq"] < rx["seq"] < begin["seq"], "expected early receipt")
            expected_gap = begin["us"] - rx["us"]
        elif cycle["code"] in (AFTER, "retired_turn_audio"):
            check(done["seq"] < rx["seq"], "expected receipt after send")
            if cycle["code"] == "retired_turn_audio":
                check(any(r["event"] == "audio_rx" and r.get("turn") == "b"
                          for r in rows[done["seq"]:rx["seq"] - 1]), "retired B absent")
        elif cycle["code"] == "observed_without_ack":
            check(clear["seq"] < rx["seq"], "missing replacement")
        else:
            check(rx is None, "invented replacement")
        check(cycle["early_by_us"] == expected_gap, "wrong gap")
        last = max(pt["seq"] for pt in (clear, begin, done, rx) if pt is not None)


async def run_case(case, vt, dest):
    name, delays, *_ = case
    result = asyncio.get_running_loop().create_future()
    async def handle(ws):
        try:
            await application(ws, name)
        except Exception as exc:
            result.set_result(exc)
        else:
            result.set_result(None)
    async with websockets.serve(handle, "127.0.0.1", 0, close_timeout=1, max_size=65536) as server:
        url = f"ws://127.0.0.1:{server.sockets[0].getsockname()[1]}/media"
        proc = await asyncio.create_subprocess_exec(
            str(vt.resolve()), "test", url, "--profile", "vobiz-barge-in",
            "--fixture", "two-clear-v1", "--ack-delays-ms", delays, "--out", str(dest),
            stdout=asyncio.subprocess.DEVNULL)
        try:
            rc = await asyncio.wait_for(proc.wait(), 10)
            check(rc == case[2] and (dest / "report.json").is_file(), f"{name} exit {rc} or missing report")
            outcome = await asyncio.wait_for(result, 2)
            if outcome is not None:
                raise outcome
        finally:
            if proc.returncode is None:
                proc.kill()
                await proc.wait()
    for path in (dest / "report.json", dest / "peer.jsonl"):
        check(path.stat().st_size <= 2_097_152, "oversize output")
    doc = json.loads((dest / "report.json").read_text())
    rows = [json.loads(line) for line in (dest / "peer.jsonl").read_text().splitlines()]
    verify(case, rc, doc, rows)
    print(f"{name:18} {doc['verdict']:13} {doc['code']}", flush=True)


async def main():
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument("--vt", required=True, type=Path)
    p.add_argument("--out", required=True, type=Path)
    args = p.parse_args()
    check(args.vt.is_file(), "build vt first")
    args.out.mkdir(parents=True, exist_ok=False)
    for case in CASES:
        await run_case(case, args.vt, args.out / case[0])
    print("8/8 predicted outcomes matched, including negative and inconclusive controls.")


if __name__ == "__main__":
    try:
        asyncio.run(main())
    except (OSError, ValueError, TypeError, KeyError, TimeoutError) as exc:
        sys.exit(f"Day 8 check failed ({type(exc).__name__}): {exc}")
