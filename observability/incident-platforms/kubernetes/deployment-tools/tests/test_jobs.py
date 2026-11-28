"""Workload Pods must never receive the controller's admin kubeconfig/receipts."""

import importlib.util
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
