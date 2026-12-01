"""Negative controls for terminal preservation; no Docker or native workload."""

import copy
import hashlib
import json
from pathlib import Path
import tempfile
import unittest
from unittest.mock import patch
import uuid

import compound_archive as archive

REGISTRIES = {
    "processes": set(
        "08049c398d1e40e9999d4f29e87fa8f1 114875c68ea94550ae471b9aa408e9e2 478cfc26cec4493d9f0286f4e45d25fe 665742ad50614943a2c2e98cc78687bb ad8179b97a2041c8bcd32c431ddfbe84 c4f71641ea3c473e8e77554c3eb3516b e79de86d147d4205a8d0161882b45072 c7128de2a20a4f869a3720e60ddeff9f 56a989f427474facb52695a7900f4fe8 d4553497d4b94d2f9f309aae251dbf9e fc746702b07d4cf48ac39767b0a03150 beae6b2db4cd4d659dbfec770a638842 7c7eaa7ac98e49d1b3f0e841261dd84f".split()
    ),
    "maintenance": set(
        "15211c7f17b14154a736edcc5192de9a 3d03916f185448488f0a4963897cc52e 46c7a012f11c409eb6b4f8dd601a4320 e48ac9b3da614031b512124f19040890".split()
    ),
}


class CompoundPreservation(unittest.TestCase):
    def setUp(self):
        temporary = tempfile.TemporaryDirectory()
        self.addCleanup(temporary.cleanup)
        self.root = Path(temporary.name).resolve()
        root_patch = patch.object(archive.control, "ROOT", self.root)
        root_patch.start()
        self.addCleanup(root_patch.stop)
        self.case = self.root / "results/production" / archive.RUN_ID
        self.case.mkdir(parents=True)
        self.volume = {
            "Name": "owned",
            "CreatedAt": "2026-11-22T00:00:00Z",
            "Mountpoint": "/owned/storage",
        }
        self.stamp = {
            "fingerprint": "a" * 64,
            "latest_operation_ns": 10,
            "last_case": archive.RUN_ID,
        }
        self.clients = []
        for parent, directories in REGISTRIES.items():
            for name in sorted(directories):
                number = len(self.clients) + 1
                record = {
                    "id": f"{number:064x}",
                    "image_id": "sha256:" + "b" * 64,
                    "restart_count": 0,
                    "state": {
                        "Running": False,
                        "Pid": 0,
                        "ExitCode": 1,
                        "StartedAt": "2026-11-22T00:00:01Z",
                        "FinishedAt": "2026-11-22T00:00:02Z",
                        "OOMKilled": False,
                        "Error": "",
                    },
                }
                launch = {
                    "run_id": archive.RUN_ID,
                    "invocation": name,
                    "name": "owned-" + name,
                    "service": "recovery-tools",
                    "command": "recovery-verify",
                }
                self.clients.append(
                    {
                        "directory": parent + "/" + name,
                        "record": record,
                        "launch": launch,
                    }
                )
        self.evidence = {
            "metadata": {"volume": self.volume},
            "artifacts": {"failure.json": "c" * 64},
            "clients": self.clients,
            "failure_fingerprint": "d" * 64,
        }
        self.preservation = {
            "verification_id": str(uuid.uuid4()),
            "snapshot": {
                "table_uuid": archive.TABLE_UUID,
                "snapshot_id": 123,
                "metadata_location": "owned",
            },
            "external_artifacts": {"results/cold-storage/archive": "e" * 64},
        }

    def write(self, path, value):
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(json.dumps(value))

    def raw(self, client):
        record, launch = client["record"], client["launch"]
        return {
            "Id": record["id"],
            "Image": record["image_id"],
            "State": record["state"].copy(),
            "RestartCount": record["restart_count"],
            "Name": "/" + launch["name"],
            "Config": {
                "Labels": {
                    "org.examples.recovery.run": archive.RUN_ID,
                    "org.examples.recovery.invocation": launch["invocation"],
                }
            },
        }

    def fence(self):
        return {
            "all_container_ids": [],
            "running_run_ids": [],
            "observed_ns": 20,
            "fences": [
                {"directory": c["directory"], "record": c["record"], "native": None}
                for c in self.clients
            ],
        }

    def receipt(self, started=15):
        directory = self.case / archive.DIRECTORY / str(uuid.uuid4())
        invocation = {
            "run_id": archive.RUN_ID,
            "archive_id": directory.name,
            "started_ns": started,
        }
        receipt = {
            "passed": False,
            "status": archive.STATUS,
            "original_status": "failed",
            "data_preservation_passed": True,
            "run_id": archive.RUN_ID,
            "archive_id": directory.name,
            "case_sha256": archive.CASE_SHA,
            "source_seal_sha256": archive.SOURCE_SHA,
            "original_seal_sha256": archive.ORIGINAL_SHA,
            "invocation": invocation,
            "artifacts": self.evidence["artifacts"],
            "failure_fingerprint": self.evidence["failure_fingerprint"],
            "artifacts_fingerprint": archive._hash(self.evidence["artifacts"]),
            "preservation_fingerprint": archive._hash(self.preservation),
            "preservation": self.preservation,
            "volume": self.volume,
            "fixture": self.stamp,
            "native_fences": self.fence(),
            "native_tables": archive.EXPECTED_TABLES,
            "native_heads": self.heads(),
            "completed_ns": 30,
        }
        self.write(directory / "invocation.json", invocation)
        self.write(directory / "receipt.json", receipt)
        return directory, receipt

    def heads(self):
        return {
            run: self.preservation["snapshot"]
            if run == archive.RUN_ID
            else {
                "table_uuid": table,
                "snapshot_id": 456,
                "metadata_location": "other-owned",
            }
            for run, table in archive.EXPECTED_TABLES.items()
        }

    def replay(self, stamp=None):
        with (
            patch.object(archive, "original_evidence", return_value=self.evidence),
            patch.object(archive, "_preservation", return_value=self.preservation),
        ):
            return archive.preserved_case(self.case, stamp or self.stamp)

    def replay_fences(self, fences):
        directory, receipt = self.receipt()
        receipt["native_fences"] = fences | {"observed_ns": 20}
        self.write(directory / "receipt.json", receipt)
        try:
            return self.replay()
        finally:
            (directory / "receipt.json").unlink()
            (directory / "invocation.json").unlink()
            directory.rmdir()

    def test_missing_or_stale_native_checker_refuses_before_invocation(self):
        with patch.object(archive, "BINARY", self.root / "absent"):
            with self.assertRaisesRegex(RuntimeError, "build-original-evidence"):
                archive.original_evidence(self.case)
        with (
            patch.object(archive, "_checker_identity", return_value=("expected", "binary")),
            patch.object(archive.subprocess, "check_output", return_value="wrong"),
            patch.object(archive.subprocess, "run") as execute,
        ):
            with self.assertRaisesRegex(RuntimeError, "stale"):
                archive.original_evidence(self.case)
            execute.assert_not_called()

    def test_preservation_keeps_operational_failure_and_summary_shape(self):
        self.receipt()
        summary = self.replay()
        self.assertEqual(summary["original_status"], "failed")
        self.assertTrue(summary["data_preservation_passed"])
        self.assertNotIn("qualified", summary)
        self.assertEqual(summary["table_uuid"], archive.TABLE_UUID)
        self.assertIn("@external:results/cold-storage/archive", summary["artifacts"])

    def test_missing_latest_failed_or_partial_attempt_blocks_older_success(self):
        with self.assertRaisesRegex(RuntimeError, "completed preservation"):
            self.replay()
        self.receipt()
        newer, receipt = self.receipt(started=19)
        receipt.update(status="failed-preservation", data_preservation_passed=False)
        self.write(newer / "receipt.json", receipt)
        with self.assertRaisesRegex(RuntimeError, "incomplete"):
            self.replay()
        (newer / "receipt.json").unlink()
        with self.assertRaises(FileNotFoundError):
            self.replay()

    def test_verdict_evidence_volume_and_global_fixture_changes_reject(self):
        directory, receipt = self.receipt()
        changes = [
            {"passed": True},
            {"status": "passed"},
            {"data_preservation_passed": False},
            {"original_status": "passed"},
            {"artifacts": {}},
            {"failure_fingerprint": "changed"},
            {"preservation": {}},
            {"native_tables": {}},
            {"volume": self.volume | {"CreatedAt": "new"}},
            {"fixture": self.stamp | {"fingerprint": "new"}},
        ]
        for change in changes:
            self.write(directory / "receipt.json", receipt | change)
            with self.subTest(change=change), self.assertRaises(RuntimeError):
                self.replay()

    def test_source_case_path_cannot_escape_or_alias_results(self):
        alias = self.case.parent / "alias"
        alias.symlink_to(self.case, target_is_directory=True)
        for path in (
            alias,
            self.root / archive.RUN_ID,
            self.case.parent / str(uuid.uuid4()),
        ):
            with self.subTest(path=path), self.assertRaises(RuntimeError):
                archive._case(path)

    def test_fingerprint_excludes_only_its_own_archive_attempts(self):
        artifacts = {
            "failure.json": "a",
            "preservation/storage-oom-before-restart.json": "b",
            "maintenance/job/ended.json": "c",
        }
        with patch.object(
            archive,
            "original_evidence",
            return_value={"artifacts": artifacts, "latest_operation_ns": 23},
        ):
            fingerprint = archive.fingerprint(self.case)
        self.assertEqual(fingerprint["latest_operation_ns"], 23)
        self.assertTrue(
            all(
                n.startswith("results/production/" + archive.RUN_ID + "/")
                for n in fingerprint["files"]
            )
        )
    def test_wrong_checkpoint_volume_archive_or_source_audit_is_rejected(self):
        parent = self.root / "results/cold-storage" / archive.CHECKPOINT_ID
        checkpoint = {"source_volume": self.volume}
        with (
            patch.object(
                archive.readback,
                "checkpoint",
                return_value=(
                    parent,
                    checkpoint
                    | {"source_volume": self.volume | {"CreatedAt": "different"}},
                    {},
                ),
            ),
            self.assertRaisesRegex(RuntimeError, "original native fixture"),
        ):
            archive._preservation(self.case, self.evidence["metadata"])
        with (
            patch.object(
                archive.readback, "checkpoint", return_value=(parent, checkpoint, {})
            ),
            patch.object(archive.cleanup, "digest", return_value="wrong"),
            self.assertRaisesRegex(RuntimeError, "original native fixture"),
        ):
            archive._preservation(self.case, self.evidence["metadata"])
        with (
            patch.object(
                archive.readback, "checkpoint", return_value=(parent, checkpoint, {})
            ),
            patch.object(
                archive.cleanup, "digest", side_effect=[archive.ARCHIVE_SHA, "wrong"]
            ),
            patch.object(
                archive.readback,
                "fixture",
                return_value=(None, None, self.case / "wrong.json", None, None),
            ),
            self.assertRaisesRegex(RuntimeError, "source diagnostic"),
        ):
            archive._preservation(self.case, self.evidence["metadata"])

    def test_fresh_native_fences_match_ids_images_start_and_run_labels(self):
        raws = {c["record"]["id"]: self.raw(c) for c in self.clients}
        with (
            patch.object(archive.control, "call", side_effect=["\n".join(raws), ""]),
            patch.object(
                archive.control,
                "owned",
                side_effect=lambda identifier, _: raws[identifier],
            ),
        ):
            saved = archive._native_fences(self.clients)
        self.replay_fences(saved)
        saved["fences"][0]["native"]["image_id"] = "wrong"
        with self.assertRaises(RuntimeError):
            self.replay_fences(saved)

    def test_native_inspection_failure_never_proves_absence(self):
        identifier = self.clients[0]["record"]["id"]
        with (
            patch.object(archive.control, "call", side_effect=[identifier, ""]),
            patch.object(
                archive.control, "owned", side_effect=RuntimeError("inspection failed")
            ),
            self.assertRaisesRegex(RuntimeError, "inspection failed"),
        ):
            archive._native_fences(self.clients)
        with (
            patch.object(
                archive.control, "call", side_effect=RuntimeError("listing failed")
            ),
            self.assertRaisesRegex(RuntimeError, "listing failed"),
        ):
            archive._native_fences(self.clients)

    def test_healthy_absence_needs_no_inspect_and_unknown_live_actor_blocks(self):
        with (
            patch.object(archive.control, "call", side_effect=["", ""]),
            patch.object(archive.control, "owned") as inspect,
        ):
            saved = archive._native_fences(self.clients)
        inspect.assert_not_called()
        self.replay_fences(saved)
        with (
            patch.object(archive.control, "call", side_effect=["", "foreign-live-id"]),
            self.assertRaisesRegex(RuntimeError, "live actor"),
        ):
            archive._native_fences(self.clients)
        saved["all_container_ids"] = [self.clients[0]["record"]["id"]]
        with self.assertRaises(RuntimeError):
            self.replay_fences(saved)

    def test_receipt_rejects_malformed_listing_and_rounded_snapshot(self):
        with self.assertRaisesRegex(RuntimeError, "runtime listing"):
            self.replay_fences(self.fence() | {"running_run_ids": {}})
        large_id = 2119811354969392301
        self.preservation["snapshot"]["snapshot_id"] = large_id
        directory, receipt = self.receipt()
        receipt["native_heads"] = copy.deepcopy(receipt["native_heads"])
        receipt["native_heads"][archive.RUN_ID]["snapshot_id"] = float(large_id)
        self.write(directory / "receipt.json", receipt)
        with self.assertRaisesRegex(RuntimeError, "native snapshot differs"):
            self.replay()

    def test_receipt_rejects_raw_incomplete_trailing_records(self):
        directory, receipt = self.receipt()
        (directory / "receipt.json").write_bytes(
            json.dumps(receipt).encode() + b"\x00{\"trailing\":true}"
        )
        with self.assertRaisesRegex(RuntimeError, "invalid bytes"):
            self.replay()

    def test_native_name_or_state_drift_is_not_a_fence(self):
        client = self.clients[0]
        for field in ("name", "state", "label"):
            raw = self.raw(client)
            if field == "name":
                raw["Name"] = "/foreign"
            if field == "state":
                raw["State"]["StartedAt"] = "2026-11-22T00:00:03Z"
            if field == "label":
                raw["Config"]["Labels"]["org.examples.recovery.run"] = "foreign"
            with (
                patch.object(
                    archive.control, "call", side_effect=[client["record"]["id"], ""]
                ),
                patch.object(archive.control, "owned", return_value=raw),
                self.subTest(field=field),
                self.assertRaises(RuntimeError),
            ):
                archive._native_fences(self.clients)

    def test_publication_uses_global_fixture_and_keeps_passed_false(self):
        groups = {
            archive.cleanup.volume_key(self.volume): [
                (self.case.parent / name, {}) for name in archive.EXPECTED_TABLES
            ]
        }
        with (
            patch.object(archive, "original_evidence", return_value=self.evidence),
            patch.object(archive, "_preservation", return_value=self.preservation),
            patch.object(archive.cleanup, "project_inventory", return_value={}),
            patch.object(
                archive.cleanup,
                "current_volume",
                return_value=archive.cleanup.volume_key(self.volume),
            ),
            patch.object(archive.cleanup, "cases_by_volume", return_value=groups),
            patch.object(
                archive.cleanup,
                "catalog_recoveries",
                return_value=self.heads(),
            ),
            patch.object(archive.control, "service", return_value={}),
            patch.object(
                archive.cleanup, "fixture_stamp", return_value=self.stamp
            ) as stamp,
            patch.object(
                archive,
                "_native_fences",
                side_effect=lambda _: self.fence()
                | {"observed_ns": archive.time.time_ns()},
            ),
        ):
            receipt_path = archive.archive_case(self.case)
        stamp.assert_called_once_with(next(iter(groups.values())))
        receipt = json.loads(receipt_path.read_text())
        self.assertFalse(receipt["passed"])
        self.assertTrue(receipt["data_preservation_passed"])
        self.assertEqual(receipt["status"], "failed-but-preserved")

    def test_failed_publication_leaves_a_blocking_failed_receipt(self):
        with (
            patch.object(archive, "original_evidence", return_value=self.evidence),
            patch.object(archive, "_preservation", return_value=self.preservation),
            patch.object(
                archive.cleanup,
                "project_inventory",
                side_effect=RuntimeError("native observation lost"),
            ),
            self.assertRaisesRegex(RuntimeError, "native observation lost"),
        ):
            archive.archive_case(self.case)
        receipt = next((self.case / archive.DIRECTORY).glob("*/receipt.json"))
        self.assertFalse(json.loads(receipt.read_text())["data_preservation_passed"])
        with self.assertRaises(RuntimeError):
            self.replay()

    def test_native_head_change_after_fencing_blocks_publication(self):
        groups = {
            archive.cleanup.volume_key(self.volume): [
                (self.case.parent / name, {}) for name in archive.EXPECTED_TABLES
            ]
        }
        changed = copy.deepcopy(self.heads())
        changed[archive.RUN_ID]["snapshot_id"] += 1
        with (
            patch.object(archive, "original_evidence", return_value=self.evidence),
            patch.object(archive, "_preservation", return_value=self.preservation),
            patch.object(archive.cleanup, "project_inventory", return_value={}),
            patch.object(
                archive.cleanup,
                "current_volume",
                return_value=archive.cleanup.volume_key(self.volume),
            ),
            patch.object(archive.cleanup, "cases_by_volume", return_value=groups),
            patch.object(
                archive.cleanup,
                "catalog_recoveries",
                side_effect=[self.heads(), changed],
            ),
            patch.object(archive.control, "service", return_value={}),
            patch.object(archive.cleanup, "fixture_stamp", return_value=self.stamp),
            patch.object(archive, "_native_fences", return_value=self.fence()),
            self.assertRaisesRegex(RuntimeError, "head changed"),
        ):
            archive.archive_case(self.case)
        receipt = next((self.case / archive.DIRECTORY).glob("*/receipt.json"))
        self.assertFalse(json.loads(receipt.read_text())["data_preservation_passed"])


class PreservationProof(unittest.TestCase):
    def setUp(self):
        temporary = tempfile.TemporaryDirectory()
        self.addCleanup(temporary.cleanup)
        self.checkout = Path(temporary.name).resolve()
        self.case = self.checkout / "results/production" / archive.RUN_ID
        self.case.mkdir(parents=True)
        self.parent = self.checkout / "results/cold-storage" / archive.CHECKPOINT_ID
        self.root = self.parent / "native-readback" / archive.READBACK_ID
        self.directory = self.root / ("recovery-" + archive.RUN_ID) / "verifications/verification"
        self.directory.mkdir(parents=True)
        self.witness = self.root / ("recovery-" + archive.RUN_ID) / "writer.jsonl"
        self.witness.write_text("retained witness\n")
        self.witnesses = {"writer.jsonl": self.sha(self.witness)}
        versions = {
            "engine": "v2.0.1", "duckdb_go_version": "v2.20000.0",
            "platform": "linux_arm64", "lab_binary_sha256": "a" * 64,
            "extensions": [
                {"name": name, "version": "abc", "sha256": "b" * 64,
                 "installed": True, "loaded": False,
                 "install_path": "/opt/duckdb/extensions/v2.0.1/linux_arm64/" + name + ".duckdb_extension"}
                for name in ("avro", "httpfs", "iceberg")
            ],
        }
        self.save(self.directory / "native-versions.json", versions)
        version_ref = {"file": "native-versions.json", "sha256": self.sha(self.directory / "native-versions.json")}
        self.save(self.directory / "storage-metrics.json", {"native_versions": version_ref})
        body = {"acknowledged_rows": 3390000, "rows_verified": 3390000,
                "canonical_body_sha256": archive.BODY_SHA}
        self.proof = {
            "run_id": archive.RUN_ID, "verification_id": "verification",
            "integrity_passed": True, "config_sha256": "c" * 64,
            "history_sha256": "d" * 64, "passed": False, "qualified": False,
            "diagnostic": True, "actor_lifecycle_passed": False,
            "strict_mutation_history_passed": True, "reader_contract_passed": True,
            "snapshot": {"table_uuid": archive.TABLE_UUID, "snapshot_id": 2119811354969392301},
            "exports": {name: {"proof": body} for name in ("duckdb", "clickhouse")},
            "storage_metrics": {"sha256": self.sha(self.directory / "storage-metrics.json")},
            "native_versions": version_ref,
        }
        self.save(self.directory / "verified.json", self.proof)
        self.save(self.root / "result.json", {"verification": self.proof})
        self.save(self.root / "built-source.json", {"binary_sha256": "a" * 64})
        self.save(self.root / "invocation.json", {
            "case": str(self.case.relative_to(self.checkout)), "baseline_verification": archive.BASELINE_ID,
            "baseline_sha256": archive.BASELINE_SHA, "source_witnesses": self.witnesses,
        })
        for name in (
            "invocation.json", "result.json", "archive-proof.json", "archive.sha256",
            "storage.tar.gz", "files.sha256", "metadata.txt", "restored-files.sha256",
            "restored-metadata.txt", "restore-volume.json", "storage-stopped.json",
            "clickhouse-stopped.json", "backup-final.json", "restore-final.json",
            "backup-console.log", "restore-console.log", "backup-resources.json", "restore-resources.json",
        ):
            (self.parent / name).write_text("retained " + name + "\n")
        self.request = {
            "checkout": str(self.checkout), "checkpoint": str(self.parent), "readback": str(self.root),
            "baseline": copy.deepcopy(self.proof), "witnesses": self.witnesses,
            "selected_artifacts": {"result.json": self.sha(self.root / "result.json")},
            "restored": {"Name": "owned-restore"},
            "pins": {"run_id": archive.RUN_ID, "archive_sha256": self.sha(self.parent / "storage.tar.gz"),
                     "baseline_id": archive.BASELINE_ID, "baseline_sha256": archive.BASELINE_SHA,
                     "proof_sha256": self.sha(self.directory / "verified.json"),
                     "table_uuid": archive.TABLE_UUID, "body_sha256": archive.BODY_SHA},
        }

    @staticmethod
    def sha(path):
        return hashlib.sha256(path.read_bytes()).hexdigest()

    @staticmethod
    def save(path, value):
        path.write_text(json.dumps(value))

    def check(self, request=None):
        return archive.run_evidence_checker(
            ["--check-preservation-proof", str(self.case)], request=request or self.request
        )

    def test_native_projection_retains_failed_verdict_and_artifact_closure(self):
        result = self.check()
        self.assertEqual(result["acknowledged_rows"], 3390000)
        self.assertEqual(result["verification_sha256"], self.request["pins"]["proof_sha256"])
        self.assertEqual(len(result["external_artifacts"]), 22)
        for name, digest in result["external_artifacts"].items():
            self.assertEqual(self.sha(self.checkout / name), digest)
        self.assertFalse(json.loads((self.root / "result.json").read_text())["verification"]["passed"])

    def test_archive_bytes_must_match_the_native_requested_pin(self):
        request = copy.deepcopy(self.request)
        request["pins"]["archive_sha256"] = "0" * 64
        with self.assertRaisesRegex(RuntimeError, "pinned original native fixture"):
            self.check(request)
        archive_file = self.parent / "storage.tar.gz"
        archive_file.write_bytes(b"replacement archive after Python admission")
        with self.assertRaisesRegex(RuntimeError, "pinned original native fixture"):
            self.check()

    def test_changed_selected_witness_or_version_artifact_is_rejected(self):
        for path in (self.witness, self.root / "result.json", self.directory / "native-versions.json",
                     self.directory / "storage-metrics.json", self.directory / "verified.json"):
            original = path.read_bytes()
            with self.subTest(path=path):
                path.write_bytes(original + b" ")
                with self.assertRaises(RuntimeError):
                    self.check()
                path.write_bytes(original)

    def test_unpinned_result_proof_and_verdict_type_changes_are_rejected(self):
        for change in ({"passed": True}, {"diagnostic": 1}, {"actor_lifecycle_passed": True},
                       {"snapshot": self.proof["snapshot"] | {"snapshot_id": 2119811354969392301.0}}):
            with self.subTest(change=change):
                self.save(self.root / "result.json", {"verification": self.proof | change})
                with self.assertRaises(RuntimeError):
                    self.check()
        self.save(self.root / "result.json", {"verification": self.proof})

    def test_linked_and_noncanonical_paths_are_rejected(self):
        linked = self.root / "linked"
        linked.symlink_to(self.root, target_is_directory=True)
        for readback in (str(linked), str(self.root) + "/linked/.."):
            with self.subTest(readback=readback), self.assertRaises(RuntimeError):
                self.check(self.request | {"readback": readback})
        linked.unlink()
        target = self.parent / "backup-console.log"
        original = target.read_bytes()
        target.unlink()
        target.symlink_to(self.parent / "restore-console.log")
        with self.assertRaises(RuntimeError):
            self.check()
        target.unlink()
        target.write_bytes(original)


if __name__ == "__main__":
    unittest.main()
