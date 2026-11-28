"""Preserve the exact immutable content while normalizing registry names."""

import hashlib
from pathlib import Path
import sys
import unittest

sys.path.insert(0, str(Path(__file__).absolute().parents[1] / "scripts"))
from image_identity import canonical_digest_reference, verified_manifest


class ImmutableImageIdentity(unittest.TestCase):
    def test_docker_hub_and_explicit_registry_names(self):
        digest = "@sha256:" + "a" * 64
        for supplied, expected in [
            ("mongo:9", "docker.io/library/mongo"),
            ("grafana/loki:3", "docker.io/grafana/loki"),
            (
                "public.ecr.aws/zinclabs/openobserve:1",
                "public.ecr.aws/zinclabs/openobserve",
            ),
            ("localhost:5000/app:1", "localhost:5000/app"),
        ]:
            self.assertEqual(
                canonical_digest_reference(supplied + digest), expected + digest
            )

    def test_tag_only_reference_is_rejected(self):
        with self.assertRaises(ValueError):
            canonical_digest_reference("grafana/loki:latest")

    def test_registry_bytes_decide_digest_not_name(self):
        raw = b'{"schemaVersion":2}'
        digest = "sha256:" + hashlib.sha256(raw).hexdigest()
        self.assertEqual(verified_manifest(raw + b"\n", digest), raw)
        with self.assertRaises(ValueError):
            verified_manifest(raw + b" ", digest)
