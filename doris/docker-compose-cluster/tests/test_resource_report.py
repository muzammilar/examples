"""Pure resource arithmetic and owned evidence controls; no Docker required."""

import json
import os
import subprocess
from pathlib import Path
import tempfile
import unittest
from unittest.mock import patch

import resource_evidence
import report


def actor(cpu, read, write, rx, tx, memory):
    return {
        "id": "owned",
        "names": ["/z", "/a"],
        "counters": {
            "cpu_stats": {"cpu_usage": {"total_usage": cpu}},
            "memory_stats": {"usage": memory},
            "networks": {"eth0": {"rx_bytes": rx, "tx_bytes": tx}},
            "blkio_stats": {
                "io_service_bytes_recursive": [
                    {"op": "Read", "value": read},
                    {"op": "Write", "value": write},
                ]
            },
        },
    }


def native_storage():
    rows = {
        role: f"{i}\t/owned\n8:0 rbytes=9007199254740993 wbytes=20 rios=5 wios=6\n8:1 rbytes=7 wbytes=2 rios=1 wios=3\n"
        for i, role in enumerate(("fe1", "fe2", "fe3", "be1", "be2", "be3"), 1)
    }
    rows.update(
        {
            role + "_effective_config": {"recorded": role}
            for role in ("be1", "be2", "be3")
        }
    )
    return rows


class ResourceReport(unittest.TestCase):
    def setUp(self):
        temporary = tempfile.TemporaryDirectory()
        self.addCleanup(temporary.cleanup)
        self.root = Path(temporary.name).resolve()
        self.path = self.root / "results/resources.jsonl"
        self.path.parent.mkdir()
        change = patch.object(resource_evidence, "ROOT", self.root)
        change.start()
        self.addCleanup(change.stop)
        self.evidence = resource_evidence.ResourceEvidence()

    def stream(self, rows):
        header = {
            "type": "environment",
            "command": ["make", "verify"],
            "environment": {"local": True},
        }
        self.path.write_text("".join(json.dumps(row) + "\n" for row in [header, *rows]))

    def test_resets_are_lower_bounds_not_fresh_lifetime_work(self):
        values = [
            (1_000_000_000, 10, 0, 2**53 + 7, 100, 1),
            (1_500_000_000, 15, 5, 2**53 + 8, 110, 3),
            (200_000_000, 2, 1, 20, 3, 5),
            (400_000_000, 5, 3, 22, 6, 2),
        ]
        self.stream(
            [
                {
                    "type": "resources",
                    "elapsed_s": i,
                    "actors": [actor(*row), {"collector_error": "gone"}],
                }
                for i, row in enumerate(values)
            ]
        )
        result = self.evidence.check("resources", path=self.path)
        self.assertEqual(
            result["observed_deltas_lower_bound"],
            {
                "cpu_core_seconds": 0.7,
                "block_read_bytes": 8,
                "block_write_bytes": 7,
                "network_receive_bytes": 3,
                "network_transmit_bytes": 13,
            },
        )
        self.assertIs(
            type(result["observed_deltas_lower_bound"]["cpu_core_seconds"]), float
        )
        self.assertIs(
            type(result["observed_deltas_lower_bound"]["network_receive_bytes"]), int
        )
        self.assertIs(type(result["observation_s"]), int)
        self.assertEqual(result["observation_s"], 3)
        self.assertEqual(
            result["average_cpu_pct_of_one_core_lower_bound"], 0.7 / 3 * 100
        )
        self.assertEqual(result["sampled_actors"], ["/a", "/z"])
        self.assertEqual(
            result["sampled_total_memory_peak_bytes_including_page_cache"], 5
        )
        self.assertEqual(report.resources(self.path), result)

    def test_unobserved_or_one_sample_does_not_invent_a_rate(self):
        self.stream([])
        result = self.evidence.check("resources", path=self.path)
        self.assertEqual(result["samples"], 0)
        self.assertEqual(result["observation_s"], 0)
        self.assertIsNone(result["average_cpu_pct_of_one_core_lower_bound"])
        self.stream(
            [
                {
                    "type": "resources",
                    "elapsed_s": 1.5,
                    "actors": [actor(1, 0, 0, 0, 0, 5)],
                }
            ]
        )
        result = self.evidence.check("resources", path=self.path)
        self.assertEqual(result["observed_deltas_lower_bound"]["cpu_core_seconds"], 0.0)
        self.assertEqual(
            result["sampled_total_memory_peak_bytes_including_page_cache"], 5
        )
        self.assertIsNone(result["observed_block_read_bytes_per_s_lower_bound"])

    def test_nonfinite_rates_refuse_but_zero_duration_retains_null(self):
        for first, second in ((0, 1e-320), (1, 1)):
            self.stream(
                [
                    {
                        "type": "resources",
                        "elapsed_s": first,
                        "actors": [actor(1, 1, 1, 0, 0, 1)],
                    },
                    {
                        "type": "resources",
                        "elapsed_s": second,
                        "actors": [actor(2, 2, 2, 0, 0, 1)],
                    },
                ]
            )
            if first != second:
                with self.assertRaisesRegex(
                    RuntimeError, "nonfinite derived resource rate"
                ):
                    self.evidence.check("resources", path=self.path)
                result = subprocess.run(
                    [resource_evidence.BINARY, "resources", self.root, self.path],
                    capture_output=True,
                    text=True,
                    timeout=15,
                )
                self.assertNotEqual(result.returncode, 0)
                self.assertEqual(result.stdout, "")
            else:
                result = self.evidence.check("resources", path=self.path)
                for key in (
                    "average_cpu_pct_of_one_core_lower_bound",
                    "observed_block_read_bytes_per_s_lower_bound",
                    "observed_block_write_bytes_per_s_lower_bound",
                ):
                    self.assertIsNone(result[key])

    def storage(self, receipts):
        path = self.path.with_name("final-storage-cgroups.json")
        path.write_text(json.dumps(receipts))
        return self.evidence.check("storage", path=path)

    def test_storage_units_six_roles_and_exact_large_counters(self):
        final = native_storage()
        result = self.storage(final)
        self.assertEqual(result["storage_bytes"], 21)
        self.assertEqual(
            set(result["storage"]), {"fe1", "fe2", "fe3", "be1", "be2", "be3"}
        )
        for role in result["storage"].values():
            self.assertEqual(
                role["lifetime_block_counters_since_current_container_start"],
                {
                    "rbytes": 2**53 + 8,
                    "wbytes": 22,
                    "rios": 6,
                    "wios": 9,
                },
            )
        self.assertEqual(
            result["native_effective_backend_config"],
            {k: v for k, v in final.items() if k.endswith("_config")},
        )

    def test_incomplete_or_forged_role_receipts_are_not_a_storage_report(self):
        for changes in (
            {"foreign": "1 /elsewhere"},
            {"be1": "\n10 /owned"},
            {"be1": "2 /owned\n8:0 rbytes=4oops"},
        ):
            with self.subTest(changes=changes), self.assertRaises(RuntimeError):
                self.storage(native_storage() | changes)
        final = native_storage()
        del final["fe3"]
        with self.assertRaisesRegex(RuntimeError, "missing native role"):
            self.storage(final)

    def test_malformed_torn_duplicate_and_decreasing_streams_fail_closed(self):
        a = actor(1, 0, 0, 0, 0, 1)
        for rows in [
            [{"type": "resources", "elapsed_s": 0, "actors": [a, a]}],
            [{"type": "resources", "elapsed_s": 0, "actors": {"not": a}}],
            [
                {"type": "resources", "elapsed_s": 2, "actors": []},
                {"type": "resources", "elapsed_s": 1, "actors": []},
            ],
        ]:
            self.stream(rows)
            with self.assertRaises(RuntimeError):
                self.evidence.check("resources", path=self.path)
        self.path.write_text('{"type":"environment"}')
        with self.assertRaisesRegex(RuntimeError, "incomplete"):
            self.evidence.check("resources", path=self.path)

    def test_foreign_and_linked_resource_paths_refuse(self):
        self.stream([])
        link = self.path.with_name("link")
        link.symlink_to(self.path)
        with self.assertRaisesRegex(RuntimeError, "unlinked"):
            self.evidence.check("resources", path=link)
        outside = self.root / "foreign.jsonl"
        outside.write_bytes(self.path.read_bytes())
        with self.assertRaisesRegex(RuntimeError, "this example"):
            self.evidence.check("resources", path=outside)

    def test_changed_stream_cannot_publish_old_native_summary(self):
        self.stream([])
        original = self.path.stat()

        def changed(command, **kwargs):
            self.path.write_text(self.path.read_text().replace("verify", "mutate"))
            os.utime(self.path, ns=(original.st_atime_ns, original.st_mtime_ns))
            return subprocess.CompletedProcess(command, 0, stdout="{}", stderr="")

        with patch.object(resource_evidence.subprocess, "run", side_effect=changed):
            with self.assertRaisesRegex(RuntimeError, "changed during reduction"):
                self.evidence.check("resources", path=self.path)

    def test_stale_or_changed_reporter_cannot_read_or_publish(self):
        source = self.root / "source"
        source.mkdir()
        for name in resource_evidence.SOURCE_NAMES:
            (source / name).write_bytes((resource_evidence.SOURCE / name).read_bytes())
        main = source / "main.cpp"
        original = main.stat()
        main.write_bytes(main.read_bytes() + b"\n// changed source\n")
        os.utime(main, ns=(original.st_atime_ns, original.st_mtime_ns))
        with patch.object(resource_evidence, "SOURCE", source):
            with self.assertRaisesRegex(RuntimeError, "stale"):
                resource_evidence.ResourceEvidence()
        with patch.object(
            resource_evidence.subprocess, "check_output", return_value="stale"
        ):
            with self.assertRaisesRegex(RuntimeError, "stale"):
                resource_evidence.ResourceEvidence()
        with patch.object(
            resource_evidence, "identity", return_value=("changed", "changed")
        ), patch.object(resource_evidence.subprocess, "run") as native:
            with self.assertRaisesRegex(RuntimeError, "changed"):
                self.evidence.check("resources", path=self.path)
            native.assert_not_called()


if __name__ == "__main__":
    unittest.main()
