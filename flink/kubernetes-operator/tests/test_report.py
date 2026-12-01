import json
from pathlib import Path
import tempfile
import unittest
from unittest.mock import patch

import report
from job_evidence import JobEvidence


def observation(elapsed, cpu, read, current=64, peak=128):
    return {
        "elapsed_s": elapsed,
        "pods": {
            "items": [
                {
                    "metadata": {"labels": {"component": "taskmanager"}},
                    "spec": {"nodeName": "worker"},
                    "status": {"containerStatuses": [{"imageID": "digest"}]},
                }
            ]
        },
        "cgroups": {
            "worker-pod": {
                "code": 0,
                "out": (
                    f"cpu.stat\nusage_usec {cpu}\nmemory.current\n{current}\n"
                    f"memory.peak\n{peak}\nio.stat\n"
                    f"8:0 rbytes={read} wbytes=0 rios=1 wios=0\n"
                    "8:1 rbytes=20 wbytes=0 rios=2 wios=0\n"
                ),
            },
        },
    }


class ResourceReportTests(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.evidence = JobEvidence()

    def check(self, rows):
        return self.evidence.check(
            "resources",
            name="history.jsonl",
            history="\n".join(json.dumps(row) for row in rows) + "\n",
        )

    def test_historical_cgroup_totals_and_memory_peaks(self):
        rows = [
            observation(1.0, 100, 40),
            observation(2.0, 500, 80, current=96, peak=144),
            observation(3.0, 200, 50),
            observation(4.0, 220, 55),
        ]
        rows[-1]["checkpoints"] = {"counts": {"completed": 7, "restored": 1}}
        result = self.check(rows)
        (actor,) = result["resources"]
        self.assertEqual(
            actor["observed_positive_deltas_lower_bound"],
            {"cpu_usec": 420, "rbytes": 45, "wbytes": 0, "rios": 0, "wios": 0},
        )
        self.assertEqual(actor["sampled_memory_current_peak_bytes"], 96)
        self.assertEqual(actor["native_cgroup_lifetime_memory_peak_bytes"], 144)
        self.assertEqual(actor["read_bytes_per_s_lower_bound"], 15.0)
        self.assertEqual(result["observed_taskmanager_workers"], ["worker"])
        self.assertEqual(result["container_image_ids"], ["digest"])
        self.assertEqual(
            result["last_observed_checkpoint_counts"], rows[-1]["checkpoints"]["counts"]
        )

    def test_rejects_reordered_samples_and_nul_frames(self):
        with self.assertRaisesRegex(ValueError, "time moved backward"):
            self.check([observation(5, 10, 1), observation(4, 20, 2)])
        with self.assertRaisesRegex(ValueError, "Raw NUL"):
            self.evidence.check(
                "resources",
                name="history.jsonl",
                history=json.dumps(observation(1, 10, 1)) + "\x00\n",
            )

    def test_tiny_positive_duration_does_not_publish_infinite_rates(self):
        with self.assertRaisesRegex(ValueError, "rate is not finite"):
            self.check([observation(0.0, 1, 1), observation(1e-320, 2, 2)])

    def test_report_is_published_in_build_without_rewriting_history(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory).resolve()
            (root / ".build").mkdir()
            (root / "reports").mkdir()
            historic = root / "reports/INITIAL_RESULTS.json"
            historic.write_text("historical")
            with patch.object(report, "ROOT", root):
                candidate = report.publish({"passed": True})
                self.assertEqual(json.loads(candidate.read_text()), {"passed": True})
                self.assertEqual(historic.read_text(), "historical")
                candidate.unlink()
                candidate.symlink_to(historic)
                with self.assertRaisesRegex(ValueError, "local report output"):
                    report.publish({"passed": False})
                self.assertEqual(historic.read_text(), "historical")


if __name__ == "__main__":
    unittest.main()
