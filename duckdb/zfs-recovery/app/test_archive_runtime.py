"""Offline controller transport tests; no guest, root install or SSH is run."""

import hashlib
import io
import json
import os
from pathlib import Path
import subprocess
import tarfile
import tempfile
import types
import unittest
from unittest.mock import Mock, patch

import history
from test_archive_native import descriptor, load


REAL_FSTAT = os.fstat


def trusted_fstat(descriptor):
    # Content/transport fixtures emulate root-owned image files without privilege.
    fields = list(REAL_FSTAT(descriptor))
    fields[4] = 0
    return os.stat_result(fields)


class RuntimePreparation(unittest.TestCase):
    def setup_bundle(self, root):
        bundle = root / "bundle"
        bundle.mkdir()
        pins = descriptor()
        payload = b"offline bounded archive fixture"
        pins["manifest"]["runtime_tar_sha256"] = hashlib.sha256(payload).hexdigest()
        values = {
            "manifest.json": json.dumps(pins["manifest"]).encode(),
            "runtime.tar.gz": payload,
            "runtime-closure.txt": (
                "\n".join(pins["manifest"]["runtime_closure"]) + "\n"
            ).encode(),
            "runtime.sha256": (
                pins["manifest"]["runtime_tar_sha256"] + "  runtime.tar.gz\n"
            ).encode(),
            "install-runtime.sh": b"#!/bin/bash\n# Never executed in this test.\n",
        }
        for name, value in values.items():
            (bundle / name).write_bytes(value)
        return bundle, pins, values

    def controller(self, bundle, pins):
        lab = types.SimpleNamespace(
            duckdb=types.SimpleNamespace(__version__="1.5.5"),
            ssh=Mock(return_value=pins["guest_boot_id"]),
            ssh_args=Mock(
                side_effect=lambda node, command: ["ssh-control", node, command]
            ),
        )
        native = load("archive_native", lab, history)
        with patch.dict("sys.modules", {"archive_native": native}):
            control = load("archive_runtime", lab, history)
        control.BUNDLE = bundle
        return control, lab, native

    def test_streamed_upload_is_fenced_pinned_and_always_verified(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory).resolve()
            bundle, pins, values = self.setup_bundle(root)
            control, lab, native = self.controller(bundle, pins)

            def execute(argv, *, stdin, stdout, stderr, timeout):
                with tarfile.open(
                    fileobj=io.BytesIO(stdin.read()), mode="r:"
                ) as transport:
                    self.assertEqual(set(transport.getnames()), set(values))
                    for member in transport:
                        self.assertTrue(member.isfile())
                        self.assertEqual(
                            transport.extractfile(member).read(), values[member.name]
                        )
                stdout.write(
                    b"guest-package-identity 10:20\nVerified retained guest archive runtime\n"
                )
                self.assertEqual(timeout, 600)
                return subprocess.CompletedProcess(argv, 0)

            with patch.object(control, "root_owned"), patch.object(
                control.os, "fstat", trusted_fstat
            ), patch.object(control.subprocess, "run", side_effect=execute):
                runtime = control.prepare(root)
            command = lab.ssh_args.call_args.args[1]
            self.assertTrue(command.startswith(native.fence_command(runtime)))
            self.assertNotIn("/tmp", command)
            self.assertIn("mkdir -m 0700 /var/lib/ducklab-archive-package-", command)
            self.assertIn("if ! test -e /nix && ! test -L /nix; then", command)
            self.assertIn("--verify", command.splitlines()[-1])
            parsed = subprocess.run(
                ["bash", "-n"], input=command, text=True, capture_output=True
            )
            self.assertEqual(parsed.returncode, 0, parsed.stderr)
            self.assertEqual(runtime["manifest"], pins["manifest"])
            self.assertEqual(runtime["guest_boot_id"], pins["guest_boot_id"])
            self.assertEqual(
                runtime["preparation"]["artifact_sha256"],
                {n: hashlib.sha256(b).hexdigest() for n, b in values.items()},
            )
            self.assertEqual(len(list(root.glob("*-started.json"))), 1)
            self.assertEqual(len(list(root.glob("*-verified.json"))), 1)
            self.assertFalse(list(root.glob("*-failure.json")))
            self.assertEqual(len(list(root.glob("*-cleanup.json"))), 1)
            cleanup = lab.ssh.call_args.args[1]
            self.assertTrue(cleanup.startswith(native.fence_command(runtime)))
            self.assertIn("stat -c '%d:%i'", cleanup)
            self.assertIn(" = 10:20", cleanup)
            self.assertNotIn("rm -r", cleanup)
            self.assertNotIn("/nix", cleanup)
            self.assertIn(
                "rmdir -- " + runtime["preparation"]["guest_package"], cleanup
            )
            checked = subprocess.run(
                ["bash", "-n"], input=cleanup, text=True, capture_output=True
            )
            self.assertEqual(checked.returncode, 0, checked.stderr)

    def test_remote_failure_keeps_raw_logs_and_never_claims_verified(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory).resolve()
            bundle, pins, _ = self.setup_bundle(root)
            control, lab, _ = self.controller(bundle, pins)

            def refused(argv, *, stdin, stdout, stderr, timeout):
                stdout.write(b"partial remote progress\n")
                stderr.write(b"unowned runtime refused\n")
                return subprocess.CompletedProcess(argv, 1)

            with patch.object(control, "root_owned"), patch.object(
                control.os, "fstat", trusted_fstat
            ), patch.object(control.subprocess, "run", side_effect=refused):
                with self.assertRaisesRegex(RuntimeError, "preparation failed"):
                    control.prepare(root)
            self.assertEqual(
                next(root.glob("*.stdout")).read_bytes(), b"partial remote progress\n"
            )
            self.assertEqual(
                next(root.glob("*.stderr")).read_bytes(), b"unowned runtime refused\n"
            )
            self.assertEqual(len(list(root.glob("*-started.json"))), 1)
            self.assertEqual(len(list(root.glob("*-failure.json"))), 1)
            self.assertFalse(list(root.glob("*-verified.json")))
            self.assertEqual(lab.ssh.call_count, 1)

    def test_timeout_retains_partial_logs_without_cleanup(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory).resolve()
            bundle, pins, _ = self.setup_bundle(root)
            control, lab, _ = self.controller(bundle, pins)

            def timeout(argv, *, stdin, stdout, stderr, timeout):
                stdout.write(b"partial upload\n")
                stderr.write(b"timed out\n")
                raise subprocess.TimeoutExpired(argv, timeout)

            with patch.object(control, "root_owned"), patch.object(
                control.os, "fstat", trusted_fstat
            ), patch.object(control.subprocess, "run", side_effect=timeout):
                with self.assertRaises(subprocess.TimeoutExpired):
                    control.prepare(root)
            self.assertEqual(
                next(root.glob("*.stdout")).read_bytes(), b"partial upload\n"
            )
            self.assertEqual(next(root.glob("*.stderr")).read_bytes(), b"timed out\n")
            self.assertEqual(len(list(root.glob("*-failure.json"))), 1)
            self.assertFalse(list(root.glob("*-verified.json")))
            self.assertFalse(list(root.glob("*-cleanup.json")))
            self.assertEqual(lab.ssh.call_count, 1)
            with self.assertRaises(ValueError):
                control.remove_upload(pins, "/nix", "10:20", {})
            with self.assertRaises(ValueError):
                control.remove_upload(
                    pins, "/var/lib/ducklab-archive-package-" + "a" * 32, "bad", {}
                )
            self.assertEqual(lab.ssh.call_count, 1)

    def test_nonregular_and_oversized_inputs_fail_before_remote_access(self):
        for kind in ("fifo", "oversized"):
            with self.subTest(kind=kind), tempfile.TemporaryDirectory() as directory:
                root = Path(directory).resolve()
                bundle, pins, _ = self.setup_bundle(root)
                control, lab, _ = self.controller(bundle, pins)
                payload = bundle / "runtime.tar.gz"
                payload.unlink()
                if kind == "fifo":
                    os.mkfifo(payload)
                else:
                    with payload.open("wb") as stream:
                        stream.truncate(128 * 1024 * 1024 + 1)
                with patch.object(control, "root_owned"), patch.object(
                    control.os, "fstat", trusted_fstat
                ):
                    with self.assertRaisesRegex(RuntimeError, "nonregular|128 MiB"):
                        control.prepare(root)
                lab.ssh.assert_not_called()
                self.assertEqual(len(list(root.glob("*-failure.json"))), 1)
