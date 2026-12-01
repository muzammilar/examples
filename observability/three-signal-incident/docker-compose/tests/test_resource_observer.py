"""Offline admission and normal command wiring; never contact Docker."""

from pathlib import Path
import subprocess
import tempfile
import unittest

ROOT = Path(__file__).resolve().parents[1]
BINARY = ROOT / ".build/resource-observer/debug/comparison-resource-observer"


class ResourceObserver(unittest.TestCase):
    def test_public_observed_commands_use_local_pinned_collector(self):
        targets = (
            "docker-up",
            "driver-control",
            "resume-control",
            "diagnose-projection",
            "test",
            "correctness",
            "collector-crash",
            "verify-retained",
            "down",
            "resume-experiment",
            "loki-retained-recheck",
            "loki-window-recheck",
        )
        for target in targets:
            with self.subTest(target=target):
                out = subprocess.check_output(
                    ["make", "--no-print-directory", "-n", target], cwd=ROOT, text=True
                )
                self.assertIn('--target-dir ".build/resource-observer"', out)
                self.assertIn('--three-signal "$(pwd -P)" --', out)
                self.assertNotIn("scripts/observe.py", out)

    def test_guard_does_not_accept_overridden_source_or_build(self):
        result = subprocess.run(
            [
                "make",
                "--no-print-directory",
                "guard-resource-observer",
                "OBSERVER_MANIFEST=/foreign/Cargo.toml",
                "OBSERVER_BUILD=/foreign",
            ],
            cwd=ROOT,
            capture_output=True,
            text=True,
        )
        self.assertEqual(result.returncode, 0, result.stderr)
        with tempfile.TemporaryDirectory(dir=ROOT / ".build") as temporary:
            root = Path(temporary)
            (root / "Makefile").write_bytes((ROOT / "Makefile").read_bytes())
            (root / "scripts").symlink_to(ROOT / "scripts", target_is_directory=True)
            result = subprocess.run(
                ["make", "guard-resource-observer"],
                cwd=root,
                capture_output=True,
                text=True,
            )
            self.assertNotEqual(result.returncode, 0)
            self.assertIn("Expected tracked observer source link", result.stderr)
            if BINARY.is_file():
                result = subprocess.run(
                    [str(BINARY), "--three-signal", str(root), "--", "test-case"],
                    cwd=root,
                    env={"DOCKER_HOST": "https://foreign.invalid"},
                    capture_output=True,
                    text=True,
                )
                self.assertNotEqual(result.returncode, 0)
                self.assertIn("Linked observer", result.stderr)

    @unittest.skipUnless(BINARY.is_file(), "Build local observer first")
    def test_wrong_root_and_scope_refuse_before_endpoint_discovery(self):
        for args in (
            ["--three-signal", "/foreign", "--", "test-case"],
            ["--three-signal", str(ROOT), "--", "docker-down"],
        ):
            result = subprocess.run(
                [str(BINARY), *args],
                cwd=ROOT,
                env={"DOCKER_HOST": "https://foreign.invalid"},
                capture_output=True,
                text=True,
            )
            self.assertNotEqual(result.returncode, 0)
            self.assertNotIn("endpoint", result.stderr.lower())
            self.assertIn("Expected", result.stderr)
