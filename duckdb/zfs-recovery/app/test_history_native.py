"""Offline native adapter controls; no database, guest or Docker access."""

import json
import os
from pathlib import Path
import shutil
import tempfile
from types import SimpleNamespace
import unittest
from unittest.mock import patch

import history
import history_native as native


class NativeHistoryTests(unittest.TestCase):
    def setUp(self):
        self.addCleanup(setattr, native, "_PIN", native._PIN)
        native._PIN = None

    def test_explicit_mode_and_real_compiled_identity(self):
        with patch.dict(os.environ, {"HISTORY_RUNTIME": "python"}):
            self.assertIsNone(history.runtime_proof())
        with patch.dict(os.environ, {"HISTORY_RUNTIME": "cpp"}):
            receipt = history.runtime_proof()
            self.assertEqual(receipt["mode"], "cpp")
            for key in ("binary_sha256", "source_sha256", "adapter_sha256"):
                self.assertRegex(receipt[key], "^[0-9a-f]{64}$")
        with patch.dict(os.environ, {"HISTORY_RUNTIME": "other"}):
            with self.assertRaisesRegex(ValueError, "HISTORY_RUNTIME"):
                history.native_enabled()

    def test_source_changed_with_same_mtime_and_linked_binary_refuse(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory).resolve()
            for name in native.SOURCES:
                target = root / "recovery-audit" / name
                target.parent.mkdir(parents=True, exist_ok=True)
                shutil.copyfile(native.ROOT / "recovery-audit" / name, target)
            binary = root / ".build/recovery-audit/ducklab-history"
            binary.parent.mkdir(parents=True)
            shutil.copyfile(native.identity()[0], binary)
            binary.chmod(0o700)
            source = root / "recovery-audit/history.cpp"
            metadata = source.stat()
            source.write_bytes(source.read_bytes() + b"\n// altered source\n")
            os.utime(source, ns=(metadata.st_atime_ns, metadata.st_mtime_ns))
            with patch.object(native, "ROOT", root):
                with self.assertRaisesRegex(RuntimeError, "stale"):
                    native.preflight()
                binary.rename(binary.with_suffix(".original"))
                binary.symlink_to(binary.with_suffix(".original"))
                with self.assertRaisesRegex(RuntimeError, "linked"):
                    native.identity()

    def test_invocation_is_bounded_isolated_and_pinned_across_calls(self):
        identity = (Path("/owned/native"), "a" * 64, "b" * 64)
        with patch.object(native, "preflight", return_value=identity), patch.object(
            native, "identity", return_value=identity
        ), patch.object(
            native.subprocess,
            "run",
            return_value=SimpleNamespace(returncode=0, stdout='{"ok":true}', stderr=""),
        ) as run:
            self.assertEqual(
                native.invoke(
                    "reconcile-request", "csv", "history", request={"rows": 2}
                ),
                {"ok": True},
            )
            self.assertEqual(
                run.call_args.args[0],
                ["/owned/native", "reconcile-request", "csv", "history"],
            )
            self.assertEqual(run.call_args.kwargs["env"], {})
            self.assertEqual(run.call_args.kwargs["timeout"], 900)
            self.assertEqual(json.loads(run.call_args.kwargs["input"]), {"rows": 2})
        changed = (*identity[:2], "c" * 64)
        with patch.object(native, "identity", return_value=changed):
            native._PIN = identity
            with self.assertRaisesRegex(RuntimeError, "during this controller run"):
                native.preflight()

    def test_failed_or_oversized_response_is_never_a_proof(self):
        identity = (Path("/owned/native"), "a" * 64, "b" * 64)
        for result, error in (
            (
                SimpleNamespace(
                    returncode=1, stdout='{"passed":true}', stderr="rejected"
                ),
                "rejected",
            ),
            (
                SimpleNamespace(
                    returncode=0, stdout=" " * (native.LIMIT + 1), stderr=""
                ),
                "exceeds",
            ),
        ):
            with self.subTest(error=error), patch.object(
                native, "preflight", return_value=identity
            ), patch.object(native, "identity", return_value=identity), patch.object(
                native.subprocess, "run", return_value=result
            ):
                with self.assertRaisesRegex(RuntimeError, error):
                    native.invoke("operation")
