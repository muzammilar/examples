"""Historical evidence must survive repeated fresh lab lifecycles."""

import contextlib
import importlib.util
import io
import json
from pathlib import Path
import tempfile
import unittest
from unittest.mock import patch

SCRIPT = Path(__file__).resolve().parents[1] / "scripts/curate.py"
SPEC = importlib.util.spec_from_file_location("slatedb_kubernetes_curate", SCRIPT)
curate = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(curate)


def write_json(path, value):
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(json.dumps(value) + "\n")


class HistoricalCaseLookup(unittest.TestCase):
    def test_two_archived_lifecycles_and_active_cases_preserve_all_evidence(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            results = root / "results"
            write_json(root / "config/backend-contract.json", {})
            (root / "reports").mkdir()
            for generation in (1, 2):
                archive = results / "retired" / str(generation) / "cases"
                run = f"run-{generation}"
                case = archive / run
                write_json(case / "fixture.json", {"run": run})
                write_json(case / "case-status.json", {"passed": True})
                for name, cpu in (
                    ("cgroup-writer-a.json", 1),
                    ("cgroup-writer-a-100.json", 2),
                    ("cgroup-verify-200.json", 3),
                    ("cgroup-verify-300.json", 4),
                ):
                    write_json(case / name, {"cpu.stat": f"usage_usec {cpu}\n"})
                write_json(
                    case / "done-a.json",
                    {"acknowledged_keys": 1000, "duration_s": generation},
                )
                snapshot = {
                    "at_ns": generation * 1_000_000_000,
                    "cpu.stat": "usage_usec 1\n",
                    "io.stat": "254:0 rbytes=0 wbytes=1024 rios=0 wios=1\n",
                    "allocated_kib": "1 /data\n",
                }
                write_json(
                    results / f"trial-{run}.json",
                    {
                        "run": run,
                        "kind": "healthy",
                        "rows": 1000,
                        "batch": 128,
                        "backend_args": ["-volume.max=48"],
                        "before": snapshot,
                        "after": snapshot
                        | {"at_ns": snapshot["at_ns"] + 1_000_000_000},
                    },
                )
                (results / f"resources-{run}.jsonl").write_text(
                    json.dumps({"pods": []}) + "\n"
                )
                failed = archive / f"failed-{generation}"
                write_json(failed / "fixture.json", {"run": failed.name})
                write_json(failed / "case-status.json", {"passed": False})

            # A newly created cases directory must not hide historical data.
            active = results / "cases" / "run-active"
            write_json(active / "fixture.json", {"run": active.name})
            write_json(active / "case-status.json", {"passed": False})
            with patch.object(curate, "ROOT", root), patch.object(
                curate, "RESULTS", results
            ), contextlib.redirect_stdout(io.StringIO()):
                curate.main()

            report = json.loads((root / "reports/QUALIFICATION.json").read_text())
            self.assertEqual({t["run"] for t in report["trials"]}, {"run-1", "run-2"})
            self.assertEqual(
                {f["run"] for f in report["failed_cases"]},
                {"failed-1", "failed-2", "run-active"},
            )
            self.assertEqual(len(report["matrix"]), 2)
            self.assertEqual({cell["repeats"] for cell in report["matrix"]}, {1})
            self.assertEqual(
                {cell["source_identity"] for cell in report["matrix"]},
                {"historical-unavailable"},
            )
            self.assertEqual(
                {cell["historical_lifecycle"] for cell in report["matrix"]},
                {"retired/1", "retired/2"},
            )
            for trial in report["trials"]:
                captures = trial["application_cgroup_captures"]
                self.assertEqual(
                    set(captures),
                    {
                        "cgroup-writer-a.json",
                        "cgroup-writer-a-100.json",
                        "cgroup-verify-200.json",
                        "cgroup-verify-300.json",
                    },
                )
                self.assertEqual(
                    captures["cgroup-verify-200.json"]["cpu.stat"], "usage_usec 3\n"
                )
                self.assertEqual(
                    captures["cgroup-verify-300.json"]["cpu.stat"], "usage_usec 4\n"
                )
                self.assertEqual(trial["native-writer-a"]["cpu.stat"], "usage_usec 1\n")

    def test_duplicate_run_ids_are_rejected_instead_of_shadowed(self):
        with tempfile.TemporaryDirectory() as directory:
            results = Path(directory)
            for location in ("cases", "retired/1/cases"):
                write_json(results / location / "run-1/fixture.json", {})
            with self.assertRaisesRegex(ValueError, "Duplicate run ID run-1"):
                curate.case_directories(results)

    def test_duplicate_resolved_case_paths_are_rejected(self):
        with tempfile.TemporaryDirectory() as directory:
            results = Path(directory)
            original = results / "retired/1/cases/run-1"
            write_json(original / "fixture.json", {})
            (results / "cases").mkdir()
            (results / "cases/alias").symlink_to(original, target_is_directory=True)
            with self.assertRaisesRegex(ValueError, "Case path indexed more than once"):
                curate.case_directories(results)


class CounterEpochs(unittest.TestCase):
    def snapshot(self, at_ns, container_id="containerd://original", restart_count=0):
        epoch = {
            "pod_uid": "same-pod",
            "container_id": container_id,
            "started_at": "2026-11-29T00:00:00Z",
            "restart_count": restart_count,
        }
        return {
            "at_ns": at_ns,
            "counter_epoch": epoch,
            "counter_epoch_after_capture": epoch.copy(),
            "cpu.stat": "usage_usec 100\n",
            "io.stat": "254:0 rbytes=0 wbytes=1024 rios=0 wios=1\n",
        }

    def test_same_pod_container_restart_cannot_produce_positive_false_deltas(self):
        before = self.snapshot(1_000_000_000)
        after = self.snapshot(2_000_000_000, "containerd://successor", 1)
        after["cpu.stat"] = "usage_usec 500\n"
        after["io.stat"] = "254:0 rbytes=0 wbytes=8192 rios=0 wios=8\n"
        result = curate.backend_deltas(before, after)
        self.assertFalse(result["counter_epoch_verified"])
        self.assertIn("unavailable", result)
        self.assertNotIn("io_per_s", result)
        self.assertEqual(result["raw_counters"]["after"]["cpu.stat"], after["cpu.stat"])

    def test_historical_missing_identity_is_not_manufactured(self):
        before = self.snapshot(1_000_000_000)
        after = self.snapshot(2_000_000_000)
        del before["counter_epoch"]
        del after["counter_epoch"]
        result = curate.backend_deltas(before, after)
        self.assertFalse(result["counter_epoch_verified"])
        self.assertIn("historical", result["unavailable"])
        self.assertNotIn("counters", result)

    def test_same_verified_epoch_allows_real_differences(self):
        before = self.snapshot(1_000_000_000)
        after = self.snapshot(3_000_000_000)
        after["cpu.stat"] = "usage_usec 500\n"
        after["io.stat"] = "254:0 rbytes=0 wbytes=8192 rios=0 wios=8\n"
        result = curate.backend_deltas(before, after)
        self.assertTrue(result["counter_epoch_verified"])
        self.assertEqual(result["counters"]["cpu.stat"]["usage_usec"], 400)
        self.assertEqual(result["io_per_s"]["254:0"]["wbytes"], 3584)

    def test_restart_inside_one_snapshot_is_rejected(self):
        before = self.snapshot(1_000_000_000)
        after = self.snapshot(2_000_000_000)
        after["counter_epoch_after_capture"]["restart_count"] = 1
        self.assertIn("unavailable", curate.backend_deltas(before, after))

    def test_stacked_devices_remain_separate_without_double_counting(self):
        before = self.snapshot(1_000_000_000)
        after = self.snapshot(3_000_000_000)
        before["io.stat"] += "8:0 rbytes=0 wbytes=1024 rios=0 wios=1\n"
        after["io.stat"] = (
            "254:0 rbytes=0 wbytes=8192 rios=0 wios=8\n8:0 rbytes=0 wbytes=8192 rios=0 wios=8\n"
        )
        result = curate.backend_deltas(before, after)
        self.assertEqual(set(result["counters"]["io.stat"]), {"254:0", "8:0"})
        self.assertEqual(result["io_per_s"]["254:0"]["wbytes"], 3584)
        self.assertEqual(result["io_per_s"]["8:0"]["wbytes"], 3584)
        self.assertNotIn("wbytes", result["io_per_s"])

    def test_changed_device_or_counter_sets_are_unavailable_not_default_zero(self):
        for metric, changed in [
            ("cpu.stat", "usage_usec 500\nnew_counter 100\n"),
            ("cpu.stat", "other_counter 500\n"),
            ("io.stat", "8:0 rbytes=0 wbytes=1024 rios=0 wios=1\n"),
            ("io.stat", "254:0 rbytes=0 wbytes=1024 rios=0\n"),
            ("io.stat", "254:0 rbytes=0 wbytes=1024 rios=0 wios=1 extra=100\n"),
        ]:
            with self.subTest(metric=metric, changed=changed):
                before = self.snapshot(1_000_000_000)
                after = self.snapshot(2_000_000_000)
                after[metric] = changed
                result = curate.backend_deltas(before, after)
                self.assertIn("unavailable", result["counters"][metric])
                if metric == "io.stat":
                    self.assertNotIn("io_per_s", result)

    def test_empty_or_missing_io_is_unavailable_not_zero(self):
        for empty in ("", " \n", None):
            with self.subTest(empty=empty):
                before = self.snapshot(1_000_000_000)
                after = self.snapshot(2_000_000_000)
                if empty is None:
                    del after["io.stat"]
                else:
                    after["io.stat"] = empty
                result = curate.backend_deltas(before, after)
                self.assertIn("unavailable", result["counters"]["io.stat"])
                self.assertNotIn("io_per_s", result)


class SourceMatrixIdentity(unittest.TestCase):
    def trial(self, run, source, lifecycle="active"):
        return {
            "run": run,
            "kind": "healthy",
            "rows": 1000,
            "batch": 128,
            "backend_args": ["-volume.max=48"],
            "correctness": {"passed": True},
            "writer-a": {"acknowledged_keys": 1000, "duration_s": 2},
            "workload_source_manifest_sha256": source,
            "evidence_lifecycle": lifecycle,
        }

    def test_source_revisions_are_not_pooled_or_backfilled(self):
        trials = [
            self.trial("a1", "a" * 64),
            self.trial("a2", "a" * 64),
            self.trial("b1", "b" * 64),
            self.trial("old1", None, "retired/1"),
            self.trial("old2", None, "retired/2"),
        ]
        matrix = curate.benchmark_matrix(trials)
        self.assertEqual(len(matrix), 4)
        by_source = {
            cell["workload_source_manifest_sha256"]: cell
            for cell in matrix
            if cell["workload_source_manifest_sha256"] is not None
        }
        self.assertEqual(by_source["a" * 64]["runs"], ["a1", "a2"])
        self.assertEqual(by_source["a" * 64]["repeats"], 2)
        self.assertEqual(by_source["b" * 64]["repeats"], 1)
        self.assertEqual(
            {
                cell["historical_lifecycle"]
                for cell in matrix
                if cell["source_identity"] == "historical-unavailable"
            },
            {"retired/1", "retired/2"},
        )


if __name__ == "__main__":
    unittest.main()
