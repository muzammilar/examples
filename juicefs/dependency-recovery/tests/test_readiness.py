"""Cold mount retries may only follow an explicitly classified I/O failure."""

from pathlib import Path
import json
import sys
import tempfile
import unittest
from unittest.mock import patch

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "scripts"))
from control import mount_ready, recovered_cold_read
import control


class ColdRecovery(unittest.TestCase):
    def test_filesystem_type_is_an_exact_mount_observation(self):
        with patch(
            "lab.compose", side_effect=["fuse.juicefs\n", "fuse.juicefs-other\n"]
        ):
            self.assertTrue(mount_ready("cold-reader"))
            self.assertFalse(mount_ready("cold-reader"))

    def test_body_failure_aborts_without_retry(self):
        fixture = {"runs": ["baseline"]}
        with (
            patch("lab.Workload") as workload,
            patch("control.check_cold_reader", side_effect=ValueError("wrong body")),
        ):
            with self.assertRaisesRegex(AssertionError, "wrong body"):
                recovered_cold_read(Path("unused"), fixture)
            workload.assert_called_once()

    def test_classified_transient_incident_retries_once(self):
        fixture = {"runs": ["baseline"]}
        verified = [{"event": "verified"}]
        with (
            patch("lab.Workload") as workload,
            patch("lab.time.sleep"),
            patch(
                "control.check_cold_reader", side_effect=[([], False), (verified, True)]
            ),
        ):
            self.assertEqual(recovered_cold_read(Path("unused"), fixture), verified)
            self.assertEqual(workload.call_count, 2)


class TeardownFencing(unittest.TestCase):
    def test_repeat_down_retains_an_exact_current_fence(self):
        with tempfile.TemporaryDirectory() as directory:
            state = Path(directory) / "fixture.json"
            fixture = {"fenced_and_verified": "sealed"}
            state.write_text(json.dumps(fixture))
            with (
                patch.object(control, "STATE", state),
                patch("control.require_fence") as fence,
                patch("control.verify") as verify,
            ):
                control.main("down", state.parent)
                fence.assert_called_once_with(fixture)
                verify.assert_not_called()
            self.assertEqual(json.loads(state.read_text()), fixture)

    def test_restart_revokes_old_receipt_before_starting_any_service(self):
        with tempfile.TemporaryDirectory() as directory:
            state = Path(directory) / "fixture.json"
            state.write_text(
                json.dumps({"uuid": "kept", "runs": [], "fenced_and_verified": "old"})
            )

            def start(*args):
                self.assertNotIn("fenced_and_verified", json.loads(state.read_text()))
                raise RuntimeError("test stops here")

            with (
                patch.object(control, "STATE", state),
                patch("lab.compose", side_effect=start),
                self.assertRaisesRegex(RuntimeError, "test stops here"),
            ):
                control.main("up", state.parent)

    def test_cleanup_compares_current_journals_and_stopped_roster(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory).resolve()
            receipt = root / "results" / "down"
            receipt.mkdir(parents=True)
            journals = receipt.parent / "journals"
            journals.mkdir()
            journal = journals / "workload.jsonl"
            journal.write_text('{"ack":true}\n')
            stopped = [
                {
                    "role": "metadata",
                    "finished_at": "old",
                    "running": False,
                    "exit_code": 0,
                    "oom": False,
                }
            ]
            fixture = {"id": "current", "fenced_and_verified": str(receipt)}
            with (
                patch("lab.ROOT", root),
                patch("control.stopped_state", return_value=stopped) as state,
            ):
                control.lab.save(
                    receipt / "witness-sha256.json", control.journal_digests()
                )
                control.lab.save(receipt / "stopped-state.json", stopped)
                control.lab.save(
                    receipt / "status.json", {"name": "down", "passed": True}
                )
                control.lab.save(receipt / "fixture.json", {"id": "current"})
                control.require_fence(fixture)
                with self.assertRaisesRegex(
                    ValueError, "Invalid owned teardown receipt"
                ):
                    control.require_fence(fixture | {"id": "different"})
                state.return_value = [stopped[0] | {"finished_at": "later"}]
                with self.assertRaisesRegex(ValueError, "proof is stale"):
                    control.require_fence(fixture)
                state.return_value = stopped
                journal.write_text('{"ack":true,"new":true}\n')
                with self.assertRaisesRegex(ValueError, "proof is stale"):
                    control.require_fence(fixture)
                control.lab.save(receipt / "stopped-state.json", None)
                with self.assertRaisesRegex(ValueError, "shutdown was not clean"):
                    control.require_fence(fixture)

    def test_linked_journal_directory_is_rejected(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory).resolve()
            (root / "results").mkdir()
            (root / "alternate").mkdir()
            (root / "results/journals").symlink_to(root / "alternate")
            with (
                patch("lab.ROOT", root),
                self.assertRaisesRegex(ValueError, "journal directory"),
            ):
                control.journal_digests()

    def test_completed_deletion_can_finalize_after_an_interrupted_receipt(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            state = root / "fixture.json"
            fixture = {"id": "retained", "fenced_and_verified": "sealed"}
            state.write_text(json.dumps(fixture))
            empty = {"container": [], "network": [], "volume": []}
            with (
                patch.object(control, "STATE", state),
                patch.object(
                    control, "read_fence", return_value=[{"role": "metadata"}]
                ),
                patch.object(control, "owned_remnants", return_value=empty),
                patch("lab.compose") as compose,
            ):
                control.main("docker-down", root)
                compose.assert_not_called()
            self.assertEqual(
                json.loads((root / "retired-fixture.json").read_text()), fixture
            )
            self.assertFalse(state.exists())
