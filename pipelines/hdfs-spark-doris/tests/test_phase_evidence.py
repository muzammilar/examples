"""Offline phase accounting, exact means and failed-phase admission controls."""

import datetime
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest
from unittest.mock import patch

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "scripts"))
import curate
import phase_evidence
import resource_report


def counters(cpu=100, peak=10, io=True):
    text = f"METRIC:cpu.stat\nusage_usec {cpu}\nMETRIC:memory.peak\n{peak}\n"
    if io:
        text += "METRIC:io.stat\n8:0 rbytes=10 wbytes=20 rios=1 wios=2\n"
    return text


def actor(role, started="2026-11-28T00:00:00Z", cpu=100, status=0):
    return dict(role=role, started=started, output=counters(cpu), status=status)


class PhaseEvidence(unittest.TestCase):
    def setUp(self):
        temporary = tempfile.TemporaryDirectory()
        self.addCleanup(temporary.cleanup)
        self.root = Path(temporary.name).resolve()
        self.path = self.root / "results/test-1"
        self.path.mkdir(parents=True)
        for name, value in [("ROOT", self.root), ("_checker", None)]:
            change = patch.object(phase_evidence, name, value)
            change.start()
            self.addCleanup(change.stop)
        self.save(
            "status.json",
            {
                "started_ns": int(
                    datetime.datetime(
                        2026, 11, 28, tzinfo=datetime.timezone.utc
                    ).timestamp()
                    * 1e9
                )
            },
        )
        self.save("before-cgroups.json", {})
        self.save("after-cgroups.json", {})
        (self.path / "resources.jsonl").write_text("")

    def save(self, name, value):
        (self.path / name).write_text(json.dumps(value))

    def test_new_reset_stopped_and_unavailable_roles_preserve_scope_and_order(self):
        before = {
            "z": actor("stopped"),
            "b": actor("decreasing", cpu=200),
            "x": actor("restarted"),
        }
        after = {
            "r": actor("new", started="2026-11-28T00:00:01.123456789Z", cpu=50),
            "x": actor("restarted", started="2026-11-28T00:00:02Z"),
            "b": actor("decreasing", cpu=100),
            "u": actor("unavailable", started="2026-11-28T00:00:03Z", status=1),
        }
        self.save("before-cgroups.json", before)
        self.save("after-cgroups.json", after)
        result = resource_report.summarize(self.path)
        self.assertEqual(
            result["roles_created_within_phase_from_zero"], ["new", "unavailable"]
        )
        self.assertEqual(result["restarted_roles_excluded_from_delta"], ["restarted"])
        self.assertEqual(result["roles_stopped_before_final_counter"], ["stopped"])
        self.assertEqual(
            result["native_retained_role_deltas"],
            {"cpu_us": 50, "rbytes": 10, "wbytes": 20, "rios": 1, "wios": 2},
        )
        self.assertIsNone(result["sampled_cpu_mean_percent_one_core_100"])

    def test_pre_stop_is_separate_from_unavailable_shutdown_tail(self):
        self.save("before-cgroups.json", {"a": actor("kept", cpu=100)})
        self.save("pre-stop-cgroups.json", {"a": actor("kept", cpu=150)})
        result = resource_report.summarize(self.path)
        self.assertEqual(result["native_retained_role_deltas"]["cpu_us"], 50)
        self.assertEqual(
            result["native_delta_scope"],
            "through pre-stop snapshot; shutdown tail unavailable",
        )
        self.assertEqual(result["roles_stopped_before_final_counter"], [])

    def test_display_ties_and_exact_float_rational_mean(self):
        rows = [
            {"stats": [{"MemUsage": memory + "B / 1GiB", "CPUPerc": cpu + "%"}]}
            for memory, cpu in [("0.5", "0.1"), ("1.5", "0.2"), ("2.5", "0.3")]
        ]
        (self.path / "resources.jsonl").write_text("\n".join(map(json.dumps, rows)))
        result = resource_report.summarize(self.path)
        self.assertEqual(result["sampled_aggregate_memory_peak_bytes"], 2)
        self.assertEqual(result["sampled_aggregate_memory_mean_bytes"], 4 / 3)
        self.assertEqual(result["sampled_cpu_mean_percent_one_core_100"], 0.2)
        self.assertIs(type(result["sampled_aggregate_memory_peak_bytes"]), int)
        self.assertEqual(result["sample_count"], 3)

    def test_actor_logs_utf8_replacement_missing_metrics_and_peak_scope(self):
        data = {"cpu.stat": "usage_usec 12", "memory.peak": "21"}
        line = (
            json.dumps({"message": "PLACEHOLDER", "actor_counters": data})
            .encode()
            .replace(b"PLACEHOLDER", b"\xff")
        )
        (self.path / "driver.log").write_bytes(
            line
            + b"\nnot JSON\n"
            + b"ACTOR_COUNTERS "
            + json.dumps({"cpu.stat": "usage_usec 8", "memory.peak": "11"}).encode()
            + b"\n"
        )
        raw = resource_report.summarize(self.path)
        self.assertEqual(len(raw["actor_lifetime_counters"]), 2)
        original = raw
        result = curate.compact_resources(raw)
        self.assertIs(result, original)
        self.assertNotIn("actor_lifetime_counters", result)
        group = result["actor_role_totals"]["orders"]
        self.assertEqual(group["actors"], 2)
        self.assertEqual(group["counters"], {"cpu_us": 20, "memory.peak": 21})
        self.assertEqual(len(group["missing_metrics"]), 8)
        self.assertIn("Maximum individual actor", result["actor_peak_scope"])

    def test_cgroup_unknown_empty_and_multiple_devices_remain_distinct(self):
        self.assertNotIn(
            "rbytes", resource_report.parse("METRIC:cpu.stat\nusage_usec 12\n")
        )
        self.assertEqual(
            resource_report.parse("METRIC:io.stat\n"),
            dict(rbytes=0, wbytes=0, rios=0, wios=0),
        )
        self.assertEqual(
            resource_report.parse(
                "METRIC:io.stat\n8:0 rbytes=9007199254740993 wbytes=1\n8:1 rbytes=1 wbytes=2\n"
            )["rbytes"],
            9007199254740994,
        )
        for text in [
            "METRIC:cpu.stat\nusage_usec -1",
            "METRIC:io.stat\n8:0 rbytes=4oops",
            "METRIC:memory.peak\n18446744073709551616",
        ]:
            with self.assertRaises(ValueError):
                resource_report.parse(text)
        with self.assertRaises(ValueError):
            resource_report.memory_bytes("NaNGiB")

    def test_changed_input_and_symlink_or_foreign_phase_refuse(self):
        resource_report.summarize(self.path)
        alias = self.path.parent / "alias"
        alias.symlink_to(self.path)
        with self.assertRaises(ValueError):
            resource_report.summarize(alias)
        outside = self.root / "outside"
        outside.mkdir()
        for file in self.path.iterdir():
            if file.is_file():
                (outside / file.name).write_bytes(file.read_bytes())
        with self.assertRaisesRegex(ValueError, "inside example results"):
            resource_report.summarize(outside)
        before = (self.path / "status.json").stat()

        def changed(*args, **kwargs):
            self.save("status.json", {"started_ns": 1})
            os.utime(
                self.path / "status.json", ns=(before.st_atime_ns, before.st_mtime_ns)
            )
            return subprocess.CompletedProcess(args, 0, stdout="{}", stderr="")

        with patch.object(
            phase_evidence.subprocess, "run", side_effect=changed
        ), self.assertRaisesRegex(ValueError, "changed during reduction"):
            resource_report.summarize(self.path)

    def test_stale_source_same_mtime_and_wrong_gate_output_refuse(self):
        source = self.root / "source"
        source.mkdir()
        for name in ["CMakeLists.txt", "main.cpp"]:
            (source / name).write_bytes((phase_evidence.SOURCE / name).read_bytes())
        file = source / "main.cpp"
        before = file.stat()
        file.write_bytes(file.read_bytes() + b"\n// changed\n")
        os.utime(file, ns=(before.st_atime_ns, before.st_mtime_ns))
        with patch.object(phase_evidence, "SOURCE", source), self.assertRaisesRegex(
            ValueError, "Stale"
        ):
            phase_evidence.PhaseEvidence()
        checker = phase_evidence.PhaseEvidence()
        with patch.object(
            phase_evidence.subprocess,
            "run",
            return_value=subprocess.CompletedProcess([], 0, stdout="{}", stderr=""),
        ), self.assertRaisesRegex(ValueError, "did not admit"):
            checker.check("validate-phase", request={})


class ReportPublication(unittest.TestCase):
    def setUp(self):
        temporary = tempfile.TemporaryDirectory()
        self.addCleanup(temporary.cleanup)
        self.root = Path(temporary.name).resolve()
        change = patch.object(curate.lab, "ROOT", self.root)
        change.start()
        self.addCleanup(change.stop)
        self.historical = self.root / "reports/QUALIFICATION.json"
        self.historical.parent.mkdir()
        self.historical.write_bytes(b"preserve original report\n")

    def test_generated_report_does_not_replace_historical_publication(self):
        output = curate.publish({"verdict": {"datanode": "failed"}})
        self.assertEqual(output, self.root / ".build/qualification.json")
        self.assertEqual(
            json.loads(output.read_text()), {"verdict": {"datanode": "failed"}}
        )
        self.assertEqual(self.historical.read_bytes(), b"preserve original report\n")
        curate.publish({"new": True})
        self.assertEqual(json.loads(output.read_text()), {"new": True})
        self.assertEqual(list(output.parent.glob(".qualification-*")), [])

    def test_failed_staging_or_replace_preserves_previous_generated_report(self):
        output = curate.publish({"previous": True})
        before = output.read_bytes()
        for operation in ["fsync", "replace"]:
            with patch.object(
                curate.os, operation, side_effect=OSError("injected")
            ), self.assertRaisesRegex(OSError, "injected"):
                curate.publish({"previous": False})
            self.assertEqual(output.read_bytes(), before)
            self.assertEqual(list(output.parent.glob(".qualification-*")), [])

    def test_linked_ancestry_or_output_cannot_touch_foreign_sentinel(self):
        foreign = self.root / "foreign"
        foreign.mkdir()
        sentinel = foreign / "sentinel"
        sentinel.write_bytes(b"preserve")
        build = self.root / ".build"
        build.symlink_to(foreign)
        with self.assertRaisesRegex(ValueError, "ancestry"):
            curate.publish({})
        build.unlink()
        build.mkdir()
        output = build / "qualification.json"
        output.symlink_to(sentinel)
        with self.assertRaisesRegex(ValueError, "regular"):
            curate.publish({})
        output.unlink()
        output.symlink_to(foreign / "absent")
        with self.assertRaisesRegex(ValueError, "regular"):
            curate.publish({})
        self.assertEqual(sentinel.read_bytes(), b"preserve")
        self.assertFalse((foreign / "absent").exists())


class NativeBoundaryTests(unittest.TestCase):
    def test_unknown_io_tokens_cannot_change_cpu_or_memory(self):
        parsed = resource_report.parse(
            "METRIC:cpu.stat\nusage_usec 12\nMETRIC:memory.peak\n34\nMETRIC:io.stat\n8:0 cpu_us=999 memory.peak=999 rbytes=1\n"
        )
        self.assertEqual(
            parsed,
            dict(cpu_us=12, **{"memory.peak": 34}, rbytes=1, wbytes=0, rios=0, wios=0),
        )
        with self.assertRaises(ValueError):
            resource_report.memory_bytes("0x1MiB")

    def test_failed_run_reference_is_a_nonempty_name(self):
        for case in [None, "", False]:
            with self.assertRaises(ValueError):
                phase_evidence.check(
                    "validate-phase",
                    request={
                        "phase": "datanode-failure",
                        "case": case,
                        "status": {"passed": False},
                        "repair": {"passed": True},
                        "failed_case": case,
                    },
                )

    def test_native_path_traversal_refuses_before_any_phase_read(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary).resolve()
            (root / "results/sub").mkdir(parents=True)
            (root / "outside").mkdir()
            result = subprocess.run(
                [
                    phase_evidence.BINARY,
                    "summarize",
                    root,
                    root / "results/sub/../../outside",
                ],
                env={},
                text=True,
                capture_output=True,
            )
            self.assertNotEqual(result.returncode, 0)
            self.assertEqual(result.stdout, "")
            self.assertIn("Noncanonical phase evidence path", result.stderr)
