import importlib.util
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest
from unittest.mock import patch


ROOT = Path(__file__).resolve().parents[1]
SCRIPT = ROOT / "scripts/resource_report.py"
SPEC = importlib.util.spec_from_file_location("resource_report", SCRIPT)
REPORT = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(REPORT)
HEADER = {"type": "environment", "run_id": 123, "fixture": "control"}


def actor(identifier, second, cpu, memory, rx, *, read_ios=None):
    counters = {
        "read": f"2026-11-30T00:00:0{second}.123456789Z",
        "cpu_stats": {"cpu_usage": {"total_usage": cpu}},
        "memory_stats": {"usage": memory},
        "networks": None if rx is None else {"eth0": {"rx_bytes": rx, "tx_bytes": 10}},
    }
    if read_ios is not None:
        counters["blkio_stats"] = {
            "io_serviced_recursive": [{"op": "Read", "value": read_ios}]
        }
    return {"id": identifier, "names": [f"/{identifier}"], "counters": counters}


@unittest.skipUnless(
    os.environ.get("CDC_CHECK_RESOURCE_EVIDENCE") == "1",
    "run the native resource reducer controls with make check-resource-evidence",
)
class ResourceReportTests(unittest.TestCase):
    def setUp(self):
        temporary = tempfile.TemporaryDirectory()
        self.addCleanup(temporary.cleanup)
        self.path = Path(temporary.name).resolve() / "resource.jsonl"

    def stream(self, *snapshots):
        rows = [
            HEADER,
            *({"type": "resources", "actors": actors} for actors in snapshots),
        ]
        self.path.write_text("".join(json.dumps(row) + "\n" for row in rows))

    def cli(self):
        return subprocess.run(
            [sys.executable, SCRIPT, self.path],
            text=True,
            capture_output=True,
            timeout=30,
        )

    def test_exact_counters_resets_coverage_and_order(self):
        first = actor("z", 0, 2_000_000_000, 10, 2**53 + 7, read_ios=2)
        first["configuration"] = {"image_id": "sha256:example"}
        self.stream(
            [first],
            [
                actor("a", 1, 4_000_000_000, 6, None),
                actor("z", 1, 3_000_000_000, 20, 2**53 + 8, read_ios=3),
                {"id": "vanished", "collector_error": "gone"},
            ],
            [actor("z", 2, 500_000_000, 15, 20, read_ios=0)],
        )
        report = json.loads(REPORT.reduce(self.path))
        self.assertEqual(report["evidence"], str(self.path))
        self.assertEqual(report["environment"], HEADER)
        self.assertEqual(report["sampled_aggregate_memory_peak_bytes"], 26)
        self.assertEqual(report["sampled_aggregate_memory_mean_bytes"], 17.0)
        writer, single_sample = report["actors"]
        self.assertEqual(writer["name"], "/z")
        self.assertEqual(writer["configuration"], first["configuration"])
        self.assertEqual(writer["samples"], 3)
        self.assertEqual(writer["observed_s"], 2.0)
        self.assertEqual(writer["counter_resets"], 3)
        self.assertEqual(
            writer["counter_deltas"],
            {
                "cpu_core_s": 1.5,
                "disk_read_ios": 1,
                "network_rx_bytes": 21,
                "network_tx_bytes": 0,
            },
        )
        self.assertIs(type(writer["counter_deltas"]["network_rx_bytes"]), int)
        self.assertIs(type(writer["counter_deltas"]["cpu_core_s"]), float)
        self.assertEqual(writer["cpu_utilization_pct_one_core_min"], 100.0)
        self.assertEqual(writer["cpu_utilization_pct_one_core_max"], 100.0)
        self.assertEqual(writer["cpu_utilization_pct_one_core_average"], 75.0)
        self.assertEqual(single_sample["name"], "/a")
        self.assertEqual(single_sample["counter_deltas"], {})
        self.assertNotIn("cpu_utilization_pct_one_core_average", single_sample)
        self.assertEqual(
            single_sample["container_lifetime_counters_at_last_sample"][
                "network_rx_bytes"
            ],
            0,
        )

    def test_disk_counter_gap_has_no_implied_delta(self):
        self.stream(
            [actor("a", 0, 100, 10, 10, read_ios=100)],
            [actor("a", 1, 101, 10, 10)],
            [actor("a", 2, 102, 10, 10, read_ios=150)],
        )
        report = json.loads(REPORT.reduce(self.path))["actors"][0]
        self.assertNotIn("disk_read_ios", report["counter_deltas"])
        self.assertEqual(
            report["container_lifetime_counters_at_last_sample"]["disk_read_ios"], 150
        )

    def test_header_only_exposes_missing_observation(self):
        self.stream()
        report = json.loads(REPORT.reduce(self.path))
        self.assertEqual(report["sampled_aggregate_memory_peak_bytes"], 0)
        self.assertIsNone(report["sampled_aggregate_memory_mean_bytes"])
        self.assertEqual(report["actors"], [])

    def test_incomplete_or_corrupt_stream_has_no_report(self):
        present = actor("a", 1, 10, 10, 10)
        support_missing = actor("b", 1, 10, 10, 10)
        support_missing["counters"]["memory_stats"] = None
        impossible_clock = actor("c", 1, 10, 10, 10)
        impossible_clock["counters"]["read"] = "2026-02-30T00:00:00Z"
        header = json.dumps(HEADER) + "\n"
        for raw, error in (
            ("", "missing resource environment"),
            (header.rstrip(), "unterminated resource observation"),
            (header + '{"type":\n', "parse error"),
            (header + header, "unexpected resource record"),
            (
                header
                + json.dumps({"type": "resources", "actors": [present, present]})
                + "\n",
                "duplicate actor",
            ),
            (
                header
                + json.dumps({"type": "resources", "actors": [support_missing]})
                + "\n",
                "expected a Docker counter group",
            ),
            (
                header
                + json.dumps({"type": "resources", "actors": [impossible_clock]})
                + "\n",
                "invalid Docker UTC timestamp",
            ),
        ):
            with self.subTest(error=error):
                self.path.write_text(raw)
                result = self.cli()
                self.assertNotEqual(result.returncode, 0)
                self.assertEqual(result.stdout, "")
                self.assertIn(error, result.stderr)

    def test_linked_input_refuses_before_reduction(self):
        self.stream()
        original = self.path.read_bytes()
        target = self.path.with_name("unlinked.jsonl")
        self.path.rename(target)
        self.path.symlink_to(target)
        result = self.cli()
        self.assertNotEqual(result.returncode, 0)
        self.assertEqual(result.stdout, "")
        self.assertIn("regular unlinked resource input", result.stderr)
        self.assertEqual(target.read_bytes(), original)

    def test_stale_binary_never_reads_stream(self):
        with (
            patch.object(REPORT.subprocess, "check_output", return_value="stale"),
            patch.object(REPORT, "stream_identity") as stat,
        ):
            with self.assertRaisesRegex(RuntimeError, "reducer is stale"):
                REPORT.reduce(self.path)
            stat.assert_not_called()

    def test_file_changed_during_read_cannot_publish_report(self):
        self.stream()
        before = self.path.stat()
        identity = REPORT.native_identity()

        def changed(*args, **kwargs):
            original = self.path.read_bytes()
            replacement = original.replace(b'"control"', b'"changed"', 1)
            self.assertNotEqual(original, replacement)
            self.assertEqual(len(original), len(replacement))
            self.path.write_bytes(replacement)
            os.utime(self.path, ns=(before.st_atime_ns, before.st_mtime_ns))
            return subprocess.CompletedProcess(
                args[0], 0, stdout='{"old": true}', stderr=""
            )

        with (
            patch.object(REPORT.subprocess, "check_output", return_value=identity[0]),
            patch.object(REPORT.subprocess, "run", side_effect=changed),
        ):
            with self.assertRaisesRegex(RuntimeError, "changed during reduction"):
                REPORT.reduce(self.path)
