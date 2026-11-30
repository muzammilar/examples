"""Workload Pods must never receive the controller's admin kubeconfig/receipts."""

import importlib.util
import json
from pathlib import Path
import sys
import tempfile
from types import ModuleType, SimpleNamespace
import unittest
from unittest.mock import patch


class WitnessMountBoundary(unittest.TestCase):
    def test_workload_sees_only_case_evidence(self):
        with tempfile.TemporaryDirectory() as directory:
            fake = ModuleType("lab")
            fake.CONFIG = {"workload_image": "owned-workload:local"}
            fake.CLUSTER = "owned-incident"
            fake.RESULTS = Path(directory)
            fake.ROOT = fake.RESULTS
            (fake.RESULTS / "kubeconfig").write_text("private controller credentials")
            fake.save = lambda *args: None
            fake.kubectl = lambda *args, **kwargs: SimpleNamespace(
                stdout=kwargs["input"]
            )
            path = Path(__file__).absolute().parents[1] / "scripts/jobs.py"
            spec = importlib.util.spec_from_file_location("isolated_jobs", path)
            module = importlib.util.module_from_spec(spec)
            with patch.dict(sys.modules, {"lab": fake}):
                spec.loader.exec_module(module)
                job = module.workload_job("bounded", ["--mode=manifest"])
            pod = job["spec"]["template"]["spec"]
            self.assertFalse(pod["automountServiceAccountToken"])
            self.assertEqual(
                pod["volumes"],
                [
                    {
                        "name": "evidence",
                        "hostPath": {
                            "path": "/lab-evidence/cases",
                            "type": "Directory",
                        },
                    }
                ],
            )
            mounts = pod["containers"][0]["volumeMounts"]
            self.assertEqual([m["mountPath"] for m in mounts], ["/results/cases"])
            self.assertTrue((fake.RESULTS / "kubeconfig").exists())


class JobCaptureIdentity(unittest.TestCase):
    def test_name_addressed_logs_are_not_published_after_job_replacement(self):
        with tempfile.TemporaryDirectory() as directory:
            fake = ModuleType("lab")
            fake.CONFIG = {}
            fake.CLUSTER = "owned"
            fake.ROOT = Path(__file__).absolute().parents[1]
            fake.RESULTS = Path(directory)
            fake.save = lambda *args: None
            job = {"metadata": {"name": "owned-job", "uid": "original"}}
            completed = dict(job, status={"succeeded": 1})
            replaced = {
                "metadata": {"name": "owned-job", "uid": "replacement"},
                "status": {"succeeded": 1},
            }
            responses = iter(
                [
                    SimpleNamespace(stdout=json.dumps(completed)),
                    SimpleNamespace(stdout="foreign stream", stderr=""),
                    SimpleNamespace(stdout=json.dumps(replaced)),
                ]
            )
            fake.kubectl = lambda *args, **kwargs: next(responses)
            path = fake.ROOT / "scripts/jobs.py"
            spec = importlib.util.spec_from_file_location("isolated_capture_jobs", path)
            module = importlib.util.module_from_spec(spec)
            with patch.dict(sys.modules, {"lab": fake}):
                spec.loader.exec_module(module)
                destination = fake.RESULTS / "publisher.log"
                with self.assertRaisesRegex(RuntimeError, "identity changed"):
                    module.finish_job(job, destination)
                self.assertFalse(destination.exists())

    def test_log_transport_and_second_terminal_state_must_succeed(self):
        with tempfile.TemporaryDirectory() as directory:
            fake = ModuleType("lab")
            fake.CONFIG = {}
            fake.CLUSTER = "owned"
            fake.ROOT = Path(__file__).absolute().parents[1]
            fake.RESULTS = Path(directory)
            fake.save = lambda *args: None
            fake.kubectl = None
            path = fake.ROOT / "scripts/jobs.py"
            spec = importlib.util.spec_from_file_location("isolated_capture_logs", path)
            module = importlib.util.module_from_spec(spec)
            job = {"metadata": {"name": "owned-job", "uid": "original"}}
            completed = dict(job, status={"succeeded": 1})
            with patch.dict(sys.modules, {"lab": fake}):
                spec.loader.exec_module(module)
            for error, status, message in (
                (1, {"succeeded": 1}, "Job log capture failed"),
                (0, {}, "Job state changed during log capture"),
                (0, {"failed": 1}, "Job state changed during log capture"),
            ):
                with self.subTest(error=error, status=status):
                    responses = iter(
                        [
                            SimpleNamespace(stdout=json.dumps(completed)),
                            SimpleNamespace(
                                stdout="partial original stream\n",
                                stderr="capture diagnostic\n",
                                returncode=error,
                            ),
                            SimpleNamespace(stdout=json.dumps(dict(job, status=status))),
                        ]
                    )
                    destination = fake.RESULTS / "publisher.log"
                    with patch.object(module, "kubectl", side_effect=responses):
                        with self.assertRaisesRegex(RuntimeError, message):
                            module.finish_job(job, destination)
                    self.assertEqual(
                        destination.read_text(),
                        "partial original stream\ncapture diagnostic\n",
                    )

    def test_backend_pending_status_keeps_the_recovery_poll_sentinel(self):
        fake = ModuleType("lab")
        fake.ROOT = Path(__file__).absolute().parents[1]
        fake.CLUSTER = "owned"
        fake.CONFIG = {"fault_selector": "owned", "fault_container": "main"}
        fake.kubectl = lambda *args, **kwargs: SimpleNamespace(
            stdout=json.dumps(
                {
                    "items": [
                        {
                            "metadata": {"uid": "pod"},
                            "spec": {"nodeName": "owned-control-plane"},
                            "status": {},
                        }
                    ]
                }
            )
        )
        spec = importlib.util.spec_from_file_location(
            "isolated_phase_health", fake.ROOT / "scripts/health.py"
        )
        module = importlib.util.module_from_spec(spec)
        with patch.dict(sys.modules, {"lab": fake}):
            spec.loader.exec_module(module)
            with self.assertRaisesRegex(
                RuntimeError, "^Native target is not ready before fault$"
            ):
                module.backend_pod()
