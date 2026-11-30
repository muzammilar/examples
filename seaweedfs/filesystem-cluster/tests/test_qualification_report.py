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

    def fault(self, mode, *, check=True, **facts):
        return subprocess.run(
            [str(self.binary), "--fault-admission", str(self.root)],
            input=json.dumps({"mode": mode, **facts}),
            capture_output=True,
            text=True,
            timeout=15,
            check=check,
        )

    def test_filer_transition_requires_same_ids_and_two_restarts(self):
        roles = [
            f"{role}{slot}"
            for role, count in [("master", 3), ("etcd", 3), ("volume", 3), ("filer", 2)]
            for slot in range(count)
        ] + ["files-writer", "files-reader"]
        before = {
            role: {
                "id": str(index) * 64,
                "image": "sha256:" + "a" * 64,
                "pid": index,
                "status": "running",
                "started_at": "original",
                "restarts": 0,
                "exit_code": 0,
                "oom_killed": False,
            }
            for index, role in enumerate(roles, 1)
        }
        killed = {
            role: before[role] | {"pid": 0, "exit_code": 137, "status": "exited"}
            for role in ("filer0", "filer1")
        }
        self.fault("killed", before=before, observed=killed)
        for fields in ({"id": "foreign"}, {"oom_killed": True}):
            self.assertNotEqual(
                self.fault(
                    "killed",
                    before=before,
                    observed={
                        **killed,
                        "filer0": killed["filer0"] | fields,
                    },
                    check=False,
                ).returncode,
                0,
            )
        after = before | {
            role: before[role] | {"started_at": "restarted"} for role in killed
        }
        self.fault("recovered", before=before, observed=after)
        for invalid in (
            after | {"filer0": before["filer0"]},
            after | {"master0": before["master0"] | {"pid": 19}},
        ):
            self.assertNotEqual(
                self.fault(
                    "recovered", before=before, observed=invalid, check=False
                ).returncode,
                0,
            )
        incomplete = {role: before[role] for role in ("filer0", "filer1", "master0")}
        self.assertNotEqual(
            self.fault(
                "killed", before=incomplete, observed=killed, check=False
            ).returncode,
            0,
        )

    def test_exact_compose_ownership_is_required(self):
        labels = {
            "com.docker.compose.project": "seaweedfs-filesystem-cluster",
            "com.docker.compose.service": "filer0",
            "com.docker.compose.project.working_dir": str(self.root),
        }
        row = {
            "Id": self.sha,
            "Image": "sha256:" + self.sha,
            "Config": {"Labels": labels},
            "State": {
                "Pid": 1,
                "Status": "running",
                "StartedAt": "start",
                "ExitCode": 0,
                "OOMKilled": False,
            },
            "RestartCount": 0,
        }
        self.assertEqual(
            json.loads(self.fault("inspect", role="filer0", containers=[row]).stdout)[
                "id"
            ],
            self.sha,
        )
        for key in labels:
            original = labels[key]
            labels[key] = "foreign"
            self.assertNotEqual(
                self.fault(
                    "inspect", role="filer0", containers=[row], check=False
                ).returncode,
                0,
            )
            labels[key] = original

    def test_progress_requires_unique_writer_and_verified_reader(self):
        journal = self.case / "live.jsonl"
        reader = self.case / "live-reader.log"
        operation = {"run": "live", "sequence": 0, "bytes": 32, "sha256": self.sha}
        attempt = operation | {"event": "attempt"}
        ack = operation | {"event": "ack"}
        receipt = {"event": "verified", "acks": 3, "missing_ack": 0, "wrong": 0}
        cycle = {"event": "read_cycle", "utc_ms": 20}

        def write_rows(path, rows, tail=""):
            self.write(
                path, "".join(json.dumps(row) + "\n" for row in rows) + tail, True
            )

        def check_progress(protocol, expected, check=True):
            result = self.fault(
                "progress",
                journal=str(journal),
                reader=str(reader),
                run="live",
                seed="seed",
                protocol=protocol,
                check=check,
            )
            if check:
                self.assertEqual(json.loads(result.stdout), expected)
            else:
                self.assertNotEqual(result.returncode, 0)

        write_rows(journal, [attempt, ack], '{"event":"ack"')
        write_rows(reader, [receipt | {"run": "seed"}, cycle])
        expected = {"acks": 1, "cycles": 1, "verified": 1}
        check_progress("fuse", expected)
        write_rows(reader, [receipt, cycle | {"run": "seed"}])
        check_progress("http", expected)
        write_rows(reader, [receipt, cycle | {"run": "foreign"}])
        check_progress("http", None, False)
        write_rows(reader, [cycle | {"run": "seed"}])
        check_progress("http", None, False)
        write_rows(reader, [receipt, cycle | {"run": "seed"}])
        for invalid in ([ack], [attempt, ack, ack], [attempt, ack | {"bytes": 11}]):
            write_rows(journal, invalid)
            check_progress("http", None, False)

    def test_lock_denial_needs_a_complete_bounded_receipt(self):
        path = self.locks / "contender.log"
        arguments = {"path": str(path)}
        self.write(path, '{"event":"lock_denied","flock_ms":1}', True)
        self.assertNotEqual(
            self.fault("lock-denied", check=False, **arguments).returncode, 0
        )
        for duration in (-1, 5001):
            self.write(
                path,
                json.dumps({"event": "lock_denied", "flock_ms": duration}) + "\n",
                True,
            )
            self.assertNotEqual(
                self.fault("lock-denied", check=False, **arguments).returncode, 0
            )
        self.write(path, '{"event":"lock_denied","flock_ms":1}\n', True)
        self.assertEqual(
            json.loads(self.fault("lock-denied", **arguments).stdout)["flock_ms"], 1
        )
        for invalid in (
            '{"event":"lock_denied","flock_ms":1}\0trailing\n',
            '{"event":"lock_denied","flock_ms":9999,"flock_ms":1}\n',
        ):
            self.write(path, invalid, True)
            self.assertNotEqual(
                self.fault("lock-denied", check=False, **arguments).returncode, 0
            )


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
