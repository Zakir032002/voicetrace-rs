"""Run after the independent Day 8 runner. Arguments are its output and the share folder."""
import hashlib
import json
import sys
from pathlib import Path


def check(ok, reason):
    if not ok:
        raise ValueError(reason)


def read(path):
    check(path.is_file() and not path.is_symlink(), "expected a regular file")
    with path.open("rb") as f:
        data = f.read(2_097_153)
    check(0 < len(data) <= 2_097_152, "empty or oversized file")
    return data


def verify(raw, share):
    names = ["index.html", "summary.json"]
    check({p.name for p in share.iterdir()} == {*names, "SHA256SUMS"}, "unexpected bundle files")
    data = {k: read(share / k) for k in names}
    lines = {hashlib.sha256(v).hexdigest() + "  " + k for k, v in data.items()}
    manifest = read(share / "SHA256SUMS").decode().splitlines()
    check(len(manifest) == 2 and set(manifest) == lines, "manifest mismatch")
    for content in data.values():
        for token in (b"private-day8-marker-", b"ws://", b"file://", b'"payload"', b'"streamId"'):
            check(token not in content, "private marker or transport field")
    cases = json.loads(data["summary.json"])["cases"]
    expected = dict(both_gated="PASS", stale_gate="FAIL", first_early="FAIL", retired_b="FAIL",
                    second_ungated="FAIL", overlap="INCONCLUSIVE", one_cycle="INCONCLUSIVE",
                    second_silent="INCONCLUSIVE")
    check(cases.keys() == expected.keys(), "wrong case set")
    for name, verdict in expected.items():
        doc = json.loads(read(raw / name / "report.json"))
        check(doc["verdict"] == verdict and doc["dropped"] == 0, "unexpected raw result")
        for key in ("verdict", "code", "cycles", "retired_b_rx"):
            check(doc[key] == cases[name][key], f"{name} lost evidence in {key}")
        # Scan in wire order independently of the renderer and its witness offsets.
        clears = 0
        stale = None
        for line in read(raw / name / "peer.jsonl").splitlines():
            row = json.loads(line)
            if row["event"] == "clear_rx":
                clears += 1
            elif clears == 2 and row["event"] == "audio_rx" and row["turn"] == "b":
                stale = {"seq": row["seq"], "us": row["us"]}
                break
        check(stale == doc["retired_b_rx"], "retired B disagrees with raw evidence")
    for name in ("stale_gate", "retired_b"):
        case = cases[name]
        first, second = case["cycles"]
        check(first["code"] == "observed_after_ack", "first cycle")
        points = second["witness"]
        rows = [json.loads(r) for r in read(raw / name / "peer.jsonl").splitlines()]
        def observed(pt, kind, turn=None):
            seq = pt["seq"]
            check(1 <= seq <= len(rows), "missing witness")
            row = rows[seq-1]
            check((row["seq"], row["us"], row["event"]) == (seq, pt["us"], kind), "wrong witness")
            check(turn is None or row["turn"] == turn, "wrong turn")
            return seq
        clear = observed(points["clear_rx"], "clear_rx")
        c = observed(points["first_rx"], "audio_rx", "c")
        begin = observed(points["ack_begin"], "ack_begin")
        done = observed(points["ack_done"], "ack_done")
        if name == "stale_gate":
            check(clear < c < begin < done, "premature C missing")
            gap = points["ack_begin"]["us"] - points["first_rx"]["us"]
            check(0 <= gap == second["early_by_us"], "incorrect gap")
        else:
            b = observed(case["retired_b_rx"], "audio_rx", "b")
            check(clear < begin < done < b < c, "retired B missing")
            check(second["code"] == "retired_turn_audio", "retired B lost")
            check(second["replacement_ordering"] == "observed_after_ack", "C timing lost")


if __name__ == "__main__":
    verify(Path(sys.argv[1]), Path(sys.argv[2]))
    print("Bundle matches all 8 reports. Early C and retired B witnesses checked.")
