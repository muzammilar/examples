import os
from pathlib import Path
import runpy
import sys
import unittest
from unittest.mock import patch

import storage_evidence


class ComposeStorageEvidence(unittest.TestCase):
    def test_missing_storage_checker_prevents_fault_calls(self):
        script = Path(storage_evidence.__file__).with_name("fault.py")
        with (
            patch.object(sys, "argv", [str(script), "process"]),
            patch.dict(os.environ, {"COMPOSE_PROJECT_NAME": "neon-branching"}),
            patch("production_observations.require_reporter", return_value="pin"),
            patch.object(
                storage_evidence, "BINARY", script.with_name("missing-storage-evidence")
            ),
            patch("subprocess.run", side_effect=AssertionError("unexpected command")),
            self.assertRaisesRegex(RuntimeError, "make build-storage-evidence"),
        ):
            runpy.run_path(str(script), run_name="__main__")

    def test_wal_barrier_requires_exact_safekeeper_progress(self):
        evidence = storage_evidence.StorageEvidence()
        cutoff = evidence.check(
            "freeze", ack_lsns=["FFFFFFFF/FFFFFFFE", "FFFFFFFF/FFFFFFFF"]
        )
        status = {
            role: {"flush_lsn": cutoff, "commit_lsn": cutoff}
            for role in ("sk0", "sk1", "sk2")
        }
        self.assertTrue(evidence.check("wal-ready", cutoff=cutoff, status=status))
        status["sk1"]["commit_lsn"] = "FFFFFFFF/FFFFFFFE"
        self.assertFalse(evidence.check("wal-ready", cutoff=cutoff, status=status))
        status["foreign"] = status.pop("sk1")
        with self.assertRaisesRegex(RuntimeError, "unexpected safekeeper"):
            evidence.check("wal-ready", cutoff=cutoff, status=status)


if __name__ == "__main__":
    unittest.main()
