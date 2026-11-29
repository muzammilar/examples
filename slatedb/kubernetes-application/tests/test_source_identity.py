"""Source identity is observed on both actual workload workers before seeding."""

import hashlib
import importlib.util
from pathlib import Path
import sys
import types
import unittest
from unittest.mock import Mock, patch


class WorkerSourceIdentity(unittest.TestCase):
    def setUp(self):
        source = Path(__file__).resolve().parents[1] / "scripts/scenarios.py"
        names = (
            "ROOT",
            "RESULTS",
            "WORKER",
            "SECOND",
            "owner",
            "kube",
            "run",
            "pod",
            "finish",
            "save",
            "workload",
            "verify_all",
        )
        self.pods = types.SimpleNamespace(**{name: Mock(name=name) for name in names})
        self.pods.WORKER, self.pods.SECOND = "first-worker", "second-worker"
        spec = importlib.util.spec_from_file_location(
            "isolated_slate_source_identity", source
        )
        self.scenarios = importlib.util.module_from_spec(spec)
        with patch.dict(sys.modules, {"pods": self.pods}):
            spec.loader.exec_module(self.scenarios)

    def test_both_workers_match_with_canonical_trailing_newline(self):
        manifest = "a" * 64 + "  src/main.rs"
        self.pods.finish.side_effect = [manifest, manifest + "\n\n"]
        observed = self.scenarios.workload_source_identity()
        self.assertEqual(
            observed, hashlib.sha256((manifest + "\n").encode()).hexdigest()
        )
        self.assertEqual(
            [call.args[2] for call in self.pods.pod.call_args_list],
            ["first-worker", "second-worker"],
        )
        self.pods.workload.assert_not_called()

    def test_stale_worker_image_cannot_share_new_source_identity(self):
        self.pods.finish.side_effect = [
            "a" * 64 + "  src/main.rs",
            "b" * 64 + "  src/main.rs",
        ]
        with self.assertRaisesRegex(RuntimeError, "differ between owned workers"):
            self.scenarios.workload_source_identity()
        self.pods.workload.assert_not_called()


if __name__ == "__main__":
    unittest.main()
