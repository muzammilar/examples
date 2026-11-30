from pathlib import Path
import runpy
import sys
import tempfile
import unittest
from unittest.mock import patch

import storage_evidence


class StorageCheckAdmission(unittest.TestCase):
    def test_both_controllers_refuse_missing_storage_checker_before_commands(self):
        scripts = Path(storage_evidence.__file__).parent
        for script, mode in (
            ("fault.py", "wal-disk"),
            ("dependency_fault.py", "pageserver-cache"),
        ):
            with (
                self.subTest(script=script),
                patch.object(sys, "argv", [script, mode]),
                patch.dict("os.environ"),
                patch(
                    "production_observations.require_reporter",
                    return_value="phase-checker",
                ),
                patch.object(
                    storage_evidence, "BINARY", scripts / "missing-storage-checker"
                ),
                patch(
                    "subprocess.run", side_effect=AssertionError("unexpected command")
                ),
                self.assertRaisesRegex(RuntimeError, "make build-storage-evidence"),
            ):
                runpy.run_path(str(scripts / script), run_name="__main__")

    def test_a_different_binary_cannot_replace_the_admitted_checker(self):
        checker = storage_evidence.StorageEvidence()
        with tempfile.TemporaryDirectory() as temporary:
            program = Path(temporary).resolve() / "neon-storage-evidence"
            program.write_text("#!/bin/sh\nexit 0\n")
            program.chmod(0o700)
            with (
                patch.object(storage_evidence, "BINARY", program),
                patch(
                    "subprocess.run",
                    side_effect=AssertionError("replacement was executed"),
                ),
                self.assertRaisesRegex(RuntimeError, "storage checker changed"),
            ):
                checker.check("wal-ready", status={}, cutoff="0/1")
