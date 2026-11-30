from datetime import datetime, timedelta, timezone
import json
import os
from pathlib import Path
import runpy
import sys
import tempfile
import unittest
from unittest.mock import patch

from live_observer import LiveObserver
import production_observations as observations


class ComposePhaseReporter(unittest.TestCase):
    def test_fault_requires_reporter_before_any_docker_command(self):
        script = Path(observations.__file__).with_name("fault.py")
        with (
            patch.object(sys, "argv", [str(script), "compute"]),
            patch.dict(os.environ, {"COMPOSE_PROJECT_NAME": "neon-branching"}),
            patch.object(observations, "BINARY", script.with_name("missing-reporter")),
            patch("subprocess.run", side_effect=AssertionError("unexpected command")),
            self.assertRaisesRegex(RuntimeError, "make build-observation-report"),
        ):
            runpy.run_path(str(script), run_name="__main__")

    def test_finish_records_native_report_and_retains_failed_contract(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary).resolve()
            pin = observations.require_reporter()
            start = datetime(2026, 11, 16, tzinfo=timezone.utc)
            event = {"at": start.isoformat(), "latency_ms": 2.5}
            (root / "fault-case.jsonl").write_text(
                json.dumps(event | {"stage": "ack", "count": 7}) + "\n"
            )
            (root / "reads-case.jsonl").write_text(
                json.dumps(event | {"outcome": "wrong"}) + "\n"
            )
            with patch("live_observer.subprocess.Popen") as spawn:
                observer = LiveObserver(
                    "case", ["observer"], reporter_sha=pin, root=root
                )
                spawn.return_value.wait.return_value = 0
                spawn.return_value.poll.return_value = 0
            try:
                observer.markers = [("after", start)]
                with patch("live_observer.datetime", wraps=datetime) as clock:
                    clock.now.return_value = start + timedelta(seconds=2)
                    with self.assertRaisesRegex(RuntimeError, "incorrect baseline values"):
                        observer.finish()
            finally:
                observer.close()
            result = json.loads((root / "case-observations.json").read_text())
            self.assertEqual(result["phases"]["after"]["write_acked_rows"], 7)
            self.assertEqual(result["phases"]["after"]["read_wrong"], 1)
            self.assertEqual(result["phases"]["after"]["read_unsuccessful_p99_ms"], 2.5)


if __name__ == "__main__":
    unittest.main()
