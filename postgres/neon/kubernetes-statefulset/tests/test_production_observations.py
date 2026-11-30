from datetime import datetime, timedelta, timezone
import json
from pathlib import Path
import runpy
import sys
import tempfile
import unittest
from unittest.mock import patch

import production_observations as observations


class PhaseReporter(unittest.TestCase):
    def test_workload_time_keeps_microseconds_across_python_versions(self):
        self.assertEqual(
            observations.timestamp("2026-11-15T22:33:48.765107464Z"),
            datetime(2026, 11, 15, 22, 33, 48, 765107, timezone.utc),
        )
        self.assertEqual(
            observations.timestamp("2026-11-15T22:33:48.2+00:00"),
            datetime(2026, 11, 15, 22, 33, 48, 200000, timezone.utc),
        )

    def test_default_reporter_keeps_wrong_and_stale_reads(self):
        with tempfile.TemporaryDirectory() as temp:
            root = Path(temp)
            writer = root / "writer.jsonl"
            reader = root / "reader.jsonl"
            start = datetime(2026, 11, 16, tzinfo=timezone.utc)
            finish = start + timedelta(seconds=1)
            event = {"at": start.isoformat(), "latency_ms": 2.5}
            writer.write_text(json.dumps(event | {"stage": "ack", "count": 7}) + "\n")
            reader.write_text(
                "".join(
                    json.dumps(event | {"outcome": outcome}) + "\n"
                    for outcome in ("ok", "stale", "wrong")
                )
            )
            report = observations.summarize(writer, reader, [("after", start)], finish)
            after = report["phases"]["after"]
            self.assertEqual(after["write_acked_rows"], 7)
            self.assertEqual(after["read_stale"], 1)
            self.assertEqual(after["read_wrong"], 1)
            self.assertEqual(after["read_unsuccessful_p99_ms"], 2.5)
            self.assertEqual(
                report["contract_failures"],
                [
                    "after: incorrect baseline values",
                    "after: baseline missing/stale after native recovery",
                ],
            )

    def test_both_direct_controllers_require_reporter_before_other_work(self):
        scripts = Path(observations.__file__).parent
        for script, mode in (("fault.py", "node"), ("dependency_fault.py", "backup")):
            with (
                self.subTest(script=script),
                patch.object(sys, "argv", [script, mode]),
                patch.dict("os.environ"),
                patch.object(observations, "BINARY", scripts / "missing-reporter"),
                patch(
                    "subprocess.run", side_effect=AssertionError("unexpected command")
                ),
                self.assertRaisesRegex(RuntimeError, "make build-observation-report"),
            ):
                runpy.run_path(str(scripts / script), run_name="__main__")

    def test_regular_file_is_not_enough_to_admit_native_reporter(self):
        with tempfile.TemporaryDirectory() as temporary:
            file = Path(temporary).resolve() / "greptime-observation-report"
            file.write_text("failed build output")
            with (
                patch.object(observations, "BINARY", file),
                self.assertRaisesRegex(RuntimeError, "make build-observation-report"),
            ):
                observations.require_reporter()
            file.write_text("#!/bin/sh\nexit 0\n")
            file.chmod(0o700)
            with (
                patch.object(observations, "BINARY", file),
                self.assertRaisesRegex(RuntimeError, "Unexpected phase reporter"),
            ):
                observations.require_reporter()
