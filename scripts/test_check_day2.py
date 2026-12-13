"""Synthetic unit tests for the checker, independent of the official CLI smoke."""
import contextlib
import copy
import io
import unittest

from check_day2 import verify


class CheckerTests(unittest.TestCase):
    def setUp(self):
        self.cli = {
            "ok": True, "errors": [], "warnings": [], "echoed_frames": 0,
            "stop_received": True, "play_audio_bytes": 9600, "received": 64,
            "events": {"playAudio": 60, "checkpoint": 2, "clearAudio": 1, "stop": 1},
            "sent": {"start": 1, "media": 11, "playedStream": 2, "clearedAudio": 1},
        }
        self.app = {
            "outcome": "completed", "policy": "gated", "media_rx": 11,
            "a_frames": 40, "b_frames": 20, "b_starts": 1, "clear_writes": 1,
            "timeouts": 0, "a1_seen_before_interrupt": False,
            "order": dict(zip(
                ("a1_written", "interrupt", "clear_written", "clear_ack", "ready_b",
                 "start_b", "first_b_written", "b1_written", "b1_played",
                 "stop_written", "peer_closed"), range(1, 12)
            )),
        }

    def test_accepts_either_ack_ready_order(self):
        swapped = copy.deepcopy(self.app)
        swapped["order"].update(clear_ack=5, ready_b=4)
        for report in (self.app, swapped):
            with self.subTest(order=report["order"]), contextlib.redirect_stdout(io.StringIO()):
                verify(self.cli, report)

    def test_rejects_empty_success(self):
        with self.assertRaisesRegex(SystemExit, "CLI diagnostics"):
            verify({"ok": True}, self.app)

    def test_rejects_early_b(self):
        self.app["order"].update(clear_ack=7, first_b_written=4)
        with self.assertRaisesRegex(SystemExit, "release order"):
            verify(self.cli, self.app)

    def test_rejects_duplicate_b(self):
        self.app["b_starts"] = 2
        with self.assertRaisesRegex(SystemExit, "b_starts"):
            verify(self.cli, self.app)

    def test_rejects_missing_stop(self):
        self.cli["stop_received"] = False
        with self.assertRaisesRegex(SystemExit, "CLI missed stop"):
            verify(self.cli, self.app)

    def test_rejects_wrong_byte_total(self):
        self.cli["play_audio_bytes"] = 9440
        with self.assertRaisesRegex(SystemExit, "audio bytes"):
            verify(self.cli, self.app)

    def test_rejects_incomplete_session(self):
        self.app["outcome"] = "clear_timeout"
        with self.assertRaisesRegex(SystemExit, "app outcome"):
            verify(self.cli, self.app)


if __name__ == "__main__":
    unittest.main()
