"""Owned observer scope and pure projection; no listener, Docker or guest calls."""

import hashlib
import json
import os
from pathlib import Path
import shutil
import subprocess
import tempfile
import unittest

ROOT = Path(__file__).absolute().parents[1]
SOURCE = ROOT / "scripts/resource-observer"
BINARY = ROOT / ".build/resource-observer/debug/comparison-resource-observer"
INPUTS = ("Cargo.toml", "Cargo.lock", "build.rs", "src/main.rs", "src/docker.rs")
ENV = {
    "PATH": "/usr/bin:/bin",
    "COMPOSE_PROJECT_NAME": "ceph-filesystem-ha",
    "DOCKER_HOST": "unix:///private/tmp/ceph-observer-never-a-daemon.sock",
}


class Observer(unittest.TestCase):
    def call(self, *args, cwd=ROOT, env=None, value=None):
        return subprocess.run(
            [BINARY, *map(str, args)],
            cwd=cwd,
            env=ENV if env is None else env,
            input=None if value is None else json.dumps(value),
            text=True,
            capture_output=True,
            timeout=15,
        )

    def test_compiled_identity_and_original_counter_projection(self):
        material = "".join(
            hashlib.sha256((SOURCE / p).read_bytes()).hexdigest() for p in INPUTS
        )
        self.assertEqual(
            os.readlink(SOURCE),
            "../../../observability/greptime-victoria/single-node/scripts/resource-observer",
        )
        result = self.call("--source-sha256")
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(
            result.stdout.strip(), hashlib.sha256(material.encode()).hexdigest()
        )
        raw = {
            "read": "2026-11-01T00:00:00.000000001Z",
            "cpu_stats": {"cpu_usage": {"total_usage": 2**63 + 1}},
        }
        result = self.call("--project-legacy", value={"mode": "counters", "value": raw})
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(
            json.loads(result.stdout),
            {
                key: raw.get(key)
                for key in (
                    "read",
                    "cpu_stats",
                    "memory_stats",
                    "blkio_stats",
                    "networks",
                    "pids_stats",
                )
            },
        )

    def test_foreign_scope_and_non_make_target_refuse(self):
        for root, target in (("/foreign", "verify"), (ROOT, "cli"), (ROOT, "unknown")):
            result = self.call("--cephfs", root, "--", target)
            self.assertNotEqual(result.returncode, 0)
            self.assertTrue(
                any(
                    t in result.stderr
                    for t in ("Expected --cephfs", "owned observed Make target")
                ),
                result.stderr,
            )
        result = self.call(
            "--cephfs",
            ROOT,
            "--",
            "verify",
            env={**ENV, "COMPOSE_PROJECT_NAME": "foreign"},
        )
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("Unexpected observer project", result.stderr)

    def test_owned_checkout_reaches_only_missing_endpoint_and_stale_source_refuses(
        self,
    ):
        with tempfile.TemporaryDirectory(dir=ROOT / ".build") as temporary:
            repo = Path(temporary)
            example = repo / "ceph/filesystem-ha"
            (example / "scripts").mkdir(parents=True)
            (example / "results").mkdir()
            (example / "scripts/guard.py").write_text("# owned fixture\n")
            (example / "Makefile").write_text("verify:\n\t@exit 99\n")
            source = (
                repo
                / "observability/greptime-victoria/single-node/scripts/resource-observer"
            )
            for name in INPUTS:
                p = source / name
                p.parent.mkdir(parents=True, exist_ok=True)
                shutil.copyfile(SOURCE / name, p)
            (example / "scripts/resource-observer").symlink_to(os.readlink(SOURCE))
            result = self.call("--cephfs", example, "--", "verify", cwd=example)
            self.assertNotEqual(result.returncode, 0)
            self.assertIn("No such file", result.stderr)
            self.assertEqual(list((example / "results").iterdir()), [])
            with (source / "src/docker.rs").open("a") as out:
                out.write("\n// stale fixture\n")
            result = self.call("--cephfs", example, "--", "verify", cwd=example)
            self.assertNotEqual(result.returncode, 0)
            self.assertIn("Stale resource observer", result.stderr)

    def test_make_owned_build_guard_precedes_cargo(self):
        fragment = (
            (ROOT / "Makefile").read_text().split("# Optional host observation;", 1)[1]
        )
        with tempfile.TemporaryDirectory(dir=ROOT / ".build") as temporary:
            repo = Path(temporary)
            example = repo / "ceph/filesystem-ha"
            (example / "scripts").mkdir(parents=True)
            source = (
                repo
                / "observability/greptime-victoria/single-node/scripts/resource-observer"
            )
            source.mkdir(parents=True)
            (example / "scripts/resource-observer").symlink_to(os.readlink(SOURCE))
            (example / "Makefile").write_text(
                "SHELL := /bin/sh\n# Optional host observation;" + fragment
            )
            marker = repo / "called"
            cargo = repo / "cargo"
            cargo.write_text("#!/bin/sh\ntouch '" + str(marker) + "'\n")
            cargo.chmod(0o700)
            command = [
                "/usr/bin/make",
                "-C",
                str(example),
                "build-resource-observer",
                "CARGO=" + str(cargo),
            ]
            self.assertEqual(subprocess.run(command, capture_output=True).returncode, 0)
            self.assertTrue(marker.exists())
            marker.unlink()
            (example / ".build").symlink_to(repo / "foreign")
            self.assertNotEqual(
                subprocess.run(command, capture_output=True).returncode, 0
            )
            self.assertFalse(marker.exists())


if __name__ == "__main__":
    unittest.main()
