"""Offline collector projection and scope checks; no Docker daemon or live work."""

import hashlib
import json
import os
from pathlib import Path
import subprocess
import tempfile
import unittest

ROOT = Path(__file__).absolute().parents[1]
BINARY = ROOT / ".build/resource-observer/debug/comparison-resource-observer"
SOURCE = ROOT / "scripts/resource-observer"


class ResourceObserver(unittest.TestCase):
    def call(self, *args, value=None):
        return subprocess.run(
            [BINARY, *args],
            cwd=ROOT,
            env={
                "PATH": "/usr/bin:/bin",
                "COMPOSE_PROJECT_NAME": "seaweedfs-s3-cluster",
                "DOCKER_HOST": "unix:///private/tmp/seaweedfs-observer-never-a-daemon.sock",
            },
            input=None if value is None else json.dumps(value),
            text=True,
            capture_output=True,
            timeout=15,
        )

    def test_compiled_source_matches_the_tracked_link(self):
        self.assertEqual(
            os.readlink(SOURCE),
            "../../../observability/greptime-victoria/single-node/scripts/resource-observer",
        )
        material = "".join(
            hashlib.sha256((SOURCE / name).read_bytes()).hexdigest()
            for name in (
                "Cargo.toml",
                "Cargo.lock",
                "build.rs",
                "src/main.rs",
                "src/docker.rs",
            )
        )
        result = self.call("--source-sha256")
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(
            result.stdout.strip(), hashlib.sha256(material.encode()).hexdigest()
        )

    def test_legacy_counter_projection_preserves_large_exact_counters_and_absence(self):
        raw = {
            "read": "2026-11-27T13:00:00Z",
            "cpu_stats": {"cpu_usage": {"total_usage": 2**63 + 1}},
            "blkio_stats": {
                "io_service_bytes_recursive": [{"op": "Write", "value": 2**53 + 1}]
            },
        }
        result = self.call("--project-legacy", value={"mode": "counters", "value": raw})
        self.assertEqual(result.returncode, 0, result.stderr)
        expected = {
            key: raw.get(key)
            for key in (
                "read",
                "cpu_stats",
                "memory_stats",
                "blkio_stats",
                "networks",
                "pids_stats",
            )
        }
        self.assertEqual(json.loads(result.stdout), expected)

    def test_scope_refuses_foreign_root_escape_project_and_unknown_target_before_runtime(
        self,
    ):
        cases = [
            ("/foreign", "seaweedfs-s3-cluster", "results/recovery", "verify"),
            (str(ROOT), "foreign", "results/recovery", "verify"),
            (str(ROOT), "seaweedfs-s3-cluster", "../outside", "verify"),
            (str(ROOT), "seaweedfs-s3-cluster", "results/../outside", "verify"),
            (str(ROOT), "seaweedfs-s3-cluster", "results/recovery", "cli"),
        ]
        for root, project, results, target in cases:
            with self.subTest(
                root=root, project=project, results=results, target=target
            ):
                result = self.call("--seaweedfs", root, project, results, "--", target)
                self.assertNotEqual(result.returncode, 0)
                self.assertTrue(
                    any(
                        text in result.stderr
                        for text in (
                            "Expected --seaweedfs",
                            "Unexpected observer project",
                            "owned results",
                            "owned observed Make target",
                        )
                    ),
                    result.stderr,
                )

    def test_owned_scope_reaches_only_the_explicit_missing_unix_endpoint(self):
        import shutil

        with tempfile.TemporaryDirectory() as temporary:
            repository = Path(temporary).resolve()
            example = repository / "seaweedfs/s3-cluster"
            (example / "scripts").mkdir(parents=True)
            (example / "results").mkdir()
            (example / "Makefile").write_text("verify:\n\t@exit 99\n")
            (example / "scripts/control.py").write_text("# owned fixture\n")
            source = (
                repository
                / "observability/greptime-victoria/single-node/scripts/resource-observer"
            )
            source.mkdir(parents=True)
            for name in (
                "Cargo.toml",
                "Cargo.lock",
                "build.rs",
                "src/main.rs",
                "src/docker.rs",
            ):
                target = source / name
                target.parent.mkdir(parents=True, exist_ok=True)
                shutil.copyfile(SOURCE / name, target)
            (example / "scripts/resource-observer").symlink_to(
                "../../../observability/greptime-victoria/single-node/scripts/resource-observer"
            )
            environment = {
                "PATH": "/usr/bin:/bin",
                "DOCKER_HOST": "unix://" + str(repository / "absent.sock"),
                "COMPOSE_PROJECT_NAME": "seaweedfs-custom",
            }
            commands = [
                (target, "results")
                for target in (
                    "docker-up",
                    "up",
                    "test",
                    "verify",
                    "failover",
                    "multipart-failure",
                )
            ]
            commands.append(("verify", str(example / "results")))
            for target, results in commands:
                result = subprocess.run(
                    [
                        BINARY,
                        "--seaweedfs",
                        str(example),
                        "seaweedfs-custom",
                        results,
                        "--",
                        target,
                    ],
                    cwd=example,
                    env=environment,
                    text=True,
                    capture_output=True,
                    timeout=15,
                )
                self.assertNotEqual(result.returncode, 0)
                self.assertIn("No such file", result.stderr)
            self.assertEqual(list((example / "results").iterdir()), [])
            with (source / "src/docker.rs").open("a") as changed:
                changed.write("\n// stale fixture copy\n")
            result = subprocess.run(
                [
                    BINARY,
                    "--seaweedfs",
                    str(example),
                    "seaweedfs-custom",
                    "results",
                    "--",
                    "verify",
                ],
                cwd=example,
                env=environment,
                text=True,
                capture_output=True,
                timeout=15,
            )
            self.assertNotEqual(result.returncode, 0)
            self.assertIn("Stale resource observer", result.stderr)

    def test_make_guards_reject_linked_build_before_running_cargo(self):
        source = (
            (ROOT / "Makefile")
            .read_text()
            .split("# Optional resource observation uses", 1)[1]
        )
        with tempfile.TemporaryDirectory() as temporary:
            repository = Path(temporary).resolve()
            example = repository / "seaweedfs/s3-cluster"
            example.mkdir(parents=True)
            (example / "scripts").mkdir()
            target = (
                repository
                / "observability/greptime-victoria/single-node/scripts/resource-observer"
            )
            target.mkdir(parents=True)
            (example / "scripts/resource-observer").symlink_to(
                "../../../observability/greptime-victoria/single-node/scripts/resource-observer"
            )
            (example / "Makefile").write_text(
                "SHELL := /bin/sh\n# Optional resource observation uses" + source
            )
            marker = repository / "cargo-called"
            cargo = repository / "fake-cargo"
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
            (example / ".build").symlink_to(repository / "foreign-build")
            self.assertNotEqual(
                subprocess.run(command, capture_output=True).returncode, 0
            )
            self.assertFalse(marker.exists())
