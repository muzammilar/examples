"""Offline Pod counter, native receipt and source binding controls."""

import json
import os
from pathlib import Path
import subprocess
import tempfile
import unittest
from unittest.mock import patch

import resource_evidence


def pod(stamp, cpu, working=1, rss=2, uid="uid", name="pod"):
    return {
        "podRef": {"uid": uid, "name": name},
        "cpu": {"time": stamp, "usageCoreNanoSeconds": cpu},
        "memory": {"workingSetBytes": working, "rssBytes": rss},
    }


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
        self.oracle = resource_evidence.ResourceEvidence()

    def history(self, points):
        self.path.write_text(
            "".join(json.dumps({"nodes": [{"pods": group}]}) + "\n" for group in points)
        )
        return self.oracle.check("history", self.path)

    def test_suppression_precedes_reset_and_next_interval_uses_reset_counter(self):
        stamps = [
            "2026-11-27T00:00:00Z",
            "2026-11-27T00:00:00.010Z",
            "2026-11-27T00:00:01Z",
            "2026-11-27T00:00:02Z",
            "2026-11-27T00:00:03Z",
            "2026-11-27T00:00:04Z",
        ]
        values = [100, 50, None, 500, 200, 1000000200]
        result = self.history(
            [
                [pod(stamp, cpu, i, None)]
                for i, (stamp, cpu) in enumerate(zip(stamps, values))
            ]
        )["actors"][0]
        self.assertEqual(result["samples"], 6)
        self.assertEqual(result["suppressed_stale_or_invalid_cpu_intervals"], 3)
        self.assertEqual(result["observed_cpu_counter_resets"], 1)
        self.assertEqual(result["observed_cpu_core_seconds_lower_bound"], 1.0)
        self.assertEqual(result["sampled_cpu_mean_pct_one_core"], 100.0)
        self.assertEqual(result["sampled_cpu_peak_pct_one_core"], 100.0)
        self.assertEqual(result["sampled_working_set_max_bytes"], 5)
        self.assertIsNone(result["sampled_rss_max_bytes"])
        self.assertNotIn("cpu_interval_rates", result)

    def test_actor_uid_order_missing_times_and_timezone_fraction_rounding(self):
        result = self.history(
            [
                [
                    pod(None, 1, uid="second"),
                    pod("2026-11-27T01:00:00.123456789+01:00", 0, uid="first"),
                ],
                [
                    pod(None, 2, uid="second"),
                    pod("2026-11-27T00:00:01.123456Z", 1_000_000_000, uid="first"),
                ],
            ]
        )["actors"]
        self.assertEqual([a["pod_uid"] for a in result], ["second", "first"])
        self.assertIsNone(result[0]["sampled_cpu_mean_pct_one_core"])
        self.assertEqual(result[0]["suppressed_stale_or_invalid_cpu_intervals"], 1)
        self.assertEqual(result[1]["sampled_cpu_mean_pct_one_core"], 100.0)

    def test_damaged_streams_refuse_without_json(self):
        for raw in ['{"nodes":[]}', '{"nodes":[],"nodes":[]}\n', '{"nodes":{}}\n']:
            self.path.write_text(raw)
            result = subprocess.run(
                [resource_evidence.BINARY, "history", self.root, self.path],
                env={},
                text=True,
                capture_output=True,
            )
            self.assertNotEqual(result.returncode, 0)
            self.assertEqual(result.stdout, "")
        for point in [
            pod("2026-02-30T00:00:00Z", 1),
            pod("2026-01-01T00:00:00Z", True),
        ]:
            with self.assertRaises(RuntimeError):
                self.history([[point]])

    def native(self, no_io=False):
        directory = self.path.parent / "native"
        directory.mkdir(exist_ok=True)
        for kind in ("fe", "be"):
            for index in range(3):
                role = f"orders-{kind}-{index}"
                (directory / (role + "-disk.txt")).write_text("123 /owned\n2 /owned\n")
                io = (
                    ""
                    if no_io
                    else "8:0 rbytes=9007199254740993 wbytes=4 rios=5 wios=6\n8:1 rbytes=1 wbytes=2 rios=3 wios=4\n"
                )
                (directory / (role + "-cgroup.txt")).write_text(
                    "cpu.stat\nusage_usec 1500000\nmemory.current\n999\nmemory.peak\n123456\nio.stat\n"
                    + io
                )
        return directory

    def test_native_units_large_integer_io_and_missing_io_are_distinct(self):
        directory = self.native()
        result = self.oracle.check("native", directory)
        self.assertEqual(len(result["storage"]), 6)
        self.assertEqual(
            result["storage"]["orders-fe-0"],
            {"logical_directory_bytes": 123, "allocated_directory_bytes": 2048},
        )
        cgroup = result["cgroups"]["orders-be-0"]
        self.assertEqual(cgroup["current_container_cpu_core_seconds"], 1.5)
        self.assertEqual(
            cgroup["current_container_native_charged_memory_peak_bytes"], 123456
        )
        self.assertEqual(
            cgroup["current_container_lifetime_io"],
            {"rbytes": 9007199254740994, "wbytes": 6, "rios": 8, "wios": 10},
        )
        self.native(no_io=True)
        self.assertIsNone(
            self.oracle.check("native", directory)["cgroups"]["orders-fe-0"][
                "current_container_lifetime_io"
            ]
        )
        (directory / "orders-fe-0-disk.txt").unlink()
        with self.assertRaisesRegex(RuntimeError, "Missing native resource roles"):
            self.oracle.check("native", directory)

    def test_links_foreign_paths_and_changed_input_cannot_publish(self):
        self.history([])
        link = self.path.with_name("alias")
        link.symlink_to(self.path)
        with self.assertRaises(RuntimeError):
            self.oracle.check("history", link)
        outside = self.root / "outside.jsonl"
        outside.write_bytes(self.path.read_bytes())
        with self.assertRaisesRegex(RuntimeError, "outside example"):
            self.oracle.check("history", outside)
        before = self.path.stat()

        def change(*args, **kwargs):
            self.path.write_text('{"nodes":[]}\n')
            os.utime(self.path, ns=(before.st_atime_ns, before.st_mtime_ns))
            return subprocess.CompletedProcess(args, 0, stdout="{}", stderr="")

        with patch.object(resource_evidence.subprocess, "run", side_effect=change):
            with self.assertRaisesRegex(RuntimeError, "changed during reduction"):
                self.oracle.check("history", self.path)

    def test_equal_mtime_edited_source_is_stale(self):
        source = self.root / "source"
        source.mkdir()
        for name in resource_evidence.INPUTS:
            (source / name).write_bytes((resource_evidence.SOURCE / name).read_bytes())
        path = source / "main.cpp"
        before = path.stat()
        path.write_bytes(path.read_bytes() + b"\n// changed\n")
        os.utime(path, ns=(before.st_atime_ns, before.st_mtime_ns))
        with patch.object(resource_evidence, "SOURCE", source):
            with self.assertRaisesRegex(RuntimeError, "Stale"):
                resource_evidence.ResourceEvidence()

    def test_exact_float_rational_mean_is_preserved(self):
        result = self.history(
            [
                [pod(f"2026-11-27T00:00:0{i}Z", cpu)]
                for i, cpu in enumerate([0, 1_000_000, 3_000_000, 6_000_000])
            ]
        )["actors"][0]
        self.assertEqual(result["sampled_cpu_mean_pct_one_core"], 0.2)
        self.assertNotEqual(
            result["sampled_cpu_mean_pct_one_core"], (0.1 + 0.2 + 0.3) / 3
        )

    def test_integer_and_record_bounds_fail_closed(self):
        for cpu in [-1, 2**64, 1.5]:
            with self.subTest(cpu=cpu), self.assertRaises(RuntimeError):
                self.history([[pod("2026-11-27T00:00:00Z", cpu)]])
        self.path.write_text(
            json.dumps({"nodes": [], "padding": "x" * (4 * 1024 * 1024)}) + "\n"
        )
        with self.assertRaisesRegex(RuntimeError, "versized"):
            self.oracle.check("history", self.path)
        directory = self.native()
        (directory / "orders-be-0-disk.txt").write_text(
            f"1 /owned\n{2**64//1024} /owned\n"
        )
        with self.assertRaisesRegex(RuntimeError, "overflow"):
            self.oracle.check("native", directory)

    def test_native_directory_input_roster_and_identity_are_fenced(self):
        directory = self.native()

        def change(*args, **kwargs):
            (directory / "orders-be-0-disk.txt").unlink()
            return subprocess.CompletedProcess(args, 0, stdout="{}", stderr="")

        with patch.object(resource_evidence.subprocess, "run", side_effect=change):
            with self.assertRaisesRegex(RuntimeError, "changed during reduction"):
                self.oracle.check("native", directory)

    def test_native_numeric_suffix_and_wrong_memory_label_refuse(self):
        directory = self.native()
        path = directory / "orders-be-0-cgroup.txt"
        original = path.read_text()
        for altered in [
            original.replace("usage_usec 1500000", "usage_usec 1500000oops"),
            original.replace("memory.peak", "memoryXpeak"),
        ]:
            path.write_text(altered)
            with self.assertRaises(RuntimeError):
                self.oracle.check("native", directory)


class ReportPublication(unittest.TestCase):
    def setUp(self):
        import report

        self.publisher = report
        temporary = tempfile.TemporaryDirectory()
        self.addCleanup(temporary.cleanup)
        self.root = Path(temporary.name).resolve()
        change = patch.object(report.kube, "ROOT", self.root)
        change.start()
        self.addCleanup(change.stop)

    def test_failed_recovery_blocks_publication_with_optimized_python(self):
        results = self.root / "results"
        native = results / "native-control"
        native.mkdir(parents=True)
        for index in range(3):
            (native / f"orders-be-{index}-effective-config.json").write_text("[]")
        for mode, passed in (("backend", False), ("operator", True)):
            directory = results / f"{mode}-recovery-control"
            directory.mkdir()
            (directory / "result.json").write_text(json.dumps({"passed": passed}))
        for name in (
            "results/docker-environment.json",
            "config/upstream.json",
            ".build/source-inventory.json",
        ):
            path = self.root / name
            path.parent.mkdir(exist_ok=True)
            path.write_text("{}")
        with self.assertRaisesRegex(
            RuntimeError, "backend recovery receipt did not pass"
        ):
            self.publisher.main()
        self.assertFalse((self.root / ".build/operator-report.json").exists())

    def test_normal_main_preserves_historical_report_and_replaces_generated(self):
        historical = self.root / "reports/INITIAL_RESULTS.json"
        historical.parent.mkdir()
        historical.write_bytes(b"original historical bytes\n")
        with patch.object(
            self.publisher, "collect_report", return_value={"passed": False}
        ):
            output = self.publisher.main()
        self.assertEqual(output, self.root / ".build/operator-report.json")
        self.assertEqual(json.loads(output.read_text()), {"passed": False})
        self.assertEqual(historical.read_bytes(), b"original historical bytes\n")
        self.publisher.publish({"passed": True})
        self.assertEqual(json.loads(output.read_text()), {"passed": True})
        self.assertEqual(list(output.parent.glob(".operator-report-*")), [])

    def test_failed_staging_and_replace_preserve_previous_publication(self):
        output = self.publisher.publish({"previous": True})
        original = output.read_bytes()
        for operation in ("fsync", "replace"):
            with patch.object(
                self.publisher.os, operation, side_effect=OSError("injected")
            ):
                with self.assertRaisesRegex(OSError, "injected"):
                    self.publisher.publish({"previous": False})
            self.assertEqual(output.read_bytes(), original)
            self.assertEqual(list(output.parent.glob(".operator-report-*")), [])

    def test_linked_output_and_ancestry_refuse_without_touching_target(self):
        foreign = self.root / "foreign"
        foreign.mkdir()
        sentinel = foreign / "sentinel.json"
        sentinel.write_bytes(b"preserve")
        build = self.root / ".build"
        build.symlink_to(foreign, target_is_directory=True)
        with self.assertRaisesRegex(RuntimeError, "linked"):
            self.publisher.publish({})
        build.unlink()
        build.mkdir()
        output = build / "operator-report.json"
        output.symlink_to(sentinel)
        with self.assertRaisesRegex(RuntimeError, "unlinked"):
            self.publisher.publish({})
        output.unlink()
        output.symlink_to(foreign / "absent.json")
        with self.assertRaisesRegex(RuntimeError, "unlinked"):
            self.publisher.publish({})
        self.assertEqual(sentinel.read_bytes(), b"preserve")
        self.assertFalse((foreign / "absent.json").exists())
