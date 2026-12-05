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
import operation_evidence as admission


ROOT = Path(__file__).resolve().parents[1]
OPERATIONS = ROOT / "scripts/operations.py"
CONTEXT = ["kubectl", "--context", "kind-starrocks-operator", "-n", "starrocks-lab"]
OBSERVED = (
    "scale-out",
    "scale-in",
    "scale-up",
    "scale-down",
    "rolling-restart",
    "failover",
    "chaos-fe-leader",
    "chaos-node",
    "chaos-operator",
    "disk-failure",
    "chaos-network",
    "chaos-write-quorum",
    "drain-test",
)


class OperatorPhaseReporter(unittest.TestCase):
    def setUp(self):
        directory = tempfile.TemporaryDirectory()
        self.addCleanup(directory.cleanup)
        self.root = Path(directory.name).resolve()

    def test_reported_operations_refuse_missing_reporter_before_cluster_or_docker(self):
        for mode in OBSERVED:
            with (
                self.subTest(mode=mode),
                patch.object(sys, "argv", [str(OPERATIONS), mode]),
                patch.dict(os.environ),
                patch.object(observations, "BINARY", self.root / "missing-reporter"),
                patch("subprocess.run", side_effect=AssertionError("unexpected tool")),
                patch(
                    "subprocess.Popen", side_effect=AssertionError("unexpected actor")
                ),
                self.assertRaisesRegex(RuntimeError, "make build-observation-report"),
            ):
                runpy.run_path(str(OPERATIONS), run_name="__main__")

    def test_ready_uses_owned_context_without_reporter(self):
        real_run = subprocess.run

        def run(command, **kwargs):
            if command[0] == admission.BINARY:
                return real_run(command, **kwargs)
            self.assertEqual(command[:5], CONTEXT)
            self.assertEqual(os.environ["KUBECONFIG"], str(ROOT / "results/kubeconfig"))
            action = command[5:]
            if action == ["get", "pods", "-o", "json"]:
                rows = {
                    "items": [
                        {
                            "metadata": {"name": f"orders-{role}-{ordinal}"},
                            "spec": {
                                "nodeName": "starrocks-operator-worker"
                                + ("", "2", "3")[ordinal]
                            },
                        }
                        for role in ("fe", "be")
                        for ordinal in range(3)
                    ]
                }
            else:
                self.assertEqual(
                    action[:-1], ["exec", "orders-workload", "--", "client", "metadata"]
                )
                if action[-1] == "SHOW FRONTENDS":
                    rows = [
                        {"Id": str(n), "IP": f"fe-{n}", "Alive": "true", "Role": role}
                        for n, role in enumerate(("LEADER", "FOLLOWER", "FOLLOWER"))
                    ]
                else:
                    self.assertEqual(action[-1], "SHOW BACKENDS")
                    rows = [
                        {"BackendId": str(n), "IP": f"be-{n}", "Alive": "true"}
                        for n in range(3)
                    ]
            return subprocess.CompletedProcess(
                command, 0, stdout=json.dumps(rows), stderr=""
            )

        original_directory = Path.cwd()
        os.chdir(ROOT)
        self.addCleanup(os.chdir, original_directory)
        with (
            patch.object(sys, "argv", [str(OPERATIONS), "ready"]),
            patch.dict(os.environ, {"KUBECONFIG": "foreign"}),
            patch.object(observations, "BINARY", self.root / "missing-reporter"),
            patch("subprocess.run", side_effect=run) as tool,
            self.assertRaises(SystemExit) as ended,
        ):
            runpy.run_path(str(OPERATIONS), run_name="__main__")
        self.assertEqual(ended.exception.code, 0)
        self.assertEqual(
            sum(call.args[0][0] == "kubectl" for call in tool.call_args_list), 3
        )

    def test_make_up_passes_fixed_context_without_building_reporter(self):
        run = subprocess.run(
            [
                "make",
                "-n",
                "up",
                "CARGO=false",
                "CLUSTER_NAME=foreign",
                "KUBECTL=foreign",
                "HELM=foreign",
            ],
            cwd=ROOT,
            text=True,
            capture_output=True,
            check=True,
            timeout=20,
        )
        self.assertIn(
            f'helm --kubeconfig "{ROOT}/results/kubeconfig" --kube-context kind-starrocks-operator',
            run.stdout,
        )
        self.assertIn(
            f'kubectl --kubeconfig "{ROOT}/results/kubeconfig" --context kind-starrocks-operator -n starrocks-lab',
            run.stdout,
        )
        self.assertIn("python3 scripts/operations.py ready", run.stdout)
        self.assertIn(
            '--manifest-path "scripts/operation-evidence/Cargo.toml"', run.stdout
        )
        self.assertNotIn(
            '--manifest-path "scripts/observation-report/Cargo.toml"', run.stdout
        )

    def detached_checkout(self):
        path = self.root / "starrocks/kubernetes-operator"
        scripts = path / "scripts"
        scripts.mkdir(parents=True)
        shutil.copyfile(ROOT / "Makefile", path / "Makefile")
        for name in ("operations.py", "live_observer.py"):
            (scripts / name).touch()
        for name in ("observation-report", "production_observations.py"):
            original = ROOT / "scripts" / name
            local = scripts / name
            local.symlink_to(original.readlink())
            destination = local.resolve()
            if original.is_dir():
                destination.mkdir(parents=True)
            else:
                destination.parent.mkdir(parents=True)
                shutil.copyfile(original, destination)
        shutil.copyfile(
            ROOT / "scripts/operation_evidence.py", scripts / "operation_evidence.py"
        )
        for name in admission.INPUTS:
            destination = scripts / "operation-evidence" / name
            destination.parent.mkdir(parents=True, exist_ok=True)
            shutil.copyfile(admission.SOURCE / name, destination)
        local_binary = path / admission.BINARY.relative_to(ROOT)
        local_binary.parent.mkdir(parents=True, exist_ok=True)
        shutil.copy2(admission.BINARY, local_binary)
        commands = self.root / "fake-commands"
        commands.mkdir()
        contact = self.root / "unexpected-contact"
        for name in ("kubectl", "docker", "helm"):
            tool = commands / name
            tool.write_text('#!/bin/sh\ntouch "$UNEXPECTED_CONTACT"\nexit 11\n')
            tool.chmod(0o755)
        environment = os.environ | {
            "PATH": str(commands) + os.pathsep + os.environ["PATH"],
            "UNEXPECTED_CONTACT": str(contact),
        }
        return path, environment, contact

    def test_make_uses_physical_example_directory_despite_path_overrides(self):
        path, env, contact = self.detached_checkout()
        foreign = self.root / "foreign-checkout"
        helm = Path(env["PATH"].split(os.pathsep, 1)[0]) / "helm"
        helm.write_text(
            '#!/bin/sh\nprintf "%s\\n" "$KUBECONFIG" "$PYTHONPATH" "$@" '
            '> "$UNEXPECTED_CONTACT"\nexit 11\n'
        )
        result = subprocess.run(
            [
                "make",
                "-C",
                str(path),
                "up",
                f"CURDIR={foreign}",
                f"PROJECT_DIR={foreign}",
                f"KUBECONFIG={foreign}/kubeconfig",
                f"PYTHONPATH={foreign}/scripts",
                "CARGO=true",
            ],
            cwd=self.root,
            env=env,
            text=True,
            capture_output=True,
            timeout=20,
        )
        self.assertNotEqual(result.returncode, 0)
        self.assertEqual(
            contact.read_text().splitlines()[:6],
            [
                str(path / "results/kubeconfig"),
                f"{path}/scripts:{path}/tests",
                "--kubeconfig",
                str(path / "results/kubeconfig"),
                "--kube-context",
                "kind-starrocks-operator",
            ],
        )
        self.assertIn(
            '--manifest-path "scripts/operation-evidence/Cargo.toml"', result.stdout
        )

    def test_serial_suite_refuses_missing_build_or_wrong_protocol_before_preliminary_test(
        self,
    ):
        path, env, contact = self.detached_checkout()
        for cargo, fake_protocol, expected in [
            ("false", False, "false build --locked"),
            (
                "true",
                False,
                "make build-observation-report before collecting observations",
            ),
            ("true", True, "Unexpected phase reporter"),
        ]:
            with self.subTest(cargo=cargo, fake_protocol=fake_protocol):
                if fake_protocol:
                    binary = path / observations.BINARY.relative_to(ROOT)
                    binary.parent.mkdir(parents=True)
                    binary.write_text('#!/bin/sh\nprintf "%s\\n" unrelated-protocol\n')
                    binary.chmod(0o755)
                result = subprocess.run(
                    ["make", "test-production", "CARGO=" + cargo],
                    cwd=path,
                    env=env,
                    text=True,
                    capture_output=True,
                    timeout=20,
                )
                self.assertNotEqual(result.returncode, 0)
                self.assertIn(expected, result.stdout + result.stderr)
                self.assertFalse(contact.exists())

    def test_foreign_entry_script_is_rejected_before_even_non_observed_startup(self):
        path, env, contact = self.detached_checkout()
        operations = path / "scripts/operations.py"
        foreign = self.root / "foreign-operations.py"
        operations.rename(foreign)
        operations.symlink_to(foreign)
        result = subprocess.run(
            ["make", "up"],
            cwd=path,
            env=env,
            text=True,
            capture_output=True,
            timeout=20,
        )
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("Expected a regular operation script", result.stderr)
        self.assertFalse(contact.exists())

    def test_native_observer_publishes_failed_read_before_refusing_the_run(self):
        self.assertEqual(
            observations.BINARY,
            ROOT / ".build/observation-report/debug/greptime-observation-report",
        )
        start = datetime(2026, 11, 30, tzinfo=timezone.utc)
        pin = observations.require_reporter()
        with patch("live_observer.subprocess.Popen") as actor:
            observer = LiveObserver(
                "case", ["reader"], reporter_sha=pin, root=self.root
            )
            actor.return_value.wait.return_value = 0
            actor.return_value.poll.return_value = 0
        self.addCleanup(observer.close)
        observer.markers = [("after", start)]
        event = {"at": start.isoformat(), "latency_ms": 1.25}
        (self.root / "fault-case.jsonl").write_text(
            json.dumps(event | {"stage": "ack", "count": 23}) + "\n"
        )
        (self.root / "reads-case.jsonl").write_text(
            json.dumps(event | {"outcome": "wrong"}) + "\n"
        )
        with patch("live_observer.datetime", wraps=datetime) as clock:
            clock.now.return_value = start + timedelta(seconds=1)
            with self.assertRaisesRegex(RuntimeError, "incorrect baseline values"):
                observer.finish()
        receipt = json.loads((self.root / "case-observations.json").read_text())
        phase = receipt["phases"]["after"]
        self.assertEqual(phase["write_acked_rows"], 23)
        self.assertEqual(phase["read_wrong"], 1)
        self.assertEqual(phase["read_unsuccessful_p99_ms"], 1.25)
