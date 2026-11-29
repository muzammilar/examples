"""Native-platform imports must retain canonical CRI repository identities."""

import importlib.util
import io
import os
from pathlib import Path
import subprocess
import types
import unittest
from unittest.mock import patch


class ImageImport(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        source = Path(__file__).resolve().parents[1] / "scripts/pods.py"
        spec = importlib.util.spec_from_file_location(
            "slatedb_import_test_pods", source
        )
        cls.pods = importlib.util.module_from_spec(spec)
        directory = Path.cwd()
        try:
            with patch.dict(
                os.environ, {"KUBECTL": "kubectl --context kind-slatedb-application"}
            ):
                with patch(
                    "subprocess.run",
                    return_value=subprocess.CompletedProcess(
                        [], 0, "unix:///offline-test.sock\n", ""
                    ),
                ):
                    spec.loader.exec_module(cls.pods)
        finally:
            os.chdir(directory)

    def test_known_images_get_their_canonical_repository_base(self):
        for image, expected in [
            (self.pods.IMAGE, "docker.io/library/slatedb-kubernetes-workload"),
            (self.pods.BACKEND, "docker.io/chrislusf/seaweedfs"),
            (
                "chrislusf/seaweedfs:4.55@sha256:native-child",
                "docker.io/chrislusf/seaweedfs",
            ),
        ]:
            with self.subTest(image=image):
                process = types.SimpleNamespace(stdout=io.BytesIO(), wait=lambda: 0)
                with patch.object(
                    self.pods,
                    "run",
                    return_value=subprocess.CompletedProcess([], 0, "arm64\n", ""),
                ):
                    with patch("subprocess.Popen", return_value=process) as exported:
                        with patch(
                            "subprocess.run",
                            return_value=subprocess.CompletedProcess([], 0),
                        ) as imported:
                            self.pods.load_image(image, ["owned-worker"])
                self.assertEqual(
                    exported.call_args.args[0],
                    ["docker", "save", "--platform", "linux/arm64", image],
                )
                arguments = imported.call_args.args[0]
                self.assertEqual(
                    arguments[arguments.index("--base-name") + 1], expected
                )
                self.assertIn("--digests", arguments)
                self.assertEqual(
                    arguments[arguments.index("--platform") + 1], "linux/arm64"
                )
                self.assertEqual(arguments[3], "owned-worker")
                self.assertEqual(arguments[-1], "-")

    def test_unknown_image_is_rejected_before_any_external_command(self):
        with patch.object(self.pods, "run") as run:
            with self.assertRaises(ValueError):
                self.pods.load_image("unrelated/image:latest", ["owned-worker"])
            run.assert_not_called()
