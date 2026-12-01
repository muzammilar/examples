"""Preservation must fail closed on changed evidence and unknown runtime state."""

import json
import os
from pathlib import Path
import tempfile
import unittest
import uuid
from unittest.mock import patch

import failed_preservation as preservation


class FailedPreservation(unittest.TestCase):
    def test_shared_source_links_require_a_tracked_target_inside_the_repository(self):
        with tempfile.TemporaryDirectory() as directory:
            temporary = Path(directory).resolve()
            repository = temporary / "repository"
            root = repository / "iceberg" / "multi-system"
            root.mkdir(parents=True)
            target = repository / "compactor.py"
            target.write_text("tracked source")
            (root / "shared.py").symlink_to(target)
            outside = temporary / "outside.py"
            outside.write_text("outside repository")
            (root / "outside.py").symlink_to(outside)
            with (
                patch.object(preservation.control, "ROOT", root),
                patch.object(
                    preservation.control, "call", return_value="compactor.py"
                ) as call,
            ):
                self.assertEqual(preservation.controller_source("shared.py"), target)
                call.assert_called_once()
                call.side_effect = RuntimeError("untracked target")
                with self.assertRaisesRegex(RuntimeError, "untracked target"):
                    preservation.controller_source("shared.py")
                with self.assertRaisesRegex(RuntimeError, "escaped owned directory"):
                    preservation.controller_source("outside.py")

    def test_newer_incomplete_receipt_cannot_fall_back_to_an_older_success(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory).resolve()
            case = root / str(uuid.uuid4())
            for started, data_passed in ((10, True), (20, False)):
                attempt = case / preservation.DIRECTORY / str(uuid.uuid4())
                attempt.mkdir(parents=True)
                invocation = {
                    "run_id": case.name,
                    "archive_id": attempt.name,
                    "started_ns": started,
                }
                (attempt / "invocation.json").write_text(json.dumps(invocation))
                (attempt / "receipt.json").write_text(
                    json.dumps(
                        {
                            "passed": False,
                            "original_status": "failed",
                            "data_preservation_passed": data_passed,
                            "teardown_authorized": False,
                            "run_id": case.name,
                            "invocation": invocation,
                        }
                    )
                )
            with (
                patch.object(preservation.control, "ROOT", root),
                patch.object(preservation, "PLANS", root / "plans.json"),
                patch.object(preservation.cleanup, "results_root", return_value=root),
            ):
                with self.assertRaisesRegex(RuntimeError, "receipt is incomplete"):
                    preservation.replay(case)

    def test_references_cannot_escape_or_follow_symlinks(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory).resolve()
            (root / "target").write_text("evidence")
            (root / "link").symlink_to(root / "target")
            for name in ("../target", str(root / "target"), "link"):
                with self.subTest(name=name), self.assertRaises(RuntimeError):
                    preservation.local_path(root, name)

    def test_replay_rejects_tied_attempts_and_a_nonregular_receipt(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory).resolve()
            case = root / str(uuid.uuid4())
            receipts = case / preservation.DIRECTORY
            for _ in range(2):
                attempt = receipts / str(uuid.uuid4())
                attempt.mkdir(parents=True)
                (attempt / "invocation.json").write_text(
                    json.dumps(
                        {
                            "run_id": case.name,
                            "archive_id": attempt.name,
                            "started_ns": 5,
                        }
                    )
                )
            with (
                patch.object(preservation.control, "ROOT", root),
                patch.object(preservation, "PLANS", root / "plans.json"),
                patch.object(preservation.cleanup, "results_root", return_value=root),
            ):
                with self.assertRaisesRegex(
                    RuntimeError, "timestamps are invalid or tied"
                ):
                    preservation.replay(case)
            fifo = attempt / "receipt.json"
            os.mkfifo(fifo)
            with self.assertRaisesRegex(RuntimeError, "receipt must be a regular file"):
                preservation.read_receipt(fifo, case)

    def test_original_seals_and_stopped_process_identity(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory).resolve()
            case = root / "6191b730-b1aa-4cbf-8371-13952cf26a54"
            case.mkdir()
            source = case / "source"
            source.mkdir()
            (source / "source.py").write_text("original source")
            digest = preservation.cleanup.digest

            def save(name, value):
                (case / name).write_text(json.dumps(value))

            files = {"source.py": digest(source / "source.py")}
            save(
                "case.json",
                {
                    "run_id": case.name,
                    "project": preservation.control.PROJECT,
                    "kind": "iceberg-compactor-crash",
                    "created_ns": 1,
                    "source_sha256": files,
                },
            )
            save("failure.json", {"passed": False, "native_storage_preserved": True})
            save(
                "source-seal.json",
                {
                    "run_id": case.name,
                    "case_sha256": digest(case / "case.json"),
                    "files": files,
                },
            )
            save(
                "original-seal.json",
                {
                    "run_id": case.name,
                    "files": {
                        "failure.json": {
                            "sha256": digest(case / "failure.json"),
                            "bytes": (case / "failure.json").stat().st_size,
                        }
                    },
                },
            )
            plan = {
                "case": case.name,
                "case_sha256": digest(case / "case.json"),
                "source_seal": {
                    "file": "source-seal.json",
                    "sha256": digest(case / "source-seal.json"),
                    "source_root": "source",
                },
                "original_seal": {
                    "file": "original-seal.json",
                    "sha256": digest(case / "original-seal.json"),
                },
            }
            with (
                patch.object(preservation, "plan_for", return_value=plan),
                patch.object(preservation.control, "ROOT", root),
                patch.object(preservation.cleanup, "results_root", return_value=root),
            ):
                (source / "source.py").write_text("rewritten source")
                with self.assertRaisesRegex(RuntimeError, "original source changed"):
                    preservation.original_evidence(case)
                (source / "source.py").write_text("original source")
                (case / "failure.json").write_text(
                    json.dumps(
                        {
                            "passed": False,
                            "native_storage_preserved": True,
                            "extra": "tampered",
                        }
                    )
                )
                with self.assertRaisesRegex(RuntimeError, "original artifact changed"):
                    preservation.original_evidence(case)

                save(
                    "failure.json", {"passed": False, "native_storage_preserved": True}
                )
                actor = case / "processes/verifier"
                actor.mkdir(parents=True)
                (case / "maintenance").mkdir()
                launch = "processes/verifier/launch.json"
                save(launch, {"run_id": case.name, "invocation": "verifier"})
                original = json.loads((case / "original-seal.json").read_text())
                original["files"][launch] = {
                    "sha256": digest(case / launch),
                    "bytes": (case / launch).stat().st_size,
                }
                save("original-seal.json", original)
                plan["original_seal"]["sha256"] = digest(case / "original-seal.json")
                record = {
                    "id": "a" * 64,
                    "image_id": "sha256:" + "b" * 64,
                    "restart_count": 9007199254740993,
                    "state": {
                        "StartedAt": "2026-11-22T12:00:00Z",
                        "FinishedAt": "2026-11-22T12:01:00Z",
                        "Running": False,
                        "Pid": 0,
                        "ExitCode": 0,
                    },
                }
                save("processes/verifier/started.json", record)
                save("processes/verifier/ended.json", record)
                self.assertEqual(
                    len(preservation.original_evidence(case)["clients"]), 1
                )
                record["restart_count"] = 9007199254740992.0
                save("processes/verifier/ended.json", record)
                with self.assertRaisesRegex(RuntimeError, "expected bounded integer"):
                    preservation.original_evidence(case)

    def test_runtime_listing_error_never_proves_container_absence(self):
        with patch.object(
            preservation.control, "call", side_effect=OSError("runtime unavailable")
        ):
            with self.assertRaises(OSError):
                preservation.native_fences(Path("case"), [])

    def test_listed_container_inspection_error_is_not_absence(self):
        client = {
            "directory": "processes/a",
            "launch": {"service": "recovery-tools"},
            "record": {"id": "a" * 64},
        }
        with (
            patch.object(preservation.control, "call", side_effect=["a" * 64, ""]),
            patch.object(
                preservation.control, "owned", side_effect=OSError("transport failed")
            ),
        ):
            with self.assertRaises(OSError):
                preservation.native_fences(Path("case"), [client])


class PlannedReceipt(unittest.TestCase):
    def setUp(self):
        temporary = tempfile.TemporaryDirectory()
        self.addCleanup(temporary.cleanup)
        self.root = Path(temporary.name).resolve()
        self.case = self.root / str(uuid.uuid4())
        self.directory = self.case / preservation.DIRECTORY / str(uuid.uuid4())
        self.directory.mkdir(parents=True)
        self.plans = self.root / "plans.json"
        self.save(self.plans, {self.case.name: {"case": self.case.name}})
        self.invocation = {
            "run_id": self.case.name,
            "archive_id": self.directory.name,
            "started_ns": 9007199254740993,
            "plan_sha256": self.sha(self.plans),
            "source_sha256": {
                "scripts/control.py": self.sha_bytes(b"original controller")
            },
        }
        source = self.directory / "controller-source/scripts/control.py"
        source.parent.mkdir(parents=True)
        source.write_bytes(b"original controller")
        self.clients = []
        for i in range(2):
            record = {
                "id": str(i + 1) * 64,
                "image_id": "sha256:" + "a" * 64,
                "restart_count": 0,
                "state": {
                    "Running": False,
                    "Pid": 0,
                    "ExitCode": 1,
                    "StartedAt": "2026-11-22T00:00:00Z",
                    "FinishedAt": "2026-11-22T00:00:01Z",
                },
            }
            self.clients.append({"directory": "processes/" + str(i), "record": record})
        (self.case / "failure.json").write_bytes(b"original failure")
        self.files = {"failure.json": self.sha(self.case / "failure.json")}
        self.proof = {
            "snapshot": {"snapshot_id": 9007199254740995},
            "external_artifacts": {},
        }
        self.receipt = {
            "passed": False,
            "original_status": "failed",
            "data_preservation_passed": True,
            "teardown_authorized": False,
            "run_id": self.case.name,
            "invocation": self.invocation,
            "artifacts": self.files,
            "preservation": self.proof,
            "native_heads": {self.case.name: self.proof["snapshot"]},
            "native_fences": {
                "all_container_ids": [self.clients[0]["record"]["id"]],
                "fences": [
                    {
                        "directory": c["directory"],
                        "record": c["record"],
                        "native": c["record"] if i == 0 else None,
                    }
                    for i, c in enumerate(self.clients)
                ],
                "observed_ns": self.invocation["started_ns"] + 1,
            },
            "completed_ns": self.invocation["started_ns"] + 2,
        }
        self.save(self.directory / "invocation.json", self.invocation)
        self.save(self.directory / "receipt.json", self.receipt)
        for obj, name, value in (
            (preservation.control, "ROOT", self.root),
            (preservation, "PLANS", self.plans),
            (preservation.cleanup, "results_root", lambda: self.root),
        ):
            replacement = patch.object(obj, name, value)
            replacement.start()
            self.addCleanup(replacement.stop)

    @staticmethod
    def save(path, value):
        path.write_text(json.dumps(value))

    @staticmethod
    def sha_bytes(body):
        import hashlib

        return hashlib.sha256(body).hexdigest()

    def sha(self, path):
        return self.sha_bytes(path.read_bytes())

    def select(self):
        return preservation._native("select", self.case)

    def check(self, selected=None):
        return preservation._native(
            "replay",
            self.case,
            selected=selected or self.select(),
            files=self.files,
            clients=self.clients,
            preservation=self.proof,
        )

    def test_actual_python_replay_keeps_failed_and_no_teardown(self):
        with (
            patch.object(
                preservation,
                "original_evidence",
                return_value={
                    "files": self.files,
                    "clients": self.clients,
                },
            ),
            patch.object(preservation, "preservation", return_value=self.proof),
        ):
            self.assertEqual(
                preservation.replay(self.case), self.directory / "receipt.json"
            )
        self.assertFalse(
            json.loads((self.directory / "receipt.json").read_text())[
                "teardown_authorized"
            ]
        )

    def test_newer_incomplete_attempt_and_selection_changes_block_old_success(self):
        selected = self.select()
        newer = self.case / preservation.DIRECTORY / str(uuid.uuid4())
        newer.mkdir()
        invocation = self.invocation | {
            "archive_id": newer.name,
            "started_ns": self.invocation["started_ns"] + 10,
        }
        self.save(newer / "invocation.json", invocation)
        with self.assertRaises(RuntimeError):
            self.select()
        receipt = self.receipt | {
            "invocation": invocation,
            "completed_ns": invocation["started_ns"] + 2,
        }
        self.save(newer / "receipt.json", receipt)
        with self.assertRaisesRegex(RuntimeError, "attempt changed"):
            self.check(selected)

    def test_verdict_types_snapshot_bits_and_duplicate_fences_fail_closed(self):
        import copy

        changes = []
        for field in ("passed", "teardown_authorized", "data_preservation_passed"):
            changed = copy.deepcopy(self.receipt)
            changed[field] = int(changed[field])
            changes.append(changed)
        changed = copy.deepcopy(self.receipt)
        changed["preservation"]["snapshot"]["snapshot_id"] = 9007199254740995.0
        changes.append(changed)
        changed = copy.deepcopy(self.receipt)
        changed["native_fences"]["fences"][1] = changed["native_fences"]["fences"][0]
        changes.append(changed)
        changed = copy.deepcopy(self.receipt)
        changed["native_fences"]["observed_ns"] = float(
            changed["native_fences"]["observed_ns"]
        )
        changes.append(changed)
        for changed in changes:
            with self.subTest(receipt=changed):
                self.save(self.directory / "receipt.json", changed)
                with self.assertRaises(RuntimeError):
                    self.check()
        self.save(self.directory / "receipt.json", self.receipt)

    def test_copied_source_and_saved_present_or_absent_native_state_are_bound(self):
        source = self.directory / "controller-source/scripts/control.py"
        source.write_text("changed controller")
        with self.assertRaisesRegex(RuntimeError, "controller source changed"):
            self.check()
        source.write_bytes(b"original controller")
        self.receipt["native_fences"]["fences"][0]["native"] = None
        self.save(self.directory / "receipt.json", self.receipt)
        with self.assertRaisesRegex(RuntimeError, "does not fence"):
            self.check()

    def test_original_artifact_mutation_after_admission_is_rejected(self):
        (self.case / "failure.json").write_bytes(b"changed failure")
        with self.assertRaisesRegex(
            RuntimeError, "original preservation artifact changed"
        ):
            self.check()

    def test_bounded_read_and_projection_archive_pin_refuse_before_other_evidence(self):
        oversized = self.case / "large.json"
        oversized.write_bytes(b"x" * (4 * 1024 * 1024 + 1))
        with self.assertRaisesRegex(RuntimeError, "exceeds 4 MiB"):
            preservation.read_receipt(oversized, self.case)
        parent = self.root / "checkpoint" / str(uuid.uuid4())
        readback = parent / "native-readback" / str(uuid.uuid4())
        readback.mkdir(parents=True)
        (parent / "storage.tar.gz").write_bytes(b"small synthetic archive")
        plan = {
            "case": self.case.name,
            "checkpoint": {"id": parent.name, "archive_sha256": "0" * 64},
            "readback": {"id": readback.name},
        }
        self.save(self.plans, {self.case.name: plan})
        with self.assertRaisesRegex(RuntimeError, "original failed fixture"):
            preservation._native(
                "projection",
                self.case,
                plan=plan,
                checkpoint=str(parent),
                readback=str(readback),
            )


if __name__ == "__main__":
    unittest.main()
