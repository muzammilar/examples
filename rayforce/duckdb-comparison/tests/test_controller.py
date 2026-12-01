"""Failure evidence must survive timeout, and unknown Docker state is not fencing."""

import json
from pathlib import Path
import subprocess
import tempfile
import unittest
from unittest.mock import patch

import experiment
import benchmark_report


class NativeCaseLog(unittest.TestCase):
    log = (
        "__START_UPTIME__=10.0\n"
        "warm\ttotals\t1200\t1000\t256\n"
        "__END_UPTIME__=10.5\n"
        "__EXIT__=0\n"
        "usage_usec 10000\n"
        "__MEMORY_PEAK__\n4096\n"
        "__MEMORY_EVENTS__\noom 0\n"
        "__IO_STAT__\n8:0 rbytes=4 wbytes=8 rios=1 wios=1\n"
        "__END_METRICS__\n"
    )

    def test_records_metrics_and_raw_sections_are_exact(self):
        self.assertEqual(
            benchmark_report.case_log(self.log, 1),
            {
                "records": [
                    {
                        "phase": "warm",
                        "query": "totals",
                        "elapsed_ns": 1200,
                        "cpu_ns": 1000,
                        "peak_rss_kib": 256,
                    }
                ],
                "workload_window_seconds": 0.5,
                "cgroup_cpu_seconds": 0.01,
                "cgroup_peak_memory_bytes": 4096,
                "process_peak_rss_kib": 256,
                "memory_events": "oom 0\n",
                "io_text": "8:0 rbytes=4 wbytes=8 rios=1 wios=1\n",
            },
        )

    def test_duplicate_clock_counter_failed_exit_and_truncation_refuse(self):
        for original, change in (
            ("usage_usec 10000\n", "usage_usec 10000\nusage_usec 4\n"),
            ("__END_UPTIME__=10.5", "__END_UPTIME__=9.5"),
            ("__EXIT__=0", "__EXIT__=137"),
            ("\t1200\t", "\t-12\t"),
            ("__END_METRICS__\n", ""),
        ):
            with self.subTest(change=change), self.assertRaises(RuntimeError):
                benchmark_report.case_log(self.log.replace(original, change), 1)

    def test_case_requires_the_declared_operation_count(self):
        with self.assertRaisesRegex(RuntimeError, "incomplete operation evidence"):
            benchmark_report.case_log(self.log, 2)


class ResourceAccounting(unittest.TestCase):
    def test_sample_summary_keeps_memory_mean_peak_and_cpu_separate(self):
        samples = [
            {"time": 1, "cpu_ns": 1000000000, "charged_memory_bytes": 100},
            {"time": 1.5, "cpu_ns": 1200000000, "charged_memory_bytes": 200},
        ]
        report = experiment.resource_summary(samples)
        self.assertEqual(report["sampled_mean_charged_memory_bytes"], 150)
        self.assertEqual(report["sampled_max_charged_memory_bytes"], 200)
        self.assertEqual(report["sampled_peak_cpu_percent_one_core_100"], 40)
        samples[1]["cpu_ns"] = 1
        with self.assertRaises(ValueError):
            experiment.resource_summary(samples)

    def test_cpu_window_uses_actual_container_lifetime_not_polling_delay(self):
        state = {
            "Running": False,
            "StartedAt": "2026-11-21T12:00:00.100000000Z",
            "FinishedAt": "2026-11-21T12:00:01.600000000Z",
        }
        self.assertEqual(experiment.container_seconds({"State": state}), 1.5)
        state["Running"] = True
        with self.assertRaises(ValueError):
            experiment.container_seconds({"State": state})

    def test_sums_device_bytes_and_operations_with_rates(self):
        report = experiment.io_counters(
            "8:16 rbytes=1024 wbytes=2048 rios=4 wios=8 dbytes=0 dios=0\n"
            "8:0 wios=2 rios=1 wbytes=512 rbytes=256\n",
            2,
        )
        self.assertEqual(
            report["totals"], {"rbytes": 1280, "wbytes": 2560, "rios": 5, "wios": 10}
        )
        self.assertEqual(report["per_second"]["rios"], 2.5)
        self.assertEqual(len(report["devices"]), 2)

    def test_unavailable_accounting_is_distinct_from_empty_counter_file(self):
        self.assertFalse(experiment.io_counters("unavailable\n", 1)["available"])
        empty = experiment.io_counters("", 1)
        self.assertTrue(empty["available"])
        self.assertEqual(empty["totals"]["rbytes"], 0)

    def test_kernel_can_print_a_zero_device_without_counter_fields(self):
        report = experiment.io_counters("8:0 \n", 1)
        self.assertEqual(
            report["devices"]["8:0"], {"rbytes": 0, "wbytes": 0, "rios": 0, "wios": 0}
        )

    def test_rejects_incomplete_negative_or_duplicate_device_counters(self):
        for text in (
            "8:0 rbytes=1",
            "8:0 rbytes=-1 wbytes=0 rios=0 wios=0",
            "8:0 rbytes=0 wbytes=0 rios=0 wios=0\n8:0 rbytes=1 wbytes=0 rios=0 wios=0",
        ):
            with self.subTest(text=text), self.assertRaises(ValueError):
                experiment.io_counters(text, 1)

    def test_rates_require_positive_window(self):
        with self.assertRaises(ValueError):
            experiment.io_counters("", 0)


class FailureEvidence(unittest.TestCase):
    def test_image_inventory_errors_never_mean_successful_cleanup(self):
        with patch.object(
            experiment,
            "capture",
            side_effect=subprocess.TimeoutExpired("docker image ls", 30),
        ):
            with self.assertRaises(subprocess.TimeoutExpired):
                experiment.workload_image_exists()

    def run_failure(self, known):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            run = root / "runs" / "failure-evidence"
            run.mkdir(parents=True)
            plans = root / "plans"
            plans.mkdir()
            (plans / "rayforce-failure-evidence.tsv").write_text("retained plan")
            state = {
                "Id": "owned-container",
                "Config": {
                    "Labels": {
                        "com.docker.compose.project": experiment.PROJECT,
                        "com.docker.compose.project.working_dir": str(experiment.ROOT),
                    }
                },
                "State": {"Running": True},
            }
            error = subprocess.TimeoutExpired(
                "Docker resources" if known else "docker inspect", 30
            )
            captures = ([json.dumps([state])] if known else [error]) + [
                "partial native output\n"
            ]
            with (
                patch.object(experiment, "RESULTS", root),
                patch.object(experiment, "command") as command,
                patch.object(experiment, "capture", side_effect=captures),
                patch.object(experiment, "docker_socket", return_value="owned-socket"),
                patch.object(experiment, "resource_sample", side_effect=error),
            ):
                with self.assertRaises(subprocess.TimeoutExpired):
                    experiment.run_case("cpp", "rayforce", 1, run, 2, 1)
            failure = json.loads(next(run.glob("*-failure.json")).read_text())
            self.assertIn("timed out", failure["error"])
            self.assertEqual(
                next(run.glob("*.log")).read_text(), "partial native output\n"
            )
            self.assertEqual(failure["last_inspection"], state if known else None)
            removals = [
                call.args[0]
                for call in command.call_args_list
                if call.args[0][:2] == ["docker", "rm"]
            ]
            self.assertEqual(len(removals), 1 if known else 0)
            self.assertEqual(list(run.glob("*-result.json")), [])

    def test_stats_timeout_retains_partial_evidence(self):
        self.run_failure(known=True)

    def test_unknown_runtime_state_never_counts_as_fenced(self):
        self.run_failure(known=False)


if __name__ == "__main__":
    unittest.main()
