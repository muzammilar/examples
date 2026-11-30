"""Exercise the normal host reducer without issuing storage requests."""

import json
import os
from pathlib import Path
import tempfile
import unittest
from unittest.mock import patch

import control
import traffic_evidence


class TrafficEvidence(unittest.TestCase):
    def setUp(self):
        temporary = tempfile.TemporaryDirectory()
        self.addCleanup(temporary.cleanup)
        self.root = Path(temporary.name).resolve()
        self.case = self.root / "fault-process-first"
        self.case.mkdir()
        base = patch.object(control, "BASE", self.root)
        base.start()
        self.addCleanup(base.stop)

    def journal(self, name, *events):
        (self.case / name).write_text(
            "".join(json.dumps(event) + "\n" for event in events)
        )

    def test_lifecycle_report_preserves_half_open_windows_and_ack_order(self):
        self.journal(
            "phases.jsonl",
            {"phase": "baseline", "time": 10},
            {"phase": "fault", "time": 15},
            {"phase": "end", "time": 20},
        )
        object_a, object_b = {"key": "a"}, {"key": "b"}
        self.journal(
            "churn.jsonl",
            {"stage": "attempt", "object": object_a},
            {"stage": "ack", "key": "a", "time": 10, "seconds": 0.002},
            {"stage": "attempt", "object": object_b},
            {"stage": "ambiguous", "key": "b", "time": 15, "seconds": 0.003},
        )
        self.journal(
            "reader.jsonl",
            {"stage": "get", "time": 11, "seconds": 0.005},
            {"stage": "get_error", "time": 15, "seconds": 0.010},
            {"stage": "get", "time": 20, "seconds": 0.004},
            {"stage": "wrong", "time": 21},
        )
        metrics = control.report(self.case)
        self.assertEqual(
            metrics["phases"]["baseline"]["ack"],
            {"count": 1, "ops_per_second": 0.2, "p50_ms": 2, "p99_ms": 2, "max_ms": 2},
        )
        self.assertEqual(metrics["phases"]["fault"]["ambiguous"]["p99_ms"], 3)
        self.assertEqual(metrics["phases"]["fault"]["get_error"]["count"], 1)
        self.assertEqual(metrics["phases"]["fault"]["get"]["count"], 0)
        self.assertEqual(metrics["reader"], {"get": 2, "get_error": 1, "wrong": 1})
        self.assertEqual(metrics["longest_read_completion_gap_seconds"], 9)
        expected = [
            {"object": object_a, "acked": True},
            {"object": object_b, "acked": False},
        ]
        self.assertEqual(
            json.loads((self.root / "fault-history.json").read_bytes()), expected
        )
        self.assertEqual(control.history(), expected)

    def test_failed_history_does_not_overwrite_existing_witness(self):
        old = self.root / "fault-history.json"
        old.write_bytes(b"sealed previous witness\n")
        journal = self.case / "churn.jsonl"
        for bad in (
            b'{"stage":"ack","key":"unknown"}\n',
            b'{"stage":"attempt","object":{"key":"unterminated"}}',
        ):
            journal.write_bytes(bad)
            with self.subTest(bad=bad), self.assertRaises(RuntimeError):
                control.history()
            self.assertEqual(old.read_bytes(), b"sealed previous witness\n")
        journal.unlink()
        os.symlink(old, journal)
        with self.assertRaises(RuntimeError):
            control.history()
        self.assertEqual(old.read_bytes(), b"sealed previous witness\n")

    def test_duplicate_attempt_across_cases_fails_closed(self):
        event = {"stage": "attempt", "object": {"key": "duplicate"}}
        self.journal("churn.jsonl", event)
        other = self.root / "fault-process-other"
        other.mkdir()
        (other / "churn.jsonl").write_text(json.dumps(event) + "\n")
        with self.assertRaisesRegex(RuntimeError, "Repeated object"):
            control.history()
        self.assertFalse((self.root / "fault-history.json").exists())

    def test_torn_history_preserves_primary_error_and_publishes_failed_status(self):
        journal = self.case / "churn.jsonl"
        raw = b'{"stage":"attempt","object":{"key":"unfinished"}}'
        journal.write_bytes(raw)
        failure = RuntimeError("primary fault")
        control.finish_fault(
            self.case,
            success=False,
            disk_removed=True,
            errors=[],
            primary_error=failure,
        )
        status = json.loads((self.case / "status.json").read_bytes())
        self.assertIs(status["passed"], False)
        self.assertIs(status["disk_removed"], True)
        self.assertIn("Incomplete durable journal", status["cleanup_errors"][0])
        self.assertEqual(str(failure), "primary fault")
        self.assertIn("writer history reconciliation failed", failure.__notes__[0])
        self.assertEqual(journal.read_bytes(), raw)

    def test_wrong_source_receipt_blocks_reads(self):
        with (
            patch.object(
                traffic_evidence, "identity", return_value=("wrong", "binary")
            ),
            self.assertRaisesRegex(RuntimeError, "stale"),
        ):
            control.history()
        self.assertFalse((self.root / "fault-history.json").exists())


class PrefixEvidence(unittest.TestCase):
    def setUp(self):
        temporary = tempfile.TemporaryDirectory()
        self.addCleanup(temporary.cleanup)
        self.root = Path(temporary.name).resolve()
        self.case = self.root / "fault-prefix"
        self.case.mkdir()

    def source(self, count=5, *, tail=b""):
        rows = []
        for index in range(count):
            rows += [
                {"stage": "attempt", "object": {"key": str(index)}},
                {"stage": "ack", "key": str(index)},
            ]
        complete = "".join(json.dumps(row) + "\n" for row in rows).encode()
        (self.case / "churn.jsonl").write_bytes(complete + tail)
        return complete

    def test_actual_controller_prefix_keeps_partial_tail_and_existing_metadata(self):
        complete = self.source(tail=b'{"stage":"ack"')
        marker = {"id": "bound-fixture"}
        (self.case / "fixture.json").write_text(json.dumps(marker))
        with patch.object(control, "live") as live:
            output = control.live_prefix(self.case, {})
        live.assert_called_once_with({})
        self.assertEqual((output / "churn.jsonl").read_bytes(), complete)
        self.assertEqual(json.loads((output / "fixture.json").read_text()), marker)
        receipt = json.loads((output / "prefix.json").read_text())
        self.assertEqual(receipt["ack_objects"], 5)
        self.assertGreater(receipt["captured_at"], 0)
        self.assertTrue(
            (self.case / "churn.jsonl").read_bytes().endswith(b'{"stage":"ack"')
        )

    def test_insufficient_prefix_retains_source_and_has_no_success_receipt(self):
        complete = self.source(4)
        with patch.object(control, "live"), self.assertRaisesRegex(
            RuntimeError, "No complete live ACK"
        ):
            control.live_prefix(self.case, {})
        output = self.case / "live-repair-prefix"
        self.assertFalse((output / "churn.jsonl").exists())
        self.assertFalse((output / "prefix.json").exists())
        self.assertEqual((self.case / "churn.jsonl").read_bytes(), complete)

    def test_live_check_still_precedes_any_prefix_directory(self):
        self.source()
        original = RuntimeError("writer stopped")
        with patch.object(control, "live", side_effect=original):
            with self.assertRaises(RuntimeError) as raised:
                control.live_prefix(self.case, {})
        self.assertIs(raised.exception, original)
        self.assertFalse((self.case / "live-repair-prefix").exists())


if __name__ == "__main__":
    unittest.main()
