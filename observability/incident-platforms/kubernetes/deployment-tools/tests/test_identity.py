"""Reject wrong endpoints even when their context names look correct."""

import copy
from pathlib import Path
import sys
import unittest

sys.path.insert(0, str(Path(__file__).absolute().parents[1] / "scripts"))
from identity import assert_private_context, assert_verified_teardown, reusable_build


class PrivateContext(unittest.TestCase):
    def setUp(self):
        self.context = "kind-openobserve-incident"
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

    def test_owned_loopback_endpoint_passes(self):
        assert_private_context(self.configuration, self.ports, self.context)

    def test_correct_name_with_foreign_endpoint_fails(self):
        self.configuration["clusters"][0]["cluster"][
            "server"
        ] = "https://127.0.0.1:40002"
        with self.assertRaisesRegex(RuntimeError, "owned kind API"):
            assert_private_context(self.configuration, self.ports, self.context)

    def test_public_endpoint_and_extra_context_fail(self):
        original = copy.deepcopy(self.configuration)
        self.configuration["clusters"][0]["cluster"][
            "server"
        ] = "https://example.test:443"
        with self.assertRaises(RuntimeError):
            assert_private_context(self.configuration, self.ports, self.context)
        original["contexts"].append(
            {
                "name": "another-context",
                "context": {"cluster": self.context, "user": self.context},
            }
        )
        with self.assertRaisesRegex(RuntimeError, "unexpected contexts"):
            assert_private_context(original, self.ports, self.context)

    def test_missing_cluster_binding_fails(self):
        self.configuration["clusters"] = []
        with self.assertRaisesRegex(RuntimeError, "cluster binding"):
            assert_private_context(self.configuration, self.ports, self.context)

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
                assert_private_context(changed, self.ports, self.context)
        changed = copy.deepcopy(self.configuration)
        del changed["clusters"][0]["cluster"]["certificate-authority-data"]
        with self.assertRaises(RuntimeError):
            assert_private_context(changed, self.ports, self.context)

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
                assert_private_context(changed, self.ports, self.context)
        changed = copy.deepcopy(self.configuration)
        changed["contexts"][0]["context"]["user"] = "foreign"
        with self.assertRaises(RuntimeError):
            assert_private_context(changed, self.ports, self.context)


class TeardownEvidence(unittest.TestCase):
    def test_only_exact_verified_generation_and_histories_pass(self):
        receipt = {
            "cluster_id": "owned",
            "verified": True,
            "witnesses": {"requests": "hash"},
        }
        assert_verified_teardown(receipt, "owned", {"requests": "hash"})
        for key, value in [
            ("cluster_id", "different"),
            ("verified", False),
            ("witnesses", {"requests": "changed"}),
        ]:
            with self.subTest(key=key), self.assertRaises(RuntimeError):
                assert_verified_teardown(
                    dict(receipt, **{key: value}), "owned", {"requests": "hash"}
                )


class BuildReuse(unittest.TestCase):
    def test_source_dockerfile_and_image_changes_invalidate_receipt(self):
        receipt = {
            "image": "owned:local",
            "image_id": "first",
            "input_manifest_sha256": "source-and-dockerfile",
        }
        self.assertTrue(
            reusable_build(receipt, "owned:local", "first", "source-and-dockerfile")
        )
        for arguments in [
            ("owned:local", "second", "source-and-dockerfile"),
            ("owned:local", "first", "changed-dockerfile"),
            ("different:local", "first", "source-and-dockerfile"),
            ("owned:local", None, "source-and-dockerfile"),
        ]:
            self.assertFalse(reusable_build(receipt, *arguments))
