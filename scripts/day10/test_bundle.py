"""Focused report regressions using one already verified matrix."""

import hashlib
import json
from pathlib import Path
import shutil
import sys
import tempfile
import unittest

from build_report import bundle, summary
from check_bundle import verify


class BundleTests(unittest.TestCase):
    def setUp(self):
        scratch = tempfile.TemporaryDirectory()
        self.addCleanup(scratch.cleanup)
        self.run = Path(scratch.name)
        for name in ("run.json", "rust.mulaw", "codec.json"):
            if (SOURCE / name).is_file():
                shutil.copyfile(SOURCE / name, self.run / name)
        for name in ("day8", "day7"):
            if (SOURCE / name).is_dir():
                shutil.copytree(SOURCE / name, self.run / name)
        self.share = self.run / "share"

    def change_report(self, name, change):
        path = self.run / "day8" / name / "report.json"
        doc = json.loads(path.read_text(encoding="utf-8"))
        change(doc)
        path.write_text(json.dumps(doc), encoding="utf-8")

    def test_altered_witness_rejected_before_publication(self):
        def change(doc):
            doc["cycles"][1]["witness"]["first_rx"]["us"] += 1
        self.change_report("stale_gate", change)
        with self.assertRaises(ValueError):
            bundle(self.run, self.share)
        self.assertFalse(self.share.exists())

    def test_missing_case_rejected(self):
        shutil.rmtree(self.run / "day8" / "both_gated")
        with self.assertRaisesRegex(ValueError, "case set"):
            bundle(self.run, self.share)
        self.assertFalse(self.share.exists())

    def test_privacy_canaries_outside_allowlist_stay_in_raw_evidence(self):
        canaries = {
            "payload": "private-day8-marker-new-payload",
            "streamId": "hidden-session-id",
            "url": "ws://127.0.0.1:48723",
            "path": "/tmp/caller-private-file",
            "source_code": "outside-allowlist-secret",
        }
        self.change_report("both_gated", lambda doc: doc.update(canaries))
        ledger = self.run / "day8" / "both_gated" / "peer.jsonl"
        lines = ledger.read_text(encoding="utf-8").splitlines()
        row = json.loads(lines[0])
        row.update(canaries)
        lines[0] = json.dumps(row)
        ledger.write_text("\n".join(lines) + "\n", encoding="utf-8")
        bundle(self.run, self.share)
        verify(self.run / "day8", self.share)
        for name in ("index.html", "summary.json"):
            content = (self.share / name).read_text(encoding="utf-8")
            self.assertTrue(all(value not in content for value in canaries.values()))

    def test_unexpected_nested_field_is_rejected(self):
        self.change_report("retired_b", lambda doc: doc["retired_b_rx"].update(
            name="private-day8-marker-nested"))
        with self.assertRaises(ValueError):
            bundle(self.run, self.share)
        self.assertFalse(self.share.exists())

    def test_flipped_codec_byte_rejected(self):
        path = self.run / "rust.mulaw"
        table = bytearray(path.read_bytes())
        table[32768] ^= 1
        path.write_bytes(table)
        with self.assertRaisesRegex(ValueError, "saved reference"):
            bundle(self.run, self.share)
        self.assertFalse(self.share.exists())

    def test_retired_b_and_c_have_independent_evidence(self):
        case = summary(self.run)["cases"]["retired_b"]
        cycle = case["cycles"][1]
        retired, done, first = case["retired_b_rx"], cycle["witness"]["ack_done"], cycle["witness"]["first_rx"]
        self.assertEqual(cycle["code"], "retired_turn_audio")
        self.assertEqual(cycle["replacement_ordering"], "observed_after_ack")
        self.assertLess(done["seq"], retired["seq"])
        self.assertLess(retired["seq"], first["seq"])
        self.assertIsNone(case["intervals"][1]["early_by_us"])
        self.assertEqual(case["intervals"][1]["after_ack_us"], first["us"] - done["us"])

    def corrupt_later_c(self):
        path = self.run / "day8" / "both_gated" / "peer.jsonl"
        rows = [json.loads(line) for line in path.read_bytes().splitlines()]
        replies = [r for r in rows if r["event"] == "audio_rx" and r["turn"] == "c"]
        self.assertGreaterEqual(len(replies), 2)
        replies[1]["turn"] = "b"
        path.write_text("".join(json.dumps(row) + "\n" for row in rows), encoding="utf-8")

    def test_renderer_rejects_retired_b_after_first_c(self):
        self.corrupt_later_c()
        with self.assertRaisesRegex(ValueError, "invalid report evidence"):
            bundle(self.run, self.share)
        self.assertFalse(self.share.exists())

    def test_checker_rejects_retired_b_after_first_c(self):
        bundle(self.run, self.share)
        self.corrupt_later_c()
        with self.assertRaisesRegex(ValueError, "retired B"):
            verify(self.run / "day8", self.share)

    def test_identical_inputs_render_identical_bytes(self):
        second = self.run / "another-share"
        bundle(self.run, self.share)
        bundle(self.run, second)
        verify(self.run / "day8", self.share)
        for name in ("index.html", "summary.json", "SHA256SUMS"):
            self.assertEqual((self.share / name).read_bytes(), (second / name).read_bytes())

    def test_independent_checker_detects_rehashed_tampering(self):
        bundle(self.run, self.share)
        path = self.share / "summary.json"
        doc = json.loads(path.read_text(encoding="utf-8"))
        doc["cases"]["stale_gate"]["cycles"][1]["witness"]["first_rx"]["us"] += 1
        path.write_text(json.dumps(doc), encoding="utf-8")
        files = ("index.html", "summary.json")
        (self.share / "SHA256SUMS").write_text(
            "".join(f"{hashlib.sha256((self.share / name).read_bytes()).hexdigest()}  {name}\n"
                    for name in files),
            encoding="ascii",
        )
        with self.assertRaisesRegex(ValueError, "lost evidence"):
            verify(self.run / "day8", self.share)


if __name__ == "__main__":
    if len(sys.argv) != 2:
        sys.exit("Usage: python scripts/day10/test_bundle.py SUCCESSFUL_RUN")
    SOURCE = Path(sys.argv[1])
    unittest.main(argv=[sys.argv[0]])
