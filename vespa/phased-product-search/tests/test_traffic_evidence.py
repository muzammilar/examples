"""Offline traffic accounting and failure publication; no server operations."""

import json
import math
from pathlib import Path
import tempfile
import unittest
from unittest.mock import patch

import control
import metrics
import traffic_evidence


class TrafficTests(unittest.TestCase):
    def setUp(self):
        self.temporary = tempfile.TemporaryDirectory()
        self.addCleanup(self.temporary.cleanup)
        self.root = Path(self.temporary.name).resolve()

    def write(self, name, values):
        (self.root / name).write_text("".join(json.dumps(v) + "\n" for v in values))

    def phases(self, pairs=(("baseline", 1), ("verified", 5))):
        self.write("phases.jsonl", [dict(phase=p, time=t) for p, t in pairs])

    def test_one_request_keeps_first_latency_and_all_outcomes(self):
        self.phases()
        rows = [dict(version=1), dict(version=2)]
        self.write(
            "writer.jsonl",
            [
                dict(stage="attempt", time=1.5, rows=rows * 2),
                dict(stage="ack", time=2, rows=rows, seconds=0.01, request_id="same"),
                dict(
                    stage="ambiguous", time=3, rows=rows, seconds=0.9, request_id="same"
                ),
            ],
        )
        value = metrics.summarize(self.root)
        phase = value["phases"]["baseline"]
        self.assertEqual(
            phase["write_requests"],
            dict(count=1, p50_ms=10.0, p99_ms=10.0, max_ms=10.0),
        )
        self.assertEqual(phase["successful_write_requests"], {"count": 0})
        self.assertEqual(
            phase["unresolved_or_rejected_write_requests"], phase["write_requests"]
        )
        self.assertEqual(
            value["writer_rows"], dict(attempt=4, ack=2, ambiguous=2, rejected=0)
        )
        self.assertEqual(value["pending_outcome_rows"], 0)

    def test_empty_request_id_uses_version_and_server_fallback(self):
        self.phases()
        row = dict(
            stage="ack",
            time=2,
            rows=[dict(version=1)],
            seconds=0.02,
            request_id="",
            server="node0",
        )
        self.write("writer.jsonl", [row, dict(row, time=3, seconds=0.08)])
        value = metrics.summarize(self.root)
        self.assertEqual(value["write_request_latency_samples"], 1)
        self.assertEqual(value["phases"]["baseline"]["write_requests"]["max_ms"], 20.0)

    def test_diagnostics_attempts_and_stale_age_have_separate_scopes(self):
        self.phases()
        self.write(
            "reader.jsonl",
            [
                dict(stage="partial_search_hit", time=2),
                dict(stage="stale_search_hit", time=2.5),
                dict(
                    stage="get", time=3, seconds=0.02, attempts=3, error="prior timeout"
                ),
                dict(stage="search", time=3.2, seconds=0.01, error=""),
                dict(stage="stale", time=4, seconds=0.03, ack_age_seconds=0.5),
            ],
        )
        phase = metrics.summarize(self.root)["phases"]["baseline"]
        self.assertEqual(
            phase["partial_search_hit"], dict(count=1, observations_per_second=0.25)
        )
        self.assertEqual(phase["additional_read_attempts"], 2)
        self.assertEqual(phase["successful_operations_with_failed_attempts"], 1)
        self.assertEqual(phase["stale_ack_age"]["p99_ms"], 500.0)

    def test_unfinished_phase_ends_after_last_complete_observation(self):
        self.phases((("baseline", 1.0),))
        self.write("reader.jsonl", [dict(stage="search", time=2.0, seconds=0.1)])
        value = metrics.summarize(self.root)
        self.assertEqual(
            value["phases"]["baseline"]["seconds"], math.nextafter(2.0, math.inf) - 1.0
        )
        self.assertEqual(value["phases"]["baseline"]["search"]["count"], 1)

    def test_ack_gap_stops_at_reconciliation_and_repeated_phase_names_replace(self):
        self.phases(
            (("baseline", 1), ("baseline", 3), ("reconcile", 5), ("verified", 100))
        )
        self.write(
            "writer.jsonl",
            [
                dict(
                    stage="ack",
                    time=4,
                    rows=[dict(version=1)],
                    seconds=1,
                    server="node0",
                )
            ],
        )
        value = metrics.summarize(self.root)
        self.assertEqual(value["longest_successful_completion_gap_seconds"]["ack"], 3)
        self.assertEqual(value["phases"]["baseline"]["seconds"], 2)
        self.assertEqual(value["phases"]["baseline"]["ack"]["rows"], 1)
        self.assertIs(
            type(value["phases"]["baseline"]["write_requests"]["max_ms"]), int
        )

    def test_malformed_partial_zero_phase_and_linked_paths_refuse(self):
        for raw in [b'{"stage":"ack"}', b"{}\n", b"{}\0ignored\n"]:
            (self.root / "writer.jsonl").write_bytes(raw)
            with self.subTest(raw=raw), self.assertRaises(ValueError):
                metrics.summarize(self.root)
        (self.root / "writer.jsonl").unlink()
        self.phases((("baseline", 1), ("verified", 1)))
        with self.assertRaisesRegex(ValueError, "phase duration must be positive"):
            metrics.summarize(self.root)
        (self.root / "phases.jsonl").unlink()
        target = self.root / "foreign"
        target.write_text("\n")
        (self.root / "writer.jsonl").symlink_to(target)
        with self.assertRaisesRegex(ValueError, "unlinked regular"):
            metrics.summarize(self.root)
        alias = self.root / "link"
        alias.symlink_to(self.root, target_is_directory=True)
        with self.assertRaises(ValueError):
            metrics.summarize(alias)

    def test_reversed_phase_marks_refuse_without_a_report(self):
        self.phases((("baseline", 5), ("verified", 1)))
        with self.assertRaisesRegex(ValueError, "phase duration must be positive"):
            metrics.summarize(self.root)

    def test_nonfinite_rate_refuses_instead_of_publishing_null(self):
        self.phases((("baseline", 0.0), ("verified", 1e-320)))
        self.write("reader.jsonl", [dict(stage="search", time=0.0, seconds=0.1)])
        with self.assertRaisesRegex(ValueError, "Traffic rate overflow"):
            metrics.summarize(self.root)

    def test_failed_report_keeps_original_error_even_with_partial_journal(self):
        control.failed_report(self.root, RuntimeError("original fault"))
        result = json.loads((self.root / "report.json").read_text())
        self.assertEqual(
            (result["status"], result["error"]), ("failed", "original fault")
        )
        self.assertEqual(result["writer_rows"]["ack"], 0)
        (self.root / "writer.jsonl").write_text('{"stage":"ack"}')
        control.failed_report(self.root, RuntimeError("second original fault"))
        result = json.loads((self.root / "report.json").read_text())
        self.assertEqual(
            (result["status"], result["error"]), ("failed", "second original fault")
        )
        self.assertIn("Incomplete durable", result["reporting_error"])

    def test_direct_controller_preflight_precedes_server_or_fixture_changes(self):
        with patch.object(control.sys, "argv", ["control.py", "up"]), patch.object(
            traffic_evidence, "checker", side_effect=ValueError("stale checker")
        ), patch.object(control, "inspect") as inspect, self.assertRaisesRegex(
            ValueError, "stale checker"
        ):
            control.main()
        inspect.assert_not_called()

    def test_stale_native_source_refuses_before_reduction(self):
        with patch.object(
            traffic_evidence, "identity", return_value=("stale", "binary")
        ):
            with self.assertRaisesRegex(ValueError, "Stale traffic checker"):
                traffic_evidence.TrafficEvidence()


if __name__ == "__main__":
    unittest.main()
