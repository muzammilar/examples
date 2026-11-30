"""Exercise shell preflights without invoking Docker, Cargo or any lab service."""

import os
from pathlib import Path
import shutil
import subprocess
import tempfile
import unittest

ROOT = Path(__file__).resolve().parents[1]


class RustPreflightTests(unittest.TestCase):
    def setUp(self):
        parent = ROOT / ".build/rust-preflight-tests"
        if any(path.is_symlink() for path in (ROOT / ".build", parent)):
            raise RuntimeError("refusing linked preflight fixture parent")
        parent.mkdir(parents=True, exist_ok=True)
        if parent.resolve() != ROOT / ".build/rust-preflight-tests":
            raise RuntimeError("preflight fixture escaped owned build space")
        temporary = tempfile.TemporaryDirectory(dir=parent)
        self.addCleanup(temporary.cleanup)
        self.base = Path(temporary.name)
        self.root = self.base / "example"
        scripts = self.root / "scripts"
        scripts.mkdir(parents=True)
        shutil.copyfile(
            ROOT / "scripts/rust_correctness.sh", scripts / "rust_correctness.sh"
        )
        (scripts / "prepare_rust_workload.sh").write_text(
            '#!/bin/sh\n: > "$(dirname "$0")/../prepare-was-called"\nexit 77\n'
        )
        self.tools = self.base / "bin"
        self.tools.mkdir()
        (self.tools / "python3").write_text(
            '#!/bin/sh\n[ "$1" = -I ] && [ "$2" = -S ] && [ "$3" = -c ] || exit 92\n'
            'exit "${FIXTURE_PYTHON_STATUS:-0}"\n'
        )
        (self.tools / "docker").write_text(
            '#!/bin/sh\n: > "$FIXTURE_DOCKER_MARKER"\nexit 93\n'
        )
        for path in self.tools.iterdir():
            path.chmod(0o755)
        self.outside = self.base / "outside"
        self.outside.mkdir()
        self.sentinel = self.outside / "keep"
        self.sentinel.write_bytes(b"preserve external fixture bytes\n")
        self.environment = dict(
            os.environ,
            PATH=str(self.tools) + os.pathsep + "/usr/bin:/bin",
            COMPOSE_PROJECT_NAME="garage-s3-cluster",
            RUST_DOCKER_HOST="unix:///fixture.sock",
            RUST_RESULTS_DIR="results/rust-correctness-preflight",
            FIXTURE_DOCKER_MARKER=str(self.base / "docker-was-called"),
        )

    def run_wrapper(self, python_status=0):
        result = subprocess.run(
            ["sh", str(self.root / "scripts/rust_correctness.sh")],
            env=dict(self.environment, FIXTURE_PYTHON_STATUS=str(python_status)),
            text=True,
            capture_output=True,
            timeout=5,
        )
        self.assertFalse((self.base / "docker-was-called").exists())
        self.assertEqual(
            self.sentinel.read_bytes(), b"preserve external fixture bytes\n"
        )
        return result

    def assert_rejected_before_writes(self, message, python_status=0):
        result = self.run_wrapper(python_status)
        self.assertNotEqual(result.returncode, 0)
        self.assertIn(message, result.stderr)
        self.assertFalse((self.root / "prepare-was-called").exists())
        self.assertFalse((self.root / "results").exists())
        self.assertFalse((self.root / ".build").exists())

    def test_older_python_rejected_before_writes(self):
        self.assert_rejected_before_writes("Python 3.11+", python_status=1)

    def test_absent_generated_state_reaches_prepare_only(self):
        result = self.run_wrapper()
        self.assertEqual(result.returncode, 77, result.stderr)
        self.assertTrue((self.root / "prepare-was-called").exists())
        self.assertFalse((self.root / "config/generated").exists())

    def test_empty_generated_directory_is_preserved(self):
        (self.root / "config/generated").mkdir(parents=True)
        self.assert_rejected_before_writes("config/generated to be absent")
        self.assertEqual(list((self.root / "config/generated").iterdir()), [])

    def test_linked_generated_file_is_preserved(self):
        generated = self.root / "config/generated"
        generated.mkdir(parents=True)
        (generated / "garage0.toml").symlink_to(self.sentinel)
        self.assert_rejected_before_writes("config/generated to be absent")
        self.assertTrue((generated / "garage0.toml").is_symlink())

    def test_linked_generated_directory_is_preserved(self):
        (self.root / "config").mkdir()
        (self.root / "config/generated").symlink_to(
            self.outside, target_is_directory=True
        )
        self.assert_rejected_before_writes("symlinked Garage configuration")

    def test_broken_generated_link_is_preserved(self):
        (self.root / "config").mkdir()
        (self.root / "config/generated").symlink_to(self.outside / "missing")
        self.assert_rejected_before_writes("symlinked Garage configuration")

    def test_generated_file_is_preserved(self):
        (self.root / "config").mkdir()
        (self.root / "config/generated").write_bytes(b"retain prior partial state\n")
        self.assert_rejected_before_writes("config/generated to be absent")
        self.assertEqual(
            (self.root / "config/generated").read_bytes(),
            b"retain prior partial state\n",
        )


if __name__ == "__main__":
    unittest.main()
