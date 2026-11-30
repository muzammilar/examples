"""Disposable qualification inputs and preservation controls; no live service."""

import hashlib
import importlib.util
import json
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest
from unittest.mock import patch

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT / "scripts"))
spec = importlib.util.spec_from_file_location(
    "qualification_publisher", ROOT / "scripts/report.py"
)
publisher = importlib.util.module_from_spec(spec)
spec.loader.exec_module(publisher)


class Qualification(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.binary = ROOT / ".build/qualification-report/seaweedfs-qualification-report"
        if not cls.binary.is_file():
            raise unittest.SkipTest("Build the native qualification report first")

    def write(self, path, value, text=False):
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(value if text else json.dumps(value))

    def setUp(self):
        self.temporary = tempfile.TemporaryDirectory()
        self.addCleanup(self.temporary.cleanup)
        self.root = Path(self.temporary.name).resolve()
        self.case = self.root / "results/case"
        self.resources = self.root / "results/resources.jsonl"
        self.native = self.root / "results/native.json"
        self.locks = self.root / "results/locks"
        self.sha = "a" * 64
        self.writer = [
            {"event": "source", "sha256": self.sha},
            {"event": "ack", "utc_ms": 10, "duration_ms": 5},
            {"event": "ambiguous"},
        ]
        self.reader = [
            {"event": "source", "sha256": self.sha},
            {"event": "verified", "run": "seed"},
            {"event": "read_cycle", "utc_ms": 20, "duration_ms": 3},
        ]
        for name, rows in (("writer", self.writer), ("reader", self.reader)):
            self.write(
                self.case / (name + ".log"),
                "".join(json.dumps(row) + "\n" for row in rows),
                True,
            )
        self.write(self.case / "result.json", {"acks": 1, "ambiguous_absent": 1})
        self.write(self.case / "killed.json", {"fault": "filer"})
        for name in ("holder.log", "contender.log"):
            self.write(self.locks / name, "original\n", True)
        self.write(self.locks / "result.json", {"run": "independent-lock-probe"})
        self.write(self.resources, "{}\n", True)
        self.storage = {
            "volumes": {"data": {"allocated_bytes": 100}},
            "native_cgroups": {"volume0": {"counters": "", "measurement_error": None}},
        }
        self.write(self.native, self.storage)
        self.fixture = {"id": "b" * 32, "runs": ["seed"], "files": 128}
        self.write(self.root / "results/retired-fixture-original.json", self.fixture)
        self.write(
            self.root / "results/native-versions.log", "original versions\n", True
        )
        for name in ("failed-1", "failed-2", "failed-3"):
            self.write(self.root / "results" / name / "status.json", {"passed": False})
        self.envelope = {
            "resources": {
                "sha256": publisher.digest(self.resources),
                "summary": {
                    "evidence": "results/resources.jsonl",
                    "environment": {"environment": {}},
                    "sampled_aggregate_memory_peak_bytes": 100,
                    "actors": [
                        {
                            "name": "/seaweedfs-filesystem-cluster-volume0",
                            "observed_s": 2,
                        }
                    ],
                    "limits": [],
                },
            },
            "native": {
                "sha256": publisher.digest(self.native),
                "cgroups": {
                    "volume0": publisher.native_cgroup(
                        self.storage["native_cgroups"]["volume0"]
                    )
                },
            },
        }

    def run_report(self, check=True):
        return subprocess.run(
            [
                str(self.binary),
                str(self.root),
                str(self.case),
                str(self.resources),
                str(self.native),
                str(self.locks),
            ],
            input=json.dumps(self.envelope),
            text=True,
            capture_output=True,
            timeout=15,
            check=check,
        )

    def test_complete_and_failed_trials_remain_exact(self):
        before = {p: p.read_bytes() for p in self.root.rglob("*") if p.is_file()}
        report = json.loads(self.run_report().stdout)
        self.assertEqual(report["writer"]["successes"], 1)
        self.assertEqual(report["writer"]["ambiguous"], 1)
        self.assertEqual(len(report["historical_failed_trials"]), 3)
        self.assertEqual(report["application_source_sha256"], self.sha)
        self.assertEqual(report["teardown"], {"completed": False})
        self.assertEqual(len(report["raw_evidence_sha256"]), 8)
        self.assertEqual(before, {p: p.read_bytes() for p in before})

    def test_nonunique_or_foreign_executed_identity_rejected(self):
        self.writer[0]["sha256"] = "c" * 64
        self.write(
            self.case / "writer.log",
            "".join(json.dumps(row) + "\n" for row in self.writer),
            True,
        )
        self.assertNotEqual(self.run_report(False).returncode, 0)
        self.writer[0]["sha256"] = self.sha
        self.write(
            self.case / "writer.log",
            "".join(json.dumps(row) + "\n" for row in self.writer),
            True,
        )
        self.write(self.root / "results/retired-fixture-duplicate.json", self.fixture)
        self.assertNotEqual(self.run_report(False).returncode, 0)

    def test_resource_or_cgroup_binding_is_required(self):
        self.envelope["resources"]["sha256"] = "changed"
        self.assertNotEqual(self.run_report(False).returncode, 0)
        self.envelope["resources"]["sha256"] = publisher.digest(self.resources)
        self.envelope["native"]["cgroups"] = {}
        self.assertNotEqual(self.run_report(False).returncode, 0)

    def test_foreign_teardown_or_linked_input_rejected(self):
        self.write(
            self.root / "results" / ("destroyed-" + self.fixture["id"] + ".json"),
            {"fixture": "foreign"},
        )
        self.assertNotEqual(self.run_report(False).returncode, 0)
        (self.root / "results" / ("destroyed-" + self.fixture["id"] + ".json")).unlink()
        original = self.case / "writer.log"
        original.rename(self.root / "outside.log")
        original.symlink_to(self.root / "outside.log")
        self.assertNotEqual(self.run_report(False).returncode, 0)

    def test_final_failed_observation_is_not_reclassified(self):
        failure = {"passed": False, "error": "preserved failure"}
        self.write(self.case / "result.json", failure)
        self.assertEqual(json.loads(self.run_report().stdout)["final_result"], failure)


class SharedAndPublication(unittest.TestCase):
    def test_shared_cgroup_api(self):
        row = {
            "counters": "METRIC:cpu.stat\nusage_usec 1000000\nMETRIC:io.stat\n8:0 rbytes=10 wbytes=20\n8:1 rbytes=30\nMETRIC:memory.peak\n100\nMETRIC:cache_bytes\n500 /cache\n",
            "measurement_error": None,
        }
        self.assertEqual(
            publisher.native_cgroup(row),
            {
                "lifetime_cpu_core_s": 1,
                "memory_peak_bytes": 100,
                "lifetime_block_io": {"rbytes": 40, "wbytes": 20},
                "cache_apparent_bytes": 500,
                "collector_error": None,
            },
        )

    def test_equal_or_conflicting_existing_report_is_preserved(self):
        with tempfile.TemporaryDirectory() as temporary:
            target = Path(temporary).resolve() / "report.json"
            target.write_text('{"old":true}\n')
            before = target.stat().st_mtime_ns
            publisher.publish(target, {"old": True})
            self.assertEqual(target.stat().st_mtime_ns, before)
            with self.assertRaisesRegex(RuntimeError, "Existing report differs"):
                publisher.publish(target, {"new": True})
            self.assertEqual(target.read_text(), '{"old":true}\n')

    def test_failed_write_does_not_occupy_final_path(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary).resolve()
            target = root / "report.json"
            with patch.object(
                publisher.os, "fsync", side_effect=[OSError("write failure"), None]
            ):
                with self.assertRaisesRegex(OSError, "write failure"):
                    publisher.publish(target, {"new": True})
            self.assertEqual(list(root.iterdir()), [])
            publisher.publish(target, {"new": True})
            self.assertEqual(json.loads(target.read_text()), {"new": True})


if __name__ == "__main__":
    unittest.main()
