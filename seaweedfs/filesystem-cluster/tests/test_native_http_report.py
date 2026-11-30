"""Native HTTP folds and completed-case guards, without a running lab."""

import copy
import hashlib
import importlib
import json
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest
from unittest.mock import patch

ROOT = Path(__file__).resolve().parents[1]
sys.path[:0] = [str(ROOT / "projects/native-http"), str(ROOT / "scripts")]
import native_report
import report


class NativeHTTP(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.binary = ROOT / ".build/qualification-report/seaweedfs-qualification-report"
        if not cls.binary.is_file():
            raise unittest.SkipTest("Run make build-qualification-report")

    def setUp(self):
        self.temporary = tempfile.TemporaryDirectory()
        self.addCleanup(self.temporary.cleanup)
        self.root = Path(self.temporary.name).resolve()
        self.args = {
            "comparison": "results/native-http/comparison-test",
            "fault": "results/native-http/fault-test",
            "observer": "results/observer.jsonl",
            "before": "results/before.json",
            "after": "results/after.json",
        }
        self.comparison = self.root / self.args["comparison"]
        self.fault = self.root / self.args["fault"]
        self.stats = {
            "count": 2, "operations_per_s": 500.0,
            "p50_ms": 1.0, "p95_ms": 3.0, "p99_ms": 3.0, "max_ms": 3.0,
        }
        self.result = {
            "selected_depth": 3, "files_per_trial": 2, "payload_bytes": 262144,
            "same_bytes_per_pair": True, "limits": [], "trials": [],
            "aggregate": {backend: {op + "_operations_per_s": {
                "median": 500.0, "min": 500.0, "max": 500.0,
            } for op in ("write", "read")} for backend in ("fuse", "http")},
        }
        for repeat in range(1, 4):
            for backend in ("fuse", "http"):
                run = "run-" + str(repeat)
                self.result["trials"].append({
                    "repeat": repeat, "backend": backend, "run": run,
                    "order": ["fuse", "http"] if repeat % 2 else ["http", "fuse"],
                    "write": dict(self.stats), "read": dict(self.stats),
                })
                for operation in ("seed", "read"):
                    event = "ack" if operation == "seed" else (
                        "body_read" if backend == "fuse" else "read")
                    rows = [{"event": "source", "sha256": "a" * 64}]
                    rows += [{"event": event, "run": run, "sequence": i,
                              "duration_ms": duration} for i, duration in enumerate((1.0, 3.0))]
                    rows += [{"event": "resources", "rss": 123}]
                    self.write(self.comparison / f"repeat-{repeat}/{backend}-{operation}.log", rows, journal=True)
        self.write(self.comparison / "result.json", self.result)
        for directory in (self.comparison, self.fault):
            self.write(directory / "status.json", {"passed": True})
        self.write(self.fault / "result.json", {"run": "fault-run", "verified": {"acks": 1}})
        self.write(self.fault / "writer.log", [{"event": "ack", "duration_ms": 2}], journal=True)
        self.write(self.fault / "reader.log", [{"event": "rpc_error", "error": "outage"}], journal=True)
        self.write(self.root / self.args["observer"], [{"type": "environment"}], journal=True)
        for name, cpu, io in (("before", 2000000, 2), ("after", 3000000, 5)):
            self.write(self.root / self.args[name], {
                "volumes": {"volume0": {"allocated_bytes": 10}},
                "native_cgroups": {"volume0": {
                    "measurement_error": None,
                    "counters": f"METRIC:cpu.stat\nusage_usec {cpu}\nMETRIC:io.stat\n8:1 rbytes={io}\nMETRIC:memory.peak\n100\nMETRIC:cache_bytes\n200 /cache\n",
                }},
            })

    def write(self, path, value, journal=False):
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text("".join(json.dumps(row) + "\n" for row in value) if journal else json.dumps(value))

    def invoke(self, request=None, mode="--native-http"):
        command = [str(self.binary), mode]
        if mode == "--native-http":
            command.append(str(self.root))
        return subprocess.run(command, input=json.dumps(request or self.args), text=True,
                              capture_output=True, timeout=30)

    def test_complete_case_and_exact_artifact_hashes(self):
        completed = self.invoke()
        self.assertEqual(completed.returncode, 0, completed.stderr)
        result = json.loads(completed.stdout)
        self.assertEqual(len(result["process_resources"]), 12)
        self.assertEqual(result["fault"]["actors"]["reader"]["errors"], {"outage": 1})
        self.assertEqual(result["native_cgroups"]["volume0"]["block_io_delta"], {"rbytes": 3})
        for name, sha in result["provenance"]["native_curator"]["artifacts_sha256"].items():
            self.assertEqual(sha, hashlib.sha256((self.root / name).read_bytes()).hexdigest())

    def test_failed_or_interrupted_case_cannot_publish(self):
        for directory in (self.comparison, self.fault):
            with self.subTest(directory=directory):
                self.write(directory / "status.json", {"passed": False})
                self.assertNotEqual(self.invoke().returncode, 0)
                self.write(directory / "status.json", {"passed": True})
        (self.comparison / "status.json").unlink()
        self.assertNotEqual(self.invoke().returncode, 0)

    def test_missing_duplicate_or_foreign_trial(self):
        for mutate in (
            lambda rows: rows.pop(),
            lambda rows: rows.__setitem__(1, copy.deepcopy(rows[0])),
            lambda rows: rows[0].__setitem__("run", "foreign"),
            lambda rows: rows[0]["write"].__setitem__("count", 1),
        ):
            with self.subTest(mutate=mutate):
                result = copy.deepcopy(self.result)
                mutate(result["trials"])
                self.write(self.comparison / "result.json", result)
                self.assertNotEqual(self.invoke().returncode, 0)

    def test_missing_truncated_nul_and_duplicate_sequence(self):
        path = self.comparison / "repeat-1/fuse-seed.log"
        original = path.read_bytes()
        cases = (original.rstrip(b"\n"), original + b"\0invalid\n", original + b"fatal error\n",
                 original.replace(b'"sequence": 1', b'"sequence": 0'))
        for data in cases:
            path.write_bytes(data)
            self.assertNotEqual(self.invoke().returncode, 0)
        path.unlink()
        self.assertNotEqual(self.invoke().returncode, 0)

    def test_linked_or_escaped_inputs(self):
        path = self.root / self.args["after"]
        other = self.root / "other.json"
        path.rename(other)
        path.symlink_to(other)
        self.assertNotEqual(self.invoke().returncode, 0)
        args = dict(self.args, comparison="results/../results/native-http/comparison-test")
        self.assertNotEqual(self.invoke(args).returncode, 0)

    def test_counter_resets_refused_without_epoch_proof(self):
        path = self.root / self.args["after"]
        original = path.read_text()
        for old, new in (("usage_usec 3000000", "usage_usec 1"), ("rbytes=5", "rbytes=1")):
            path.write_text(original.replace(old, new))
            self.assertNotEqual(self.invoke().returncode, 0)

    def test_unavailable_native_counters_remain_unavailable(self):
        for name in ("before", "after"):
            path = self.root / self.args[name]
            data = json.loads(path.read_text())
            data["native_cgroups"]["volume0"] = {"counters": "", "measurement_error": "unavailable"}
            self.write(path, data)
        completed = self.invoke()
        self.assertEqual(completed.returncode, 0, completed.stderr)
        self.assertEqual(json.loads(completed.stdout)["native_cgroups"]["volume0"], {
            "memory_peak_bytes": None, "cache_apparent_bytes": None,
            "cpu_core_s_delta": None, "block_io_delta": None,
            "collector_error": "unavailable",
        })

    def test_timing_summary_types_counts_and_invalid_rates(self):
        request = {"mode": "summarize", "count": 2, "event": "ack",
                   "rows": [{"event": "ack", "duration_ms": 1}, {"event": "ack", "duration_ms": 3}]}
        completed = self.invoke(request, "--http-metrics")
        self.assertEqual(completed.returncode, 0, completed.stderr)
        result = json.loads(completed.stdout)
        self.assertEqual(result, self.stats)
        self.assertIs(type(result["p50_ms"]), int)
        for durations in ((0, 0), (-1, 2), (True, 2), (5e-324, 5e-324)):
            request["rows"] = [{"event": "ack", "duration_ms": n} for n in durations]
            self.assertNotEqual(self.invoke(request, "--http-metrics").returncode, 0)
        request["rows"] = []
        self.assertNotEqual(self.invoke(request, "--http-metrics").returncode, 0)

    def test_source_preflight_precedes_live_actions_and_atomic_output(self):
        compare = importlib.import_module("compare")
        with patch.object(report, "reporter_identity", side_effect=RuntimeError("stale")), patch.object(compare.http.lab, "audit") as audit:
            with self.assertRaisesRegex(RuntimeError, "stale"):
                compare.main()
            audit.assert_not_called()
        target = self.root / "report.json"
        report.publish(target, {"failed": True})
        with self.assertRaises(RuntimeError):
            report.publish(target, {"failed": False})
        self.assertEqual(json.loads(target.read_text()), {"failed": True})

    def test_actual_missing_and_stale_reporter_gate(self):
        missing = self.root / "missing-reporter"
        with patch.object(report, "BINARY", missing):
            with self.assertRaisesRegex(RuntimeError, "build-qualification-report"):
                native_report.summarize([], "ack", 1)
        fake = self.root / "stale-reporter"
        marker = self.root / "invoked-fold"
        fake.write_text(f'#!/bin/sh\nif [ "$1" = --source-sha256 ]; then echo stale; else touch "{marker}"; fi\n')
        fake.chmod(0o700)
        with patch.object(report, "BINARY", fake):
            with self.assertRaisesRegex(RuntimeError, "stale"):
                native_report.summarize([], "ack", 1)
        self.assertFalse(marker.exists())

    def test_all_retained_timed_cells(self):
        path = ROOT / ".build/native-http-report-baseline/timed.json"
        if not path.is_file():
            self.skipTest("Ignored original timed-log freeze unavailable")
        cells = json.loads(path.read_text())
        self.assertEqual(len(cells), 12)
        for cell in cells:
            expected = cell.pop("expected")
            completed = self.invoke(dict(cell, mode="summarize"), "--http-metrics")
            self.assertEqual(completed.returncode, 0, completed.stderr)
            actual = json.loads(completed.stdout)
            self.assertEqual(actual.keys(), expected.keys())
            for name, value in expected.items():
                if name == "operations_per_s":
                    self.assertAlmostEqual(actual[name] / value, 1.0, places=12)
                else:
                    self.assertEqual(actual[name], value)

    def test_retained_real_report_and_failed_large_trial(self):
        baseline = ROOT / ".build/native-http-report-baseline"
        if not (baseline / "arguments.json").is_file():
            self.skipTest("Ignored original Python freeze unavailable; synthetic guards still run")
        args = json.loads((baseline / "arguments.json").read_text())
        request = dict(zip(self.args, args))
        completed = subprocess.run([str(self.binary), "--native-http", str(ROOT)],
                                   input=json.dumps(request), text=True, capture_output=True, timeout=60)
        self.assertEqual(completed.returncode, 0, completed.stderr)
        actual = json.loads(completed.stdout)
        actual["provenance"].pop("native_curator")
        self.assertEqual(actual, json.loads((baseline / "expected.json").read_text()))
        request["comparison"] = "results/native-http/comparison-1795799549634842000"
        completed = subprocess.run([str(self.binary), "--native-http", str(ROOT)],
                                   input=json.dumps(request), text=True, capture_output=True, timeout=60)
        self.assertNotEqual(completed.returncode, 0)
        for name, sha in json.loads((baseline / "inputs.json").read_text()).items():
            self.assertEqual(sha, hashlib.sha256((ROOT / name).read_bytes()).hexdigest())
