"""Native publisher controls. Full run receipts below are explicitly synthetic."""

from copy import deepcopy
import hashlib
import json
from pathlib import Path
import shutil
import subprocess
import tempfile
import unittest

PROJECT = Path(__file__).resolve().parents[1]
BINARY = PROJECT / ".build/ingestion-report/ingestion-report"
BENCHMARK, CORRECTNESS = "a" * 32, "b" * 32


def setup(trials, rows):
    return {
        "fixture": {"rows": 20, "customers": 10, "sha256": {
            "trades.csv": "a" * 64, "customers.csv": "b" * 64,
            "expected.json": "c" * 64,
        }},
        "mutation_rows": rows, "threads": 1, "trials": trials,
        "batches": [2], "methods": ["native"], "languages": ["cpp"],
        "expected_export": {"sha256": "f" * 64, "bytes": (20 + rows) * 10,
                            "rows": 20 + rows},
        "date_utc": "2026-11-30T00:00:00Z",
        "docker_info": {
            "Architecture": "synthetic", "NCPU": 4, "MemTotal": 8 * 2**30,
            "KernelVersion": "test", "ServerVersion": "test",
            "OperatingSystem": "synthetic fixture; no runtime proof",
        },
        "contract": {"scope": "synthetic publisher control"},
    }


def cases(configuration):
    result = []
    for trial in range(1, configuration["trials"] + 1):
        for engine in ("rayforce", "duckdb"):
            result.append({
                "case": f"{len(result) + 1:032x}", "language": "cpp",
                "engine": engine, "method": "native", "batch_size": 2,
                "trial": trial,
                "writes": {
                    "acknowledged_rows": configuration["mutation_rows"],
                    "rows_per_second": 100.0 + trial + (10 if engine == "duckdb" else 0),
                    "request_p50_ms": float(trial), "request_p99_ms": trial + 1.0,
                    "window_cpu_seconds": trial * 0.05,
                },
                "native": {
                    "language": "cpp", "engine": engine, "trial": trial,
                    "image": "sha256:" + "d" * 64, "cpus": 1.0,
                    "memory_limit_bytes": 4 * 2**30,
                    "cgroup_cpu_seconds": 1.0 + trial / 10,
                    "process_peak_rss_kib": 1024,
                    "sampled_resources": {
                        "available": True,
                        "sampled_mean_charged_memory_bytes": 2 * 2**20,
                    },
                    "cgroup_peak_memory_bytes": 3 * 2**20,
                    "cpu_utilization_percent_one_core_100": 50.0,
                },
                "snapshot": {
                    "sha256": configuration["expected_export"]["sha256"],
                    "bytes": configuration["expected_export"]["bytes"],
                    "verified_rows": configuration["expected_export"]["rows"],
                },
                "phases": {
                    "load": {"wall_seconds": trial * 0.01},
                    "export": {"wall_seconds": trial * 0.02, "operations": 1},
                    "probe": {"operations": 3},
                    "reject-append": {"operations": 4},
                },
            })
    return result


class ReportJSON(unittest.TestCase):
    def setUp(self):
        temporary = tempfile.TemporaryDirectory()
        self.addCleanup(temporary.cleanup)
        self.owner = Path(temporary.name).resolve()
        source = self.owner / "projects/ingestion/ingestion-report"
        source.mkdir(parents=True)
        for name in ("CMakeLists.txt", "main.cpp", "report.cpp", "report.hpp"):
            shutil.copyfile(PROJECT / "ingestion-report" / name, source / name)
        self.measured, self.checked = setup(3, 10), setup(1, 4)
        self.save(BENCHMARK, self.measured, cases(self.measured))
        self.save(CORRECTNESS, self.checked, cases(self.checked))

    def save(self, identity, configuration, rows, passed=True):
        root = self.owner / "results/ingestion" / identity
        root.mkdir(parents=True, exist_ok=True)
        (root / "setup.json").write_text(json.dumps(configuration))
        (root / "result.json").write_text(json.dumps({
            "passed": passed, "cases": rows,
            "controller": {"wall_seconds": 1.0, "scope": "synthetic"},
        }))
        return root

    def run_report(self):
        return subprocess.run(
            [BINARY, self.owner, BENCHMARK, CORRECTNESS],
            capture_output=True, text=True, timeout=10,
        )

    def test_complete_json_and_summary_values(self):
        output = self.run_report()
        self.assertEqual(output.returncode, 0, output.stderr)
        value = json.loads(output.stdout)
        self.assertEqual(value["correctness"], dict(
            run_id=CORRECTNESS, passed_cells=2, new_rows=8,
            full_snapshot_rows=48, native_argument_rejections=8,
        ))
        summary = value["summaries"][0]
        self.assertEqual(summary["median_rows_per_second"], 102.0)
        self.assertEqual(summary["iqr_rows_per_second"], 1.0)
        self.assertEqual(summary["median_process_peak_rss_mib"], 1.0)
        self.assertEqual(summary["median_import_ms"], 20.0)
        self.assertEqual(summary["median_request_p99_ms"], 3.0)
        self.assertEqual(value["cases"], cases(self.measured))

    def test_missing_duplicate_and_incorrect_matrix_members_fail(self):
        original = cases(self.measured)
        for rows in (original[:-1], original[:-1] + original[:1]):
            self.save(BENCHMARK, self.measured, rows)
            self.assertNotEqual(self.run_report().returncode, 0)
        wrong = deepcopy(original)
        wrong[0]["trial"] = 1.0
        self.save(BENCHMARK, self.measured, wrong)
        self.assertNotEqual(self.run_report().returncode, 0)

    def test_failed_correctness_and_failed_negative_control_are_preserved(self):
        self.save(CORRECTNESS, self.checked, cases(self.checked), passed=False)
        self.assertNotEqual(self.run_report().returncode, 0)
        root = self.save(CORRECTNESS, self.checked, cases(self.checked))
        failed = root / ("c" * 32)
        failed.mkdir()
        (failed / "failure.json").write_text('{"passed":false}')
        self.assertNotEqual(self.run_report().returncode, 0)
        self.assertEqual((failed / "failure.json").read_text(), '{"passed":false}')

    def test_budget_oracle_and_measurement_contradictions_fail(self):
        original = cases(self.measured)
        changes = [
            ("native", "cpus", 2.0), ("native", "memory_limit_bytes", 1),
            ("native", "image", "sha256:" + "e" * 64),
            ("snapshot", "verified_rows", 1), ("snapshot", "bytes", 1),
            ("writes", "acknowledged_rows", 1),
            ("writes", "rows_per_second", -1),
        ]
        for parent, key, replacement in changes:
            with self.subTest(key=key):
                wrong = deepcopy(original)
                wrong[0][parent][key] = replacement
                self.save(BENCHMARK, self.measured, wrong)
                self.assertNotEqual(self.run_report().returncode, 0)
        self.save(BENCHMARK, self.measured, original)
        wrong = deepcopy(self.checked)
        wrong["fixture"]["sha256"]["trades.csv"] = "e" * 64
        self.save(CORRECTNESS, wrong, cases(wrong))
        self.assertNotEqual(self.run_report().returncode, 0)

    def test_linked_input_and_stale_source_fail_before_json_output(self):
        source = self.owner / "projects/ingestion/ingestion-report/report.hpp"
        original = source.read_bytes()
        source.write_bytes(original + b"\n")
        self.assertNotEqual(self.run_report().returncode, 0)
        source.write_bytes(original)
        path = self.owner / "results/ingestion" / BENCHMARK / "setup.json"
        saved = path.read_bytes()
        path.unlink()
        outside = self.owner / "outside.json"
        outside.write_bytes(saved)
        path.symlink_to(outside)
        output = self.run_report()
        self.assertNotEqual(output.returncode, 0)
        self.assertEqual(output.stdout, "")

    def test_archived_summaries_replay_without_claiming_raw_correctness(self):
        for filename in ("INGESTION_RESULTS.json", "COLUMNAR_RESULTS.json"):
            path = PROJECT / "reports" / filename
            before = hashlib.sha256(path.read_bytes()).hexdigest()
            archived = json.loads(path.read_text())
            output = subprocess.run(
                [BINARY, "--summarize", PROJECT.parents[1]],
                input=json.dumps({"setup": archived["setup"], "cases": archived["cases"]}),
                capture_output=True, text=True, timeout=10,
            )
            self.assertEqual(output.returncode, 0, output.stderr)
            self.assertEqual(json.loads(output.stdout), archived["summaries"])
            self.assertEqual(hashlib.sha256(path.read_bytes()).hexdigest(), before)

    def test_correctness_cannot_omit_a_measured_language(self):
        configuration = deepcopy(self.checked)
        configuration["languages"] = ["python"]
        rows = cases(configuration)
        for row in rows:
            row["language"] = row["native"]["language"] = "python"
        self.save(CORRECTNESS, configuration, rows)
        output = self.run_report()
        self.assertNotEqual(output.returncode, 0)
        self.assertIn("does not cover", output.stderr)

    def test_output_failure_is_nonzero(self):
        path = self.owner / "readonly"
        path.write_bytes(b"preserve")
        with path.open("rb") as output:
            result = subprocess.run(
                [BINARY, self.owner, BENCHMARK, CORRECTNESS],
                stdout=output, stderr=subprocess.PIPE, timeout=10,
            )
        self.assertNotEqual(result.returncode, 0)
        self.assertEqual(path.read_bytes(), b"preserve")

    def test_equal_cpu_quota_is_independent_of_engine_threads(self):
        for quota in (2.0, 1.5):
            with self.subTest(quota=quota):
                measured, checked = cases(self.measured), cases(self.checked)
                for row in measured + checked:
                    row["native"]["cpus"] = quota
                self.save(BENCHMARK, self.measured, measured)
                self.save(CORRECTNESS, self.checked, checked)
                self.assertEqual(self.run_report().returncode, 0)
                for row in checked:
                    row["native"]["cpus"] = quota + 1
                self.save(CORRECTNESS, self.checked, checked)
                self.assertNotEqual(self.run_report().returncode, 0)

        for quota in (0.5, 4.1):
            with self.subTest(unsupported_quota=quota):
                measured, checked = cases(self.measured), cases(self.checked)
                for row in measured + checked:
                    row["native"]["cpus"] = quota
                self.save(BENCHMARK, self.measured, measured)
                self.save(CORRECTNESS, self.checked, checked)
                self.assertNotEqual(self.run_report().returncode, 0)

    def test_mandatory_negative_controls_probes_and_export_cannot_disappear(self):
        for phase in ("reject-append", "probe", "export"):
            for remove in (False, True):
                with self.subTest(phase=phase, remove=remove):
                    rows = cases(self.checked)
                    if remove:
                        del rows[0]["phases"][phase]
                    else:
                        rows[0]["phases"][phase]["operations"] = 0
                    self.save(CORRECTNESS, self.checked, rows)
                    self.assertNotEqual(self.run_report().returncode, 0)

    def test_columnar_uses_its_own_required_rejection_phase(self):
        for identity, original in ((BENCHMARK, self.measured), (CORRECTNESS, self.checked)):
            configuration = deepcopy(original)
            configuration["methods"] = ["columnar"]
            rows = cases(configuration)
            for row in rows:
                row["method"] = "columnar"
                row["phases"]["reject-columnar"] = row["phases"].pop("reject-append")
            self.save(identity, configuration, rows)
        self.assertEqual(self.run_report().returncode, 0)
        rows[0]["phases"]["reject-append"] = rows[0]["phases"].pop("reject-columnar")
        self.save(CORRECTNESS, configuration, rows)
        self.assertNotEqual(self.run_report().returncode, 0)
