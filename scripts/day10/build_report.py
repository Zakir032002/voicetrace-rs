"""Validate recorded experiment evidence and render a portable, local report."""

import argparse
from collections import Counter
import hashlib
from html import escape
from importlib.metadata import version
import json
from pathlib import Path
import platform
import re
import subprocess
import tempfile


CODEC_SHA = "81d633c9e6972a18c74a58720b96cb8ca0bdd096d4060b646dd708c3b846019a"
AGENT_SHA = "61451af2800815d35e9c61598dd1b25d0045fad36d37ea521551968b59ec60a4"
AGENT_REV = "c91f8488acd411d54f2e27d13f5cba603c163a44"
AFTER = "observed_after_ack"
EARLY = "observed_before_ack"
ABSENT = "no_replacement_observed"
WITHOUT_ACK = "observed_without_ack"
RETIRED = "retired_turn_audio"
CASES = {
    "stale_gate": ("FAIL", EARLY, (AFTER, EARLY)),
    "both_gated": ("PASS", "all_cycles_pass", (AFTER, AFTER)),
    "first_early": ("FAIL", EARLY, (EARLY, AFTER)),
    "retired_b": ("FAIL", RETIRED, (AFTER, RETIRED)),
    "second_ungated": ("FAIL", WITHOUT_ACK, (AFTER, WITHOUT_ACK)),
    "second_silent": ("INCONCLUSIVE", ABSENT, (AFTER, ABSENT)),
    "overlap": ("INCONCLUSIVE", "ambiguous_clear", (ABSENT,)),
    "one_cycle": ("INCONCLUSIVE", "missing_cycle", (AFTER,)),
}
PINNED_CASES = {
    "01-original": ("Original envelope", "FAIL", "missing_stream_id"),
    "03-envelope": ("ID correction", "FAIL", EARLY),
    "05-gated": ("ID correction and gated control", "PASS", AFTER),
}
EVENTS = {"clear_rx": "clear_rx", "first_rx": "audio_rx",
          "ack_begin": "ack_begin", "ack_done": "ack_done"}


def require(ok, reason):
    if not ok:
        raise ValueError(reason)


def read(path, limit=2_097_152):
    require(path.is_file() and not path.is_symlink(), f"missing regular file {path.name}")
    with path.open("rb") as file:
        data = file.read(limit + 1)
    require(0 < len(data) <= limit, f"empty or oversized file {path.name}")
    return data


def natural(value):
    return type(value) is int and 0 <= value < 2**64


def ledger(path):
    rows = [json.loads(line) for line in read(path).splitlines()]
    require(0 < len(rows) <= 1024, "ledger row count")
    previous = 0
    for seq, row in enumerate(rows, 1):
        require(type(row["seq"]) is int and row["seq"] == seq
                and natural(row["us"]) and row["us"] >= previous, "ledger clock or sequence")
        previous = row["us"]
    return rows


def witness_point(point, rows, event, turn=None):
    if point is None:
        return None
    require(type(point) is dict and point.keys() == {"seq", "us"}, "unexpected witness fields")
    seq, us = point["seq"], point["us"]
    require(natural(seq) and 1 <= seq <= len(rows) and natural(us), "invalid witness point")
    row = rows[seq - 1]
    require((row["seq"], row["us"], row["event"]) == (seq, us, event)
            and (turn is None or row["turn"] == turn), "witness disagrees with ledger")
    return {"seq": seq, "us": us}


def timing(witness, ordering, expected_gap):
    first, begin, done = (witness[k] for k in ("first_rx", "ack_begin", "ack_done"))
    if begin is not None and done is not None:
        require(begin["seq"] < done["seq"], "acknowledgement order")
    early = after = None
    if ordering == EARLY:
        require(first and begin and done and first["seq"] < begin["seq"], "expected early receipt")
        early = begin["us"] - first["us"]
    elif ordering == AFTER:
        require(first and begin and done and done["seq"] < first["seq"], "expected receipt after send")
        after = first["us"] - done["us"]
    elif ordering == WITHOUT_ACK:
        require(first and begin is None and done is None, "expected receipt without an acknowledgement")
    elif ordering == ABSENT:
        require(first is None, "unexpected replacement receipt")
    require((expected_gap is None or natural(expected_gap)) and early == expected_gap, "wrong early gap")
    return {"early_by_us": early, "after_ack_us": after}


def case_report(path, name):
    verdict, code, cycle_codes = CASES[name]
    doc = json.loads(read(path / "report.json"))
    rows = ledger(path / "peer.jsonl")
    require(doc["source"] == "external_loopback" and natural(doc["dropped"])
            and doc["dropped"] == 0 and (doc["verdict"], doc["code"]) == (verdict, code),
            "unexpected report result")
    clears = [r["seq"] for r in rows if r["event"] == "clear_rx"]
    additional = [r["seq"] for r in rows if r["event"] == "additional_clear_rx"]
    require(len(doc["cycles"]) == len(clears) == len(cycle_codes), "wrong number of cycles")
    require(len(additional) == int(name == "overlap"), "wrong number of overlapping clears")
    cycles, intervals = [], []
    for i, (raw, clear, cycle_code) in enumerate(zip(doc["cycles"], clears, cycle_codes)):
        require(raw.keys() == {"cycle", "code", "replacement_ordering", "early_by_us", "witness"},
                "unexpected cycle fields")
        require(type(raw["cycle"]) is int and raw["cycle"] == i + 1
                and raw["code"] == cycle_code, "unexpected cycle identity or reason")
        ordering = AFTER if cycle_code == RETIRED else cycle_code
        require(raw["replacement_ordering"] == ordering, "replacement ordering changed")
        turn = ("b", "c")[i]
        end = clears[i + 1] if i + 1 < len(clears) else len(rows) + 1
        window = rows[clear:end - 1]
        require(raw["witness"].keys() == EVENTS.keys(), "unexpected witness fields")
        witness = {
            key: witness_point(raw["witness"][key], rows, event, turn if key == "first_rx" else None)
            for key, event in EVENTS.items()
        }
        require(witness["clear_rx"] and witness["clear_rx"]["seq"] == clear, "wrong cycle clear")
        for key in ("first_rx", "ack_begin", "ack_done"):
            actual = [r["seq"] for r in window if r["event"] == EVENTS[key]
                      and (key != "first_rx" or r["turn"] == turn)]
            actual = actual[:1] if key == "first_rx" else actual
            expected = [witness[key]["seq"]] if witness[key] is not None else []
            require(actual == expected, "missing, duplicate, or out-of-cycle witness")
        if name == "overlap":
            done = witness["ack_done"]
            require(clear < additional[0] < (done["seq"] if done else end), "invalid overlap")
        if name == "second_silent" and i == 1:
            require(witness["ack_begin"] is None and witness["ack_done"] is None, "unexpected ACK")
        intervals.append(timing(witness, ordering, raw["early_by_us"]))
        cycles.append({"cycle": raw["cycle"], "code": raw["code"], "replacement_ordering": raw["replacement_ordering"],
                       "early_by_us": raw["early_by_us"], "witness": witness})
    retired = witness_point(doc["retired_b_rx"], rows, "audio_rx", "b")
    # A B frame can follow the first C. Check the rest of cycle 2 even on PASS.
    if len(clears) == 2:
        first_b = next((r["seq"] for r in rows[clears[1]:]
                        if r["event"] == "audio_rx" and r["turn"] == "b"), None)
        require(first_b == (retired["seq"] if retired is not None else None),
                "retired B disagrees with ledger")
    if name == "retired_b":
        points = cycles[1]["witness"]
        require(retired and points["ack_done"]["seq"] < retired["seq"] < points["first_rx"]["seq"],
                "retired B must follow ACK 2 and precede C")
    else:
        require(retired is None, "unexpected retired B observation")
    return {"verdict": doc["verdict"], "code": doc["code"], "cycles": cycles,
            "retired_b_rx": retired, "intervals": intervals}


def record_run(run, pinned):
    def output(*args):
        return subprocess.check_output(args, text=True, timeout=30).strip()

    metadata = {
        "commit": output("git", "rev-parse", "HEAD"),
        "tools": {"rustc": output("rustc", "-V").split()[1],
                  "cargo": output("cargo", "-V").split()[1],
                  "python": platform.python_version(),
                  "websockets": version("websockets")},
        "pinned_example": pinned,
    }
    with (run / "run.json").open("x", encoding="utf-8") as file:
        json.dump(metadata, file, indent=2)


def run_metadata(run):
    metadata = json.loads(read(run / "run.json", 4096))
    commit = metadata["commit"]
    require(type(commit) is str and re.fullmatch(r"[0-9a-f]{40}", commit), "invalid commit")
    tools = {}
    for key in ("rustc", "cargo", "python", "websockets"):
        value = metadata["tools"][key]
        require(type(value) is str and re.fullmatch(r"[0-9]{1,3}(?:\.[0-9]{1,3}){1,2}", value),
                "invalid tool version")
        tools[key] = value
    require(type(metadata["pinned_example"]) is bool, "invalid optional mode")
    return commit, tools, metadata["pinned_example"]


def saved_codec(path):
    data = read(path, 65536)
    require(len(data) == 65536, "codec table must have 65,536 bytes")
    digest = hashlib.sha256(data).hexdigest()
    require(digest == CODEC_SHA, "codec table digest disagrees with saved reference")
    return {"status": "matched", "source": "saved-reference digest", "bytes": len(data), "sha256": digest}


def pinned_example(run):
    cases = {}
    for name, (label, verdict, code) in PINNED_CASES.items():
        path = run / "day7" / name
        doc = json.loads(read(path / "report.json"))
        require(doc["source"] == "external_loopback" and natural(doc["dropped"])
                and doc["dropped"] == 0 and (doc["verdict"], doc["code"]) == (verdict, code),
                "unexpected pinned example result")
        rows = ledger(path / "peer.jsonl")
        witness = {key: witness_point(doc["witness"]["first_b_rx" if key == "first_rx" else key],
                                      rows, event, "b" if key == "first_rx" else None)
                   for key, event in EVENTS.items()}
        if code == "missing_stream_id":
            require(witness["first_rx"] and all(witness[k] is None for k in EVENTS if k != "first_rx"),
                    "unexpected original envelope witness")
        else:
            clear = witness["clear_rx"]
            require(clear and all(point and point["seq"] > clear["seq"]
                                  for key, point in witness.items() if key != "clear_rx"),
                    "invalid pinned example window")
        cases[name] = {"label": label, "verdict": verdict, "code": code, "witness": witness,
                       "intervals": timing(witness, code, doc["early_by_us"])}
    codec = json.loads(read(run / "codec.json"))
    require((codec["source_commit"], codec["source_sha256"]) == (AGENT_REV, AGENT_SHA),
            "unexpected pinned codec source")
    ffmpeg = re.match(r"ffmpeg version ([0-9]{1,3}(?:\.[0-9]{1,3}){1,2})(?=[\s+\-]|$)", codec["ffmpeg"])
    require(ffmpeg, "unrecognized FFmpeg version")
    agreed, disagreed = codec["references_agree"], codec["references_disagree"]
    tables = codec["tables"]
    mismatches = tables["example"]["mismatches_on_agreed_inputs"]
    rust = tables["rust"]
    require(all(map(natural, (agreed, disagreed, mismatches))) and agreed + disagreed == codec["count"] == 65536
            and mismatches <= agreed and rust["sha256"] == CODEC_SHA and rust["mismatches_vs_audioop"] == 0
            and tables["ffmpeg"]["mismatches_vs_audioop"] == disagreed, "unexpected codec comparison")
    return {"status": "matched", "source": "pinned Vobiz Python example", "commit": AGENT_REV,
            "cases": cases, "codec": {"ffmpeg": ffmpeg[1], "references_agree": agreed,
                                      "references_disagree": disagreed,
                                      "example_mismatches_on_agreed_inputs": mismatches,
                                      "rust_mismatches_vs_audioop": 0}}


def summary(run):
    commit, tools, pinned = run_metadata(run)
    cases = {}
    raw = run / "day8"
    require({child.name for child in raw.iterdir()} == CASES.keys(), "unexpected Day 8 case set")
    for name in CASES:
        try:
            cases[name] = case_report(run / "day8" / name, name)
        except (KeyError, TypeError, ValueError) as error:
            raise ValueError(f"{name}: invalid report evidence ({type(error).__name__})") from error
    counts = Counter(case["verdict"] for case in cases.values())
    return {"commit": commit, "tools": tools, "matched_predictions": len(cases),
            "counts": dict(counts), "cases": cases, "codec": saved_codec(run / "rust.mulaw"),
            "pinned_example": pinned_example(run) if pinned else {"status": "skipped"}}


def render(summary):
    def text(value):
        return escape(str(value))

    def point(value):
        return f'#{value["seq"]} at {value["us"]:,} µs' if value is not None else "Absent"

    def measurement(intervals):
        if intervals["early_by_us"] is not None:
            return f'{intervals["early_by_us"]:,} µs before ACK began'
        if intervals["after_ack_us"] is not None:
            return f'{intervals["after_ack_us"]:,} µs after ACK completed'
        return "No measured interval"

    def card(name, case):
        parts = [f'<section><h3>{text(name)} · {text(case["verdict"])}</h3>',
                 f'<p><code>{text(case["code"])}</code></p>']
        for cycle, interval in zip(case["cycles"], case["intervals"]):
            turn = ("B", "C")[cycle["cycle"] - 1]
            parts.append(f'<h4>Cycle {cycle["cycle"]} · {text(cycle["code"])}</h4>')
            parts.append(f'<p>{turn} ordering <code>{text(cycle["replacement_ordering"])}</code>'
                         f'<br>{measurement(interval)}</p><dl>')
            for key, label in (("clear_rx", "Clear receipt"), ("first_rx", f"First {turn} receipt"),
                               ("ack_begin", "ACK begin"), ("ack_done", "ACK complete")):
                parts.append(f'<dt>{label}</dt><dd>{point(cycle["witness"][key])}</dd>')
            parts.append("</dl>")
        if case["retired_b_rx"]:
            parts.append(f'<p>Retired B receipt {point(case["retired_b_rx"])}.</p>')
        return "\n".join(parts + ["</section>"])

    case_cards = dict((name, card(name, case)) for name, case in summary["cases"].items())
    pinned = summary["pinned_example"]
    if pinned["status"] == "skipped":
        optional = "<p>Pinned Python example and live Python/FFmpeg comparison skipped.</p>"
    else:
        rows = []
        for case in pinned["cases"].values():
            rows.append(f'<tr><th scope="row">{text(case["label"])}</th><td>{text(case["verdict"])}</td>'
                        f'<td>{text(case["code"])}</td><td>{point(case["witness"]["first_rx"])}</td>'
                        f'<td>{measurement(case["intervals"])}</td></tr>')
        codec = pinned["codec"]
        optional = (
            f'<div class="scroll"><table><thead><tr><th>80 ms scenario</th><th>Verdict</th><th>Reason</th>'
            f'<th>First B</th><th>Measured interval</th></tr></thead><tbody>{"".join(rows)}</tbody></table></div>'
            f'<p>CPython and FFmpeg {text(codec["ffmpeg"])} agreed on {codec["references_agree"]:,} inputs '
            f'and disagreed on {codec["references_disagree"]:,}. '
            f'The pinned example differed on {codec["example_mismatches_on_agreed_inputs"]:,} of the '
            f'agreed inputs. Rust differed from CPython on {codec["rust_mismatches_vs_audioop"]} inputs.</p>'
        )
    tools = ", ".join(f"{text(name)} {text(value)}" for name, value in summary["tools"].items())
    counts = summary["counts"]
    return f"""<!doctype html>
<html lang="en"><meta charset="utf-8"><meta name="viewport" content="width=device-width, initial-scale=1">
<title>VoiceTrace-RS local evidence</title>
<style>
:root {{ color-scheme: light dark; font: 16px/1.55 system-ui, sans-serif; }}
body {{ margin: 2rem auto; max-width: 72rem; padding: 0 1.2rem; }}
h1, h2, h3, h4 {{ line-height: 1.25; }}
.grid {{ display: grid; grid-template-columns: repeat(auto-fit, minmax(min(100%, 23rem), 1fr)); gap: 1rem; }}
section {{ border: 1px solid GrayText; border-radius: .55rem; padding: .85rem 1rem; }}
dl {{ display: grid; grid-template-columns: 1fr 1.35fr; column-gap: .5rem; }}
dd {{ margin: 0; font-variant-numeric: tabular-nums; }}
code {{ overflow-wrap: anywhere; }}
.scroll {{ overflow-x: auto; }}
th, td {{ border-bottom: 1px solid GrayText; padding: .45rem .6rem; text-align: left; }}
</style>
<main>
<h1>VoiceTrace-RS local evidence</h1>
<h2>Controlled two-cycle application</h2>
<p>{summary["matched_predictions"]}/8 predictions matched.
Observed verdicts were {counts["PASS"]} PASS, {counts["FAIL"]} FAIL and {counts["INCONCLUSIVE"]} INCONCLUSIVE.
Expected failures and inconclusive cases count as matched predictions.</p>
<p>Times are relative microseconds on each peer’s capture clock. Sequence breaks ties.</p>
<div class="grid">{case_cards.pop("stale_gate")}{case_cards.pop("both_gated")}</div>
<h2>Other controlled cases</h2>
<div class="grid">{"".join(case_cards.values())}</div>
<h2>Codec regression</h2>
<p>Saved-reference digest matched for {summary["codec"]["bytes"]:,} encoded bytes.</p>
<p><code>{text(summary["codec"]["sha256"])}</code></p>
<h2>Pinned Vobiz Python example</h2>
{optional}
<h2>Reproduction context</h2>
<p>Commit <code>{text(summary["commit"])}</code><br>{tools}</p>
<p>Both experiments use synthetic loopback traffic. Handset playback, speech quality, production impact
and the instant the application reads an ACK require separate evidence.</p>
</main>
</html>
"""


def bundle(run, share):
    require(not share.exists() and not share.is_symlink(), "use a fresh bundle destination")
    data = summary(run)
    files = {
        "index.html": render(data).encode(),
        "summary.json": (json.dumps(data, indent=2) + "\n").encode(),
    }
    with tempfile.TemporaryDirectory(dir=share.parent) as scratch:
        staged = Path(scratch) / "bundle"
        staged.mkdir()
        for name, contents in files.items():
            (staged / name).write_bytes(contents)
        (staged / "SHA256SUMS").write_text(
            "".join(f"{hashlib.sha256(contents).hexdigest()}  {name}\n" for name, contents in files.items()),
            encoding="ascii",
        )
        staged.rename(share)
    counts = data["counts"]
    print(f'{data["matched_predictions"]}/8 predictions matched. Observed {counts["PASS"]} PASS, '
          f'{counts["FAIL"]} FAIL, {counts["INCONCLUSIVE"]} INCONCLUSIVE.')


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    commands = parser.add_subparsers(dest="command", required=True)
    record = commands.add_parser("record", help="capture run provenance before the experiments")
    record.add_argument("run", type=Path)
    record.add_argument("--pinned", action="store_true")
    generate = commands.add_parser("render", help="rerender a successful run into a fresh bundle")
    generate.add_argument("run", type=Path)
    generate.add_argument("share", type=Path)
    agent = commands.add_parser("verify-agent", help="check the pinned source digest")
    agent.add_argument("agent", type=Path)
    args = parser.parse_args()
    try:
        if args.command == "record":
            record_run(args.run, args.pinned)
        elif args.command == "render":
            bundle(args.run, args.share)
        else:
            require(hashlib.sha256(read(args.agent.resolve(strict=True))).hexdigest() == AGENT_SHA,
                    "agent.py SHA-256 mismatch. See docs/day-7-results.md for the pinned revision.")
    except (OSError, KeyError, TypeError, ValueError, subprocess.SubprocessError) as error:
        parser.exit(1, f"Day 10 report failed: {error}\n")


if __name__ == "__main__":
    main()
