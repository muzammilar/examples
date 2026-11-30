"""Legacy resource projection and source-bound host bridge; no live services."""

import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest
from unittest.mock import patch

sys.path.insert(0, str(Path(__file__).absolute().parents[1] / "scripts"))
import resource_evidence
import resource_report

ROOT = Path(__file__).absolute().parents[1]
HEADER = {"type": "environment", "run_id": 1, "fixture": "owned"}


def actor(name, second, cpu, memory, received):
    return {
        "id": name,
        "names": ["/" + name],
        "counters": {
            "read": f"2026-11-30T00:00:0{second}.123456789Z",
            "cpu_stats": {"cpu_usage": {"total_usage": cpu}},
            "memory_stats": {"usage": memory},
            "networks": {"eth0": {"rx_bytes": received, "tx_bytes": 10}},
        },
    }


@unittest.skipUnless(
    os.environ.get("CDC_CHECK_RESOURCE_EVIDENCE") == "1",
    "run make check-resource-evidence for native resource controls",
)
class ResourceReport(unittest.TestCase):
    def setUp(self):
        temporary = tempfile.TemporaryDirectory()
        self.addCleanup(temporary.cleanup)
        self.root = Path(temporary.name).resolve()
        self.path = self.root / "resources.jsonl"

    def stream(self, *snapshots):
        rows = [HEADER, *({"type": "resources", "actors": rows} for rows in snapshots)]
        self.path.write_text("".join(json.dumps(row) + "\n" for row in rows))

    def test_local_source_and_legacy_shape_preserve_exact_reset_math(self):
        self.assertEqual(resource_evidence.ROOT, ROOT)
        self.assertEqual(
            resource_evidence.SOURCE, (ROOT / "resource-evidence").resolve()
        )
        first = actor("z", 0, 2_000_000_000, 10, 2**53 + 7)
        first["configuration"] = {"image_id": "recorded-image"}
        self.stream(
            [first],
            [
                actor("a", 1, 4_000_000_000, 6, 0),
                actor("z", 1, 3_000_000_000, 20, 2**53 + 8),
            ],
            [actor("z", 2, 500_000_000, 15, 20)],
        )
        report = resource_report.reduce(self.path)
        self.assertEqual(
            set(report),
            {
                "evidence",
                "environment",
                "sampled_aggregate_memory_peak_bytes",
                "actors",
                "limits",
            },
        )
        self.assertEqual(report["sampled_aggregate_memory_peak_bytes"], 26)
        self.assertEqual(report["environment"], HEADER)
        writer, once = report["actors"]
        self.assertEqual(writer["name"], "/z")
        self.assertEqual(writer["configuration"], first["configuration"])
        self.assertEqual(writer["samples"], 3)
        self.assertEqual(writer["peak_memory_bytes"], 20)
        self.assertEqual(writer["sampled_mean_memory_bytes"], 15.0)
        self.assertIs(type(writer["sampled_mean_memory_bytes"]), float)
        self.assertEqual(writer["observed_s"], 2.0)
        self.assertEqual(writer["counter_resets"], 2)
        self.assertEqual(
            writer["counter_deltas"],
            {"cpu_core_s": 1.5, "network_rx_bytes": 21, "network_tx_bytes": 0},
        )
        self.assertIs(type(writer["counter_deltas"]["network_rx_bytes"]), int)
        self.assertEqual(writer["cpu_utilization_pct_one_core_min"], 100.0)
        self.assertEqual(writer["cpu_utilization_pct_one_core_max"], 100.0)
        self.assertEqual(writer["cpu_utilization_pct_one_core_average"], 75.0)
        self.assertEqual(once["name"], "/a")
        self.assertEqual(once["counter_deltas"], {})
        self.assertNotIn("cpu_utilization_pct_one_core_average", once)
        for entry in report["actors"]:
            self.assertNotIn("container_lifetime_counters_at_last_sample", entry)

    def test_cli_is_invocation_directory_independent_and_empty_is_not_measured(self):
        self.stream()
        report = json.loads(
            subprocess.check_output(
                [sys.executable, ROOT / "scripts/resource_report.py", self.path],
                cwd=self.root,
                text=True,
                timeout=15,
            )
        )
        self.assertEqual(report["evidence"], str(self.path))
        self.assertEqual(report["actors"], [])
        self.assertEqual(report["sampled_aggregate_memory_peak_bytes"], 0)
        self.assertNotIn("sampled_aggregate_memory_mean_bytes", report)

    def test_torn_and_duplicate_snapshot_cannot_publish_report(self):
        self.stream([actor("a", 1, 100, 10, 10)] * 2)
        with self.assertRaisesRegex(RuntimeError, "duplicate actor"):
            resource_report.reduce(self.path)
        self.path.write_text(json.dumps(HEADER))
        with self.assertRaisesRegex(RuntimeError, "unterminated"):
            resource_report.reduce(self.path)

    def test_linked_input_and_foreign_source_refuse(self):
        self.stream()
        linked = self.root / "linked"
        linked.symlink_to(self.path)
        with self.assertRaisesRegex(RuntimeError, "unlinked resource input"):
            resource_report.reduce(linked)
        parent = self.root / "parent"
        parent.symlink_to(self.root, target_is_directory=True)
        with self.assertRaisesRegex(RuntimeError, "unlinked resource input"):
            resource_report.reduce(parent / self.path.name)
        with patch.object(resource_evidence, "ROOT", self.root):
            with self.assertRaisesRegex(RuntimeError, "tracked bridge"):
                resource_report.reduce(self.path)

    def test_stale_binary_cannot_read_saved_stream(self):
        with patch.object(
            resource_evidence.subprocess, "check_output", return_value="stale"
        ), patch.object(resource_evidence, "stream_identity") as inspect:
            with self.assertRaisesRegex(RuntimeError, "stale"):
                resource_report.reduce(self.path)
            inspect.assert_not_called()

    def test_native_failure_or_incomplete_shape_is_never_projected_as_success(self):
        for text in (
            "{broken",
            "true",
            "{}",
            '{"actors":[],"sampled_aggregate_memory_mean_bytes":0}',
        ):
            with self.subTest(text=text), patch.object(
                resource_report, "native_reduce", return_value=text
            ):
                with self.assertRaises((ValueError, TypeError, KeyError)):
                    resource_report.reduce(self.path)
        with patch.object(
            resource_report, "native_reduce", side_effect=RuntimeError("refused")
        ):
            with self.assertRaisesRegex(RuntimeError, "refused"):
                resource_report.reduce(self.path)


if __name__ == "__main__":
    unittest.main()
