"""Publication-input controls; no raw query records or benchmark execution."""
import json
from pathlib import Path
import statistics
import tempfile
import unittest
from unittest.mock import patch

import benchmark_report as publisher


def runs(root, trials=3, repeats=15, rows=2000000):
    result = []
    for threads in (1, 4):
        run = root / (str(threads) * 32)
        run.mkdir()
        result.append(run)
        setup = {"date_utc": "2026-11-01T00:00:00Z", "threads": threads,
                 "repeats": repeats, "trials": trials,
                 "fixture": {"rows": rows, "customers": 10000, "sha256": {"trades.csv": "a" * 64, "customers.csv": "b" * 64, "expected.json": "d" * 64}},
                 "docker_info": {k: "retained" for k in ("Architecture", "NCPU", "MemTotal", "KernelVersion", "ServerVersion", "OperatingSystem")},
                 "storage": {"native_compression_ratio": None}, "sources": {}, "source_sha256": {"driver.cpp": "b" * 64}}
        (run / "setup.json").write_text(json.dumps(setup))
        (run / "controller-resources.json").write_text('{"cpu_seconds":1.5}')
        summary = []
        index = 0
        for language in ("python", "cpp", "rust"):
            for engine in ("rayforce", "duckdb"):
                for trial in range(1, trials + 1):
                    case = {"language": language, "engine": engine, "trial": trial,
                            "cpus": threads, "memory_limit_bytes": 4 * 1024**3,
                            "image": "sha256:" + "c" * 64, "records": [{"raw": "synthetic"}],
                            "memory_swap_limit_bytes": 0, "owned_storage_samples": [],
                            "sampled_resources": {"available": True}}
                    (run / f"{index:03d}-result.json").write_text(json.dumps(case))
                    index += 1
                for query in ("totals", "filtered", "symbols", "customers", "join"):
                    values = [float(n) for n in range(1, trials + 1)]
                    summary.append({"language": language, "engine": engine, "query": query,
                                    "median_trial_p50_ms": statistics.median(values),
                                    "trials": [{"trial": n, "p50_ms": float(n)} for n in range(1, trials + 1)]})
        (run / "summary.json").write_text(json.dumps(summary))
    return result


class Publication(unittest.TestCase):
    def test_complete_fold_preserves_modern_case_fields_and_drops_only_records(self):
        with tempfile.TemporaryDirectory(dir=publisher.ROOT / ".build") as directory:
            value = publisher.fold(runs(Path(directory)))
            self.assertEqual(len(value["profiles"]), 2)
            profile = value["profiles"][0]
            self.assertEqual(len(profile["cases"]), 18)
            self.assertNotIn("records", profile["cases"][0])
            self.assertEqual(profile["cases"][0]["memory_swap_limit_bytes"], 0)
            self.assertEqual(profile["cases"][0]["owned_storage_samples"], [])
            self.assertEqual(profile["query_summary"][0]["iqr_trial_p50_ms"], 1.0)

    def test_nondefault_counts_do_not_inherit_historical_scope(self):
        with tempfile.TemporaryDirectory(dir=publisher.ROOT / ".build") as directory:
            value = publisher.fold(runs(Path(directory), trials=5, repeats=50, rows=1000000))
            self.assertNotIn("Three fresh", value["scope"])
            self.assertNotIn("two million", value["scope"])
            self.assertEqual(value["profiles"][0]["trials"], 5)

    def test_single_trial_diagnostics_are_not_published_as_an_iqr_comparison(self):
        with tempfile.TemporaryDirectory(dir=publisher.ROOT / ".build") as directory:
            with self.assertRaisesRegex(RuntimeError, "trial/repeat"):
                publisher.fold(runs(Path(directory), trials=1))

    def test_incomplete_changed_or_linked_inputs_fail_closed(self):
        for mutation in ("missing-case", "duplicate-trial", "missing-summary", "wrong-median",
                         "changed-fixture", "changed-image", "wrong-cpu", "wrong-memory", "missing-resources", "empty-fixture-hashes", "wrong-dimensions", "different-host", "linked-summary"):
            with self.subTest(mutation=mutation), tempfile.TemporaryDirectory(dir=publisher.ROOT / ".build") as directory:
                inputs = runs(Path(directory))
                first = inputs[0]
                if mutation == "missing-case": next(first.glob("*-result.json")).unlink()
                elif mutation == "duplicate-trial":
                    cases = sorted(first.glob("*-result.json")); cases[1].write_bytes(cases[0].read_bytes())
                elif mutation in ("missing-summary", "wrong-median"):
                    path = first / "summary.json"; value = json.loads(path.read_text())
                    if mutation == "missing-summary": value.pop()
                    else: value[0]["median_trial_p50_ms"] = 999.0
                    path.write_text(json.dumps(value))
                elif mutation in ("changed-fixture", "empty-fixture-hashes", "wrong-dimensions", "different-host"):
                    path = first / "setup.json"; value = json.loads(path.read_text())
                    if mutation == "changed-fixture": value["fixture"]["sha256"]["trades.csv"] = "e" * 64
                    elif mutation == "empty-fixture-hashes": value["fixture"]["sha256"] = {}
                    elif mutation == "wrong-dimensions": value["fixture"]["rows"] = 1000000
                    else: value["docker_info"]["KernelVersion"] = "different"
                    path.write_text(json.dumps(value))
                elif mutation == "linked-summary":
                    path = first / "summary.json"; path.rename(first / "summary-copy.json")
                    path.symlink_to(first / "summary-copy.json")
                else:
                    path = next(first.glob("*-result.json")); value = json.loads(path.read_text())
                    key, changed = {"changed-image": ("image", "different"), "wrong-cpu": ("cpus", 2), "wrong-memory": ("memory_limit_bytes", 2 * 1024**3), "missing-resources": ("sampled_resources", {"available": False})}[mutation]
                    value[key] = changed; path.write_text(json.dumps(value))
                with self.assertRaises(RuntimeError): publisher.fold(inputs)

    def test_outside_or_stale_inputs_do_not_publish(self):
        with self.assertRaisesRegex(RuntimeError, "escaped"):
            publisher.fold([Path("/private/tmp/not-owned-run"), Path("/private/tmp/not-owned-run2")])
        with patch.object(publisher, "identity", return_value=("0" * 64, "pinned")):
            with self.assertRaisesRegex(RuntimeError, "stale"):
                publisher.fold([])

    def test_publication_is_fresh_owned_and_does_not_touch_tracked_files(self):
        tracked = [publisher.ROOT / "reports/BENCHMARK_RESULTS.json", publisher.ROOT / "README.md"]
        before = [p.read_bytes() for p in tracked]
        with tempfile.TemporaryDirectory(dir=publisher.ROOT / ".build") as directory:
            inputs = runs(Path(directory))
            with tempfile.TemporaryDirectory(dir=publisher.ROOT / "results") as output:
                target = Path(output) / "report.json"
                publisher.publish(inputs, target)
                self.assertEqual(json.loads(target.read_text())["format_version"], 1)
                with self.assertRaises(FileExistsError): publisher.publish(inputs, target)
            with self.assertRaisesRegex(RuntimeError, "owned results"):
                publisher.publish(inputs, tracked[0])
        self.assertEqual(before, [p.read_bytes() for p in tracked])
