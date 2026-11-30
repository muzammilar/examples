"""Frozen independent Python parser outputs; no uv, Docker or broker access."""

import hashlib
import json
from pathlib import Path
import subprocess
import tempfile
import unittest
from unittest.mock import patch

import inspect_compression
import retained_history

ROOT = Path(__file__).resolve().parents[1]
FIXTURES = Path(__file__).parent / "fixtures/compression-batches.json"


class Compression(unittest.TestCase):
    def test_independent_batch_formats_and_corruption(self):
        cases = json.loads(FIXTURES.read_text())
        with tempfile.TemporaryDirectory() as directory:
            path = Path(directory).resolve() / "copied.log"
            for name, case in cases.items():
                with self.subTest(name=name):
                    path.write_bytes(bytes.fromhex(case["hex"]))
                    if "expected" in case:
                        result = inspect_compression.inspect(path)
                        self.assertEqual(result, case["expected"])
                        for group in result.values():
                            self.assertIs(type(group["records"]), int)
                    else:
                        with self.assertRaises(RuntimeError):
                            inspect_compression.inspect(path)

    def test_full_request_is_atomic_and_explicit_paths_are_required(self):
        cases = json.loads(FIXTURES.read_text())
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory).resolve()
            path = root / "copy with spaces.log"
            path.write_bytes(bytes.fromhex(cases["mixed"]["hex"]))
            self.assertEqual(inspect_compression.inspect(path), cases["mixed"]["expected"])
            bad = root / "bad.log"
            bad.write_bytes(b"bad")
            with self.assertRaises(RuntimeError):
                retained_history.compression([path, bad])
            alias = str(root) + "/./" + path.name
            for paths in (
                [], [path, path], [path, alias], [root / "missing"], [str(path) + "\0tail"]
            ):
                with self.subTest(paths=paths), self.assertRaises(RuntimeError):
                    retained_history.compression(paths)
            link = root / "link"
            link.symlink_to(path)
            with self.assertRaises(RuntimeError):
                inspect_compression.inspect(link)
            (root / "directory").symlink_to(root, target_is_directory=True)
            with self.assertRaises(RuntimeError):
                inspect_compression.inspect(root / "directory" / path.name)

    def test_missing_and_stale_tooling_fail_before_opening_segments(self):
        with patch.object(retained_history, "BINARY", ROOT / ".build/missing-compression-tool"):
            with self.assertRaisesRegex(RuntimeError, "Missing or linked"):
                inspect_compression.inspect("not-opened.log")
        with tempfile.TemporaryDirectory() as directory:
            fake = Path(directory).resolve() / "stale"
            fake.write_text("#!/bin/sh\necho stale\n")
            fake.chmod(0o700)
            with patch.object(retained_history, "BINARY", fake):
                with self.assertRaisesRegex(RuntimeError, "stale"):
                    inspect_compression.inspect("not-opened.log")

    def test_retained_binary_segments_and_original_reports_are_unchanged(self):
        freeze = ROOT / ".build/compression-baseline/freeze.json"
        if not freeze.exists():
            self.skipTest("Ignored original binary-segment freeze unavailable")
        cases = json.loads(freeze.read_text())["cases"]
        self.assertEqual(len(cases), 24)
        for path, case in cases.items():
            with self.subTest(path=path):
                target = ROOT / path
                self.assertEqual(inspect_compression.inspect(target), case["expected"])
                self.assertEqual(hashlib.sha256(target.read_bytes()).hexdigest(), case["sha256"])
        # The archived cohort moved to archives/<owner>; compare declared names
        # through its retained copy manifest, without rewriting historic paths.
        for parent in {Path(path).parent.parent for path in cases}:
            old = json.loads((ROOT / parent / "compression.json").read_text())
            for declared, expected in old.items():
                path = ROOT / parent / "compression-copies" / Path(declared).name
                self.assertEqual(inspect_compression.inspect(path), expected)

    def test_command_does_not_publish_partial_output(self):
        completed = subprocess.run(
            [str(retained_history.BINARY), "--compression"],
            input=json.dumps({"paths": ["missing.log"]}),
            text=True, capture_output=True, env={}, timeout=10,
        )
        self.assertNotEqual(completed.returncode, 0)
        self.assertEqual(completed.stdout, "")
