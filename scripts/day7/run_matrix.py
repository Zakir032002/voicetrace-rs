"""Black-box acceptance runner for Day 7. The Rust binary must implement the CLI in DAY7.md."""
import argparse
import asyncio
import hashlib
import json
from pathlib import Path
import sys

ROOT = Path(__file__).resolve().parent
DIGEST = "61451af2800815d35e9c61598dd1b25d0045fad36d37ea521551968b59ec60a4"
VERDICT = {0: "PASS", 1: "FAIL", 2: "INCONCLUSIVE"}


def require(condition, reason):
    if not condition:
        raise ValueError(reason)


def check(case, exit_code, doc, done):
    require(exit_code == case["exit"], "unexpected vt exit")
    require(doc["verdict"] == VERDICT[exit_code] and doc["code"] == case["code"],
            "unexpected verdict or reason")
    require(doc["source"] == "external_loopback", "wrong observation source")
    require(type(doc["dropped"]) is int and doc["dropped"] == 0, "incomplete evidence")
    for name, n in case["counts"].items():
        found = doc["counts"][name]
        require(type(found) is int and found == n, "unexpected count for " + name)
    require(done["event"] == "finished" and done["variant"] == case["variant"]
            and done["control_timeout"] is case["control_timeout"], "unexpected control state")

    witness = doc["witness"]
    names = ["clear_rx", "first_b_rx", "ack_begin", "ack_done"]
    for name in names:
        point = witness[name]
        if point is not None:
            require(all(type(point[k]) is int and point[k] >= 0 for k in ("seq", "us")),
                    "invalid witness point")
    # The control can report a timeout. That cannot change a wire-only verdict.
    if case["variant"] == "original":
        order = ["first_b_rx"]
    elif case["ack_delay_ms"] is None:
        order = ["clear_rx"]
    elif case["code"] == "observed_before_ack":
        order = ["clear_rx", "first_b_rx", "ack_begin", "ack_done"]
    elif case["code"] == "observed_after_ack":
        order = ["clear_rx", "ack_begin", "ack_done", "first_b_rx"]
    else:
        order = ["clear_rx", "ack_begin", "ack_done"]
    for name in names:
        require((witness[name] is not None) == (name in order), "wrong witness presence")
    for a, b in zip(order, order[1:]):
        require(witness[a]["seq"] < witness[b]["seq"]
                and witness[a]["us"] <= witness[b]["us"], "wrong witness order")
    if "ack_begin" in order:
        elapsed = witness["ack_begin"]["us"] - witness["clear_rx"]["us"]
        require(elapsed >= case["ack_delay_ms"] * 1000, "ack fired before configured delay")
    expected_gap = None
    if case["code"] == "observed_before_ack":
        expected_gap = witness["ack_begin"]["us"] - witness["first_b_rx"]["us"]
    require(doc["early_by_us"] == expected_gap, "wrong observed gap")


async def stop(proc):
    if proc is not None and proc.returncode is None:
        try:
            proc.kill()
        except ProcessLookupError:
            pass
        await proc.wait()


async def one(args, case, destination):
    delay = case["ack_delay_ms"]
    py = await asyncio.create_subprocess_exec(
        sys.executable, str(ROOT / "example_server.py"), "--agent", str(args.agent),
        "--variant", case["variant"], stdout=asyncio.subprocess.PIPE, limit=4096)
    app = None
    try:
        async with asyncio.timeout(18):
            ready = json.loads(await py.stdout.readline())
            require(ready["event"] == "ready" and ready["variant"] == case["variant"]
                    and ready["url"].startswith("ws://127.0.0.1:"), "fixture readiness")
            app = await asyncio.create_subprocess_exec(
                str(args.vt.resolve()), "test", ready["url"], "--profile", "vobiz-barge-in",
                "--fixture", "python-example-v1", "--ack-delay-ms",
                "none" if delay is None else str(delay), "--out", str(destination),
                stdout=asyncio.subprocess.DEVNULL)
            exit_code = await app.wait()
            require(exit_code == case["exit"], "unexpected vt exit " + str(exit_code))
            path = destination / "report.json"
            require(path.stat().st_size <= 65536, "report too large")
            doc = json.loads(path.read_text())
            done = json.loads(await py.stdout.readline())
            require(await py.wait() == 0, "fixture did not exit cleanly")
            check(case, exit_code, doc, done)
            print(f"{case['variant']:9} {str(delay):>4}  {doc['verdict']:12} {doc['code']}"
                  f"  control_timeout={done['control_timeout']}", flush=True)
    finally:
        await stop(app)
        await stop(py)


async def run(args):
    require(args.vt.is_file(), "build vt first")
    require(hashlib.sha256(args.agent.read_bytes()).hexdigest() == DIGEST, "agent.py SHA-256")
    cases = json.loads((ROOT / "cases.json").read_text())
    require(len(cases) == 7, "expected seven cases")
    args.out.mkdir(parents=True, exist_ok=False)
    for index, case in enumerate(cases, 1):
        dest = args.out / f"{index:02d}-{case['variant']}"
        await one(args, case, dest)
    print("7/7 matched predictions. Includes expected failures and inconclusive results.")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    for flag in ("vt", "agent", "out"):
        parser.add_argument("--" + flag, type=Path, required=True)
    try:
        asyncio.run(run(parser.parse_args()))
    except (OSError, ValueError, KeyError, TypeError, TimeoutError) as exc:
        sys.exit(f"Day 7 matrix stopped ({type(exc).__name__}): {exc}")
