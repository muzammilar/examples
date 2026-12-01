from contextlib import chdir
from datetime import datetime, timedelta, timezone
import json
import os
from pathlib import Path
import runpy
import shutil
import subprocess
import sys
import tempfile
import unittest
from unittest.mock import patch

from live_observer import LiveObserver
import production_observations as observations
import recovery_evidence


ROOT = Path(__file__).resolve().parents[1]
FAULT = ROOT / "scripts/fault.py"


class PhaseReporter(unittest.TestCase):
    def setUp(self):
        directory = tempfile.TemporaryDirectory()
        self.addCleanup(directory.cleanup)
        self.root = Path(directory.name).resolve()

    def detached_example(self):
        example = self.root / "qdrant/turboquant"
        scripts = example / "scripts"
        scripts.mkdir(parents=True)
        shutil.copyfile(ROOT / "Makefile", example / "Makefile")
        (scripts / "fault.py").write_text('print("owned recovery script")\n')
        (scripts / "live_observer.py").touch()
        bridge = self.root / "postgres/neon/kubernetes-statefulset/scripts"
        bridge.mkdir(parents=True)
        (bridge / "production_observations.py").touch()
        local_bridge = scripts / "production_observations.py"
        local_bridge.symlink_to(
            (ROOT / "scripts/production_observations.py").readlink()
        )
        tools = self.root / "tools"
        tools.mkdir()
        shutil.copyfile(
            ROOT.parents[1] / "tools/compose-archive.mk", tools / "compose-archive.mk"
        )
        (example / "shard-recovery").mkdir()
        (scripts / "recovery_evidence.py").touch()
        return example, scripts, bridge

    def make_target(self, example, target="recover", cargo="false"):
        return subprocess.run(
            ["make", target, "CARGO=" + cargo],
            cwd=example,
            text=True,
            capture_output=True,
            timeout=20,
        )

    def test_make_recover_builds_policy_without_phase_reporter(self):
        example, _, _ = self.detached_example()
        result = self.make_target(example, cargo="true")
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn("shard-recovery/Cargo.toml", result.stdout)
        self.assertNotIn("observation-report/Cargo.toml", result.stdout)
        self.assertIn("owned recovery script", result.stdout)
        self.assertFalse((example / ".build").exists())

    def test_make_rejects_linked_script_ancestry_before_any_fault(self):
        example, scripts, _ = self.detached_example()
        outside = self.root / "foreign-scripts"
        scripts.rename(outside)
        scripts.symlink_to(outside)
        for target in ("recover", "failover", "write-leader-failure", "disk-failure"):
            result = self.make_target(example, target)
            with self.subTest(target=target):
                self.assertNotEqual(result.returncode, 0)
                self.assertNotIn("owned recovery script", result.stdout)
                self.assertIn(
                    "Fault scripts must use the checkout directory", result.stderr
                )

    def test_make_rejects_linked_fault_script(self):
        example, scripts, _ = self.detached_example()
        fault = scripts / "fault.py"
        outside = self.root / "foreign-fault.py"
        fault.rename(outside)
        fault.symlink_to(outside)
        result = self.make_target(example)
        self.assertNotEqual(result.returncode, 0)
        self.assertNotIn("owned recovery script", result.stdout)
        self.assertIn("Expected a regular fault script", result.stderr)

    def test_make_rejects_linked_tracked_bridge_file_or_parent(self):
        example, _, expected = self.detached_example()
        bridge = expected / "production_observations.py"
        outside_file = self.root / "foreign-bridge.py"
        bridge.rename(outside_file)
        bridge.symlink_to(outside_file)
        result = self.make_target(example)
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("Observation bridge must be a regular file", result.stderr)
        bridge.unlink()
        outside_file.rename(bridge)

        outside_dir = self.root / "foreign-bridge-scripts"
        expected.rename(outside_dir)
        expected.symlink_to(outside_dir)
        result = self.make_target(example)
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("Observation bridge must be a regular file", result.stderr)

    def test_each_fault_requires_reporter_before_docker(self):
        for mode in ("process", "write-leader", "disk"):
            with (
                self.subTest(mode=mode),
                patch.object(sys, "argv", [str(FAULT), mode]),
                patch.dict(os.environ, {"COMPOSE_PROJECT_NAME": "qdrant-turboquant"}),
                patch.object(observations, "BINARY", self.root / "missing-reporter"),
                patch.object(recovery_evidence, "RecoveryEvidence"),
                patch(
                    "subprocess.run", side_effect=AssertionError("unexpected command")
                ),
                self.assertRaisesRegex(RuntimeError, "make build-observation-report"),
            ):
                runpy.run_path(str(FAULT), run_name="__main__")

    def test_recover_admits_owned_marker_without_reporter(self):
        results = self.root / "results"
        results.mkdir()
        marker = results / "pending-replacement.json"
        pending = {"target": "q2", "old_peer_id": 2, "volume_removed": True}
        marker.write_text(json.dumps(pending))
        with (
            chdir(self.root),
            patch.object(sys, "argv", [str(FAULT), "recover"]),
            patch.dict(os.environ, {"COMPOSE_PROJECT_NAME": "qdrant-turboquant"}),
            patch.object(observations, "require_reporter") as reporter,
            patch.object(recovery_evidence, "RecoveryEvidence") as policy,
            patch(
                "subprocess.run", side_effect=RuntimeError("first mocked Docker call")
            ) as command,
            self.assertRaisesRegex(RuntimeError, "first mocked Docker call"),
        ):
            runpy.run_path(str(FAULT), run_name="__main__")
        reporter.assert_not_called()
        policy.assert_called_once_with()
        self.assertEqual(
            command.call_args.args[0], ["docker", "compose", "ps", "-q", "q0"]
        )
        self.assertEqual(json.loads(marker.read_text()), pending)

    def live_observer(self):
        self.assertEqual(
            observations.BINARY,
            ROOT / ".build/observation-report/debug/greptime-observation-report",
        )
        pin = observations.require_reporter()
        with patch("live_observer.subprocess.Popen") as spawn:
            observer = LiveObserver(
                "case", ["reader"], reporter_sha=pin, root=self.root
            )
            spawn.return_value.wait.return_value = 0
            spawn.return_value.poll.return_value = 0
        self.addCleanup(observer.close)
        observer.markers = [("after", datetime(2026, 11, 30, tzinfo=timezone.utc))]
        return observer

    def test_finish_preserves_failed_live_read_in_native_summary(self):
        observer = self.live_observer()
        start = observer.markers[0][1]
        event = {"at": start.isoformat(), "latency_ms": 2.5}
        (self.root / "fault-case.jsonl").write_text(
            json.dumps(event | {"stage": "ack", "count": 7}) + "\n"
        )
        (self.root / "reads-case.jsonl").write_text(
            json.dumps(event | {"outcome": "wrong"}) + "\n"
        )
        with patch("live_observer.datetime", wraps=datetime) as clock:
            clock.now.return_value = start + timedelta(seconds=2)
            with self.assertRaisesRegex(RuntimeError, "incorrect baseline values"):
                observer.finish()
        result = json.loads((self.root / "case-observations.json").read_text())
        self.assertEqual(result["phases"]["after"]["write_acked_rows"], 7)
        self.assertEqual(result["phases"]["after"]["read_wrong"], 1)
        self.assertEqual(result["phases"]["after"]["read_unsuccessful_p99_ms"], 2.5)

    def test_changed_binary_fails_without_rewriting_journal(self):
        observer = self.live_observer()
        witness = self.root / "fault-case.jsonl"
        witness.write_text("retained original journal\n")
        with (
            patch.object(observations, "reporter_checksum", return_value="changed"),
            patch("subprocess.run", side_effect=AssertionError("unexpected reduction")),
            self.assertRaisesRegex(RuntimeError, "reporter changed during the run"),
        ):
            observer.finish()
        self.assertEqual(witness.read_text(), "retained original journal\n")
        self.assertFalse((self.root / "case-observations.json").exists())
