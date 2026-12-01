"""Reject weak progress evidence and incomplete/unsafe exact-row predicates."""

import hashlib
import json
from pathlib import Path
import tempfile
import unittest
from unittest.mock import patch

import benchmark_report
from duckdb_recovery import exact_row_query, require_progress
import publish_duckdb_recovery as recovery_report
from publish_duckdb_recovery import read_history


class RecoveryControls(unittest.TestCase):
    def test_exact_body_predicate_includes_every_field(self):
        self.assertEqual(
            exact_row_query([0, 2, 3, 4, 5, 6]),
            "SELECT count(*) FROM trades WHERE id=0 AND customer=2 AND symbol=3 AND day=4 AND qty=5 AND price=6",
        )
        for row in ([1], [1, 2, 3, 4, 5, "6 OR true"], [1, 2, 3, 4, 5, True]):
            with self.subTest(row=row), self.assertRaises(ValueError):
                exact_row_query(row)

    def test_writer_only_failures_and_prior_phase_progress_are_insufficient(self):
        writes = [{"kind": "write", "phase": "baseline", "status": "ok"}]
        for events in (
            writes,
            writes + [{"kind": "read", "phase": "baseline", "status": "error"}],
            writes + [{"kind": "read", "phase": "other", "status": "ok"}],
        ):
            with self.subTest(events=events), self.assertRaises(RuntimeError):
                require_progress(events, "baseline")
        require_progress(
            writes + [{"kind": "read", "phase": "baseline", "status": "ok"}], "baseline"
        )


class RecoveryActivity(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.pin = benchmark_report.preflight()

    def reduce(self, snapshots, events=()):
        return benchmark_report.invoke(
            ["--duckdb-recovery-activity"],
            self.pin,
            request={"resources": snapshots, "events": events},
        )

    @staticmethod
    def sample(time, cpu, memory, generation="first", phase="write"):
        return {
            "phase": phase,
            "disk": {
                "files": {"events.duckdb": {"bytes": 42}, "copy.csv": {"bytes": 99}}
            },
            "roles": {
                "server": {
                    "started_at": generation,
                    "sample": {
                        "time": time,
                        "cpu_ns": cpu,
                        "charged_memory_bytes": memory,
                        "network_bytes": {"eth0": {"RX": time}},
                    },
                }
            },
        }

    def test_rates_and_only_same_phase_and_process_resource_deltas(self):
        result = self.reduce(
            [
                self.sample(1, 0, 2),
                self.sample(2, 100_000_000, 3),
                self.sample(3, 0, 3, "second"),
                self.sample(4, 0, 4, "second", "recovery"),
            ],
            [
                {
                    "kind": "read",
                    "phase": "write",
                    "status": "ok",
                    "invocation_ns": 0,
                    "monotonic_ns": 1,
                },
                {
                    "kind": "read",
                    "phase": "write",
                    "status": "error",
                    "invocation_ns": 1,
                    "monotonic_ns": 10,
                },
            ],
        )
        cell = result["phase_sample_summaries"]["write"]["server"]
        self.assertEqual(cell["cpu_core_seconds"], 0.1)
        self.assertEqual(cell["window_s"], 1.0)
        self.assertEqual(cell["memory_mean_bytes"], 8 / 3)
        self.assertEqual(cell["network_bytes_last_sample"], {"eth0": {"RX": 3}})
        self.assertIsNone(
            result["phase_sample_summaries"]["recovery"]["server"][
                "cpu_mean_percent_one_core_100"
            ]
        )
        self.assertEqual(result["sampled_native_file_bytes_max"], 42)
        self.assertEqual(
            result["operation_rates"]["write/read"],
            {
                "window_s": 1e-8,
                "attempted": 2,
                "ok_per_s": 1e8,
                "error_per_s": 1e8,
            },
        )

    def test_idle_type_and_invalid_counters(self):
        first = self.sample(1, 1, 2**53 + 1)
        idle = self.sample(2, 1, 2**53 + 1)
        cell = self.reduce([first, idle])["phase_sample_summaries"]["write"]["server"]
        self.assertEqual(cell["memory_mean_bytes"], 2**53 + 1)
        self.assertIs(type(cell["cpu_peak_percent_one_core_100"]), int)
        with self.assertRaisesRegex(RuntimeError, "counters moved backwards"):
            self.reduce([first, self.sample(2, 0, 3)])
        with self.assertRaisesRegex(RuntimeError, "nonfinite resource accumulation"):
            self.reduce([self.sample(0, 0, 3), self.sample(1e-320, 1, 3)])
        with self.assertRaisesRegex(RuntimeError, "completed before invocation"):
            self.reduce(
                [first],
                [
                    {
                        "kind": "read",
                        "phase": "write",
                        "status": "ok",
                        "invocation_ns": 2,
                        "monotonic_ns": 1,
                    }
                ],
            )
        with self.assertRaisesRegex(RuntimeError, "mismatched operation outcome"):
            self.reduce(
                [first],
                [
                    {
                        "kind": "read",
                        "phase": "write",
                        "status": "mismatch",
                        "invocation_ns": 1,
                        "monotonic_ns": 2,
                    }
                ],
            )

    def test_history_captures_same_bytes_and_refuses_partial_or_linked_input(self):
        with tempfile.TemporaryDirectory() as directory:
            history = Path(directory) / "history.jsonl"
            data = b'{"a":1}\n'
            history.write_bytes(data)
            self.assertEqual(
                read_history(history), ([{"a": 1}], hashlib.sha256(data).hexdigest())
            )
            link = history.with_name("link.jsonl")
            link.symlink_to(history)
            with self.assertRaises(OSError):
                read_history(link)
            history.write_bytes(data[:-1])
            with self.assertRaisesRegex(ValueError, "Incomplete history"):
                read_history(history)

    def test_report_rejects_string_pass_verdict(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory).resolve()
            run = root / "duckdb-live" / "fixture"
            run.mkdir(parents=True)
            with (
                patch.object(recovery_report.bench, "RESULTS", root),
                patch.object(
                    recovery_report,
                    "load",
                    side_effect=[
                        {"passed": "false"},
                        {},
                        {"cleanup_errors": []},
                    ],
                ),
                self.assertRaisesRegex(RuntimeError, "recovery/cleanup did not pass"),
            ):
                recovery_report.publish(run)

    def test_recovery_report_accepts_supported_long_history(self):
        count = 70_000
        start = 1_000_000_000_000_000
        record = {
            "kind": "write",
            "phase": "post-checkpoint-tail",
            "status": "ok",
            "invocation_ns": start,
            "monotonic_ns": start + 100_000,
        }
        with tempfile.TemporaryDirectory() as directory:
            history = Path(directory) / "history.jsonl"
            with history.open("w") as stream:
                for index in range(count):
                    event = record | {
                        "invocation_ns": start + index * 200_000,
                        "monotonic_ns": start + index * 200_000 + 100_000,
                        "detail": "full witness detail stays outside the activity reducer",
                    }
                    stream.write(json.dumps(event) + "\n")
            self.assertGreater(history.stat().st_size, 8 * 1024 * 1024)
            events, digest = read_history(history)
            with history.open("rb") as stream:
                self.assertEqual(
                    digest, hashlib.file_digest(stream, "sha256").hexdigest()
                )
        request = recovery_report.activity_request([self.sample(1, 0, 1)], events)
        self.assertNotIn("detail", request["events"][0])
        self.assertGreater(
            len(json.dumps(request, separators=(",", ":"))), 8 * 1024 * 1024
        )
        result = benchmark_report.invoke(
            ["--duckdb-recovery-activity"], self.pin, request=request
        )
        self.assertEqual(
            result["operation_rates"]["post-checkpoint-tail/write"]["attempted"], count
        )


if __name__ == "__main__":
    unittest.main()
