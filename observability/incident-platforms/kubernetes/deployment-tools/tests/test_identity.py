"""Reject wrong endpoints even when their context names look correct."""

import copy
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest
from unittest.mock import patch

sys.path.insert(0, str(Path(__file__).absolute().parents[1] / "scripts"))
from evidence_check import check, private_context

ROOT = Path.cwd()
CONTEXT = "kind-" + ROOT.name + "-incident"


class EntryPointIdentity(unittest.TestCase):
    def test_make_pins_the_physical_example_directory_and_context(self):
        command = subprocess.check_output(
            [
                "make",
                "-n",
                "status",
                "CURDIR=/foreign",
                "CLUSTER_NAME=foreign",
                "KUBECONFIG=/foreign/config",
                "KUBECTL=/foreign/kubectl",
            ],
            cwd=ROOT,
            text=True,
            timeout=15,
        )
        self.assertIn(str(ROOT / "results/kubeconfig"), command)
        self.assertIn("--context " + CONTEXT, command)
        self.assertNotIn("/foreign", command)

    def test_direct_controller_refuses_a_foreign_root_before_docker(self):
        with tempfile.TemporaryDirectory() as temporary:
            foreign = Path(temporary) / ROOT.name
            foreign.mkdir()
            result = subprocess.run(
                [sys.executable, "-c", "import lab"],
                cwd=ROOT,
                env={
                    "PATH": os.environ["PATH"],
                    "INCIDENT_LAB_DIR": str(foreign),
                    "PYTHONPATH": str(ROOT / "scripts"),
                },
                capture_output=True,
                text=True,
                timeout=15,
            )
            self.assertNotEqual(result.returncode, 0)
            self.assertIn("differs from the current example", result.stderr)
            self.assertEqual(list(foreign.iterdir()), [])


class PrivateContext(unittest.TestCase):
    def setUp(self):
        self.context = CONTEXT
        self.configuration = {
            "contexts": [
                {
                    "name": self.context,
                    "context": {"cluster": self.context, "user": self.context},
                }
            ],
            "clusters": [
                {
                    "name": self.context,
                    "cluster": {
                        "server": "https://127.0.0.1:40001",
                        "certificate-authority-data": "embedded-local-ca",
                    },
                }
            ],
            "users": [
                {
                    "name": self.context,
                    "user": {
                        "client-certificate-data": "local-client",
                        "client-key-data": "local-key",
                    },
                }
            ],
        }
        self.ports = [{"HostIp": "127.0.0.1", "HostPort": "40001"}]

    def verify(self, configuration):
        private_context(ROOT, configuration, self.context, self.ports)

    def test_owned_loopback_endpoint_passes(self):
        self.verify(self.configuration)

    def test_correct_name_with_foreign_endpoint_fails(self):
        self.configuration["clusters"][0]["cluster"][
            "server"
        ] = "https://127.0.0.1:40002"
        with self.assertRaisesRegex(RuntimeError, "owned kind API"):
            self.verify(self.configuration)

    def test_public_endpoint_and_extra_context_fail(self):
        original = copy.deepcopy(self.configuration)
        self.configuration["clusters"][0]["cluster"][
            "server"
        ] = "https://example.test:443"
        with self.assertRaises(RuntimeError):
            self.verify(self.configuration)
        original["contexts"].append(
            {
                "name": "another-context",
                "context": {"cluster": self.context, "user": self.context},
            }
        )
        with self.assertRaisesRegex(RuntimeError, "unexpected contexts"):
            self.verify(original)

    def test_missing_cluster_binding_fails(self):
        self.configuration["clusters"] = []
        with self.assertRaisesRegex(RuntimeError, "cluster binding"):
            self.verify(self.configuration)

    def test_proxy_file_ca_and_tls_overrides_are_refused(self):
        for key, value in [
            ("proxy-url", "http://127.0.0.1:1"),
            ("certificate-authority", "/external/ca.pem"),
            ("insecure-skip-tls-verify", True),
            ("insecure-skip-tls-verify", False),
            ("tls-server-name", "foreign.invalid"),
        ]:
            changed = copy.deepcopy(self.configuration)
            changed["clusters"][0]["cluster"][key] = value
            with self.subTest(key=key, value=value), self.assertRaises(RuntimeError):
                self.verify(changed)
        changed = copy.deepcopy(self.configuration)
        del changed["clusters"][0]["cluster"]["certificate-authority-data"]
        with self.assertRaises(RuntimeError):
            self.verify(changed)

    def test_foreign_or_plugin_user_binding_is_refused(self):
        for user in [
            {"exec": {"command": "foreign"}},
            {"auth-provider": {"name": "cloud"}},
            {
                "client-certificate": "/external/client.pem",
                "client-key": "/external/key.pem",
            },
        ]:
            changed = copy.deepcopy(self.configuration)
            changed["users"][0]["user"] = user
            with self.assertRaises(RuntimeError):
                self.verify(changed)
        changed = copy.deepcopy(self.configuration)
        changed["contexts"][0]["context"]["user"] = "foreign"
        with self.assertRaises(RuntimeError):
            self.verify(changed)

    def test_private_credential_values_never_cross_checker_boundary(self):
        self.configuration["users"][0]["user"]["exec"] = {"token": "never-serialize"}
        with patch("evidence_check.check") as native:
            self.verify(self.configuration)
        sent = json.dumps(native.call_args.kwargs)
        for secret in (
            "embedded-local-ca",
            "local-client",
            "local-key",
            "never-serialize",
        ):
            self.assertNotIn(secret, sent)
        self.assertIn('"exec": false', sent)


class TeardownEvidence(unittest.TestCase):
    def test_only_exact_verified_generation_and_histories_pass(self):
        ident = "a" * 64
        witnesses = {"requests": "b" * 64}
        receipt = {
            "cluster_id": ident,
            "verified": True,
            "context": CONTEXT,
            "witnesses": witnesses,
        }

        def verify(value):
            return check(
                ROOT,
                "verified-teardown",
                receipt=value,
                context=CONTEXT,
                container_id=ident,
                witnesses=witnesses,
            )

        self.assertTrue(verify(receipt))
        for key, value in [
            ("cluster_id", "different"),
            ("verified", False),
            ("verified", "false"),
            ("context", "kind-another-platform"),
            ("witnesses", {"requests": "changed"}),
        ]:
            with self.subTest(key=key), self.assertRaises(RuntimeError):
                verify(dict(receipt, **{key: value}))


class BuildReuse(unittest.TestCase):
    def test_source_dockerfile_and_image_changes_invalidate_receipt(self):
        ident, source = "sha256:" + "a" * 64, "b" * 64
        receipt = {
            "image": "owned:local",
            "image_id": ident,
            "input_manifest_sha256": source,
        }

        def reuse(image, image_id, input_hash):
            return check(
                ROOT,
                "reuse-build",
                receipt=receipt,
                image=image,
                image_id=image_id,
                input_hash=input_hash,
            )

        self.assertTrue(reuse("owned:local", ident, source))
        for arguments in [
            ("owned:local", "sha256:" + "c" * 64, source),
            ("owned:local", ident, "c" * 64),
            ("different:local", ident, source),
            ("owned:local", None, source),
        ]:
            self.assertFalse(reuse(*arguments))
