"""Reject changed restore lineage, witnesses and partial or relabeled native proofs."""

import copy
import hashlib
import json
from pathlib import Path
import tempfile
import unittest
from unittest.mock import patch
import uuid

import cold_readback as readback

RUN = "5742e029-c49e-4e57-8832-ddc6495e1e8d"
VERIFICATION = "4d5999d7-6cc2-4d11-82bd-a5d44b733852"
VOLUME = {
    "Name": "source",
    "CreatedAt": "2026-11-22T00:00:00Z",
    "Mountpoint": "/owned/source",
}


def digest(path):
    return hashlib.sha256(path.read_bytes()).hexdigest()


class SourceFixture(unittest.TestCase):
    def setUp(self):
        self.temporary = tempfile.TemporaryDirectory()
        self.addCleanup(self.temporary.cleanup)
        self.root = Path(self.temporary.name).resolve()
        self.case = self.root / "results/production" / RUN
        self.workload = self.case / ("recovery-" + RUN)
        self.directory = self.workload / "verifications" / VERIFICATION
        self.directory.mkdir(parents=True)
        self.write(self.workload / "config.json", {"run_id": RUN})
        self.write(self.workload / "seed-complete.json", {})
        self.write(self.workload / "writer-000.jsonl", {})
        exports = {}
        for engine in ("duckdb", "clickhouse"):
            path = self.directory / (engine + "-rows.csv")
            path.write_text("complete fixture\n")
            exports[engine] = {
                "csv_file": path.name,
                "csv_sha256": digest(path),
                "proof": {
                    "acknowledged_rows": 2000000,
                    "canonical_body_sha256": "a" * 64,
                },
            }
        self.proof = {
            "run_id": RUN,
            "verification_id": VERIFICATION,
            "config_sha256": digest(self.workload / "config.json"),
            "integrity_passed": True,
            "diagnostic": False,
            "qualified": True,
            "passed": True,
            "exports": exports,
            "snapshot": {"snapshot_id": 123},
            "history_sha256": {
                p.name: digest(p) for p in self.workload.iterdir() if p.is_file()
            },
        }
        self.write(self.directory / "verified.json", self.proof)
        self.patch = patch.object(readback.control, "ROOT", self.root)
        self.patch.start()
        self.addCleanup(self.patch.stop)
        self.registered = patch.object(
            readback.cleanup,
            "cases_by_volume",
            return_value={"volume": [(self.case, {"volume": VOLUME})]},
        )
        self.registered.start()
        self.addCleanup(self.registered.stop)

    def write(self, path, value):
        path.write_text(json.dumps(value))

    def load(self):
        return readback.fixture(self.case, VERIFICATION, VOLUME)

    def test_complete_normal_and_diagnostic_baselines_keep_their_verdicts(self):
        self.assertTrue(self.load()[3]["qualified"])
        self.proof.update(diagnostic=True, qualified=False, passed=False)
        self.write(self.directory / "verified.json", self.proof)
        self.assertFalse(self.load()[3]["qualified"])

    def test_changed_witness_and_changed_body_export_are_rejected(self):
        for path in (
            self.workload / "writer-000.jsonl",
            self.directory / "duckdb-rows.csv",
        ):
            with self.subTest(path=path):
                old = path.read_bytes()
                path.write_bytes(old + b"changed\n")
                with self.assertRaises(RuntimeError):
                    self.load()
                path.write_bytes(old)

    def test_foreign_source_volume_and_unregistered_case_are_rejected(self):
        with self.assertRaises(RuntimeError):
            readback.fixture(self.case, VERIFICATION, VOLUME | {"Name": "foreign"})
        with (
            patch.object(readback.cleanup, "cases_by_volume", return_value={}),
            self.assertRaises(RuntimeError),
        ):
            self.load()

    def test_report_presence_or_aggregate_alone_is_not_complete_integrity(self):
        for key, value in (
            ("integrity_passed", False),
            ("config_sha256", "f" * 64),
            ("run_id", str(uuid.uuid4())),
            ("qualified", False),
        ):
            with self.subTest(key=key):
                changed = self.proof | {key: value}
                self.write(self.directory / "verified.json", changed)
                with self.assertRaises(RuntimeError):
                    self.load()
        self.write(self.directory / "verified.json", self.proof)
        self.proof["exports"]["clickhouse"]["proof"] = {"acknowledged_rows": 1999999}
        self.write(self.directory / "verified.json", self.proof)
        with self.assertRaises(RuntimeError):
            self.load()

    def test_persisted_native_body_artifacts_are_rehashed(self):
        readback.verify_exports(self.directory, self.proof, self.case)
        (self.directory / "clickhouse-rows.csv").write_text("damaged")
        with self.assertRaises(RuntimeError):
            readback.verify_exports(self.directory, self.proof, self.case)

    def test_symlinked_journal_is_not_read(self):
        path = self.workload / "writer-000.jsonl"
        path.unlink()
        outside = self.root / "outside"
        outside.write_text("private")
        path.symlink_to(outside)
        with self.assertRaises(RuntimeError):
            self.load()


class CheckpointDecisions(unittest.TestCase):
    def test_current_restore_keeps_pinned_bounded_storage_and_rejects_downgrade(self):
        with patch.object(readback.control.lab, "PROFILE", "current"):
            self.assertEqual(
                readback.restore_files(readback.UPGRADE_454_IMAGE),
                ["-f", readback.TEMPLATE, "-f", "deploy/compose/docker-compose.storage-current.yml"],
            )
            for image in (readback.BASELINE_453_IMAGE, "unverified:latest"):
                with self.subTest(image=image), self.assertRaisesRegex(RuntimeError, "4.54"):
                    readback.restore_files(image)
        with patch.object(readback.control.lab, "PROFILE", "historical"):
            self.assertEqual(
                readback.restore_files(readback.BASELINE_453_IMAGE),
                ["-f", readback.TEMPLATE],
            )

    def test_changed_archive_inventory_and_lineage_are_rejected(self):
        with tempfile.TemporaryDirectory() as temporary:
            lab = Path(temporary).resolve()
            identifier = str(uuid.uuid4())
            root = lab / "results/cold-storage" / identifier
            root.mkdir(parents=True)
            name = "iceberg-cold-" + uuid.UUID(identifier).hex
            (root / "storage.tar.gz").write_bytes(b"archive fixture")
            for filename, body in (
                ("files.sha256", "hash ./file\n"),
                ("restored-files.sha256", "hash ./file\n"),
                ("metadata.txt", "f 600 1000 1000 ./file\n"),
                ("restored-metadata.txt", "f 600 1000 1000 ./file\n"),
            ):
                (root / filename).write_text(body)
            values = {
                "result.json": {
                    "passed": True,
                    "run_id": identifier,
                    "restore_volume": name,
                },
                "invocation.json": {
                    "run_id": identifier,
                    "restore_volume": name,
                    "source_volume": {"Name": "source"},
                },
                "restore-volume.json": {
                    "Name": name,
                    "Labels": {readback.cold.LABEL: identifier},
                },
                "archive-proof.json": {
                    "sha256": digest(root / "storage.tar.gz"),
                    "bytes": len(b"archive fixture"),
                    "files_manifest_sha256": digest(root / "files.sha256"),
                    "metadata_manifest_sha256": digest(root / "metadata.txt"),
                },
            }
            for filename, value in values.items():
                (root / filename).write_text(json.dumps(value))
            with patch.object(readback.control, "ROOT", lab):
                self.assertEqual(readback.checkpoint(root)[0], root)
                for filename in (
                    "storage.tar.gz",
                    "files.sha256",
                    "restored-files.sha256",
                    "metadata.txt",
                    "restored-metadata.txt",
                ):
                    with self.subTest(filename=filename):
                        path = root / filename
                        old = path.read_bytes()
                        path.write_bytes(old + b"bad")
                        with self.assertRaises(RuntimeError):
                            readback.checkpoint(root)
                        path.write_bytes(old)
                result = values["result.json"] | {"passed": False}
                (root / "result.json").write_text(json.dumps(result))
                with self.assertRaises(RuntimeError):
                    readback.checkpoint(root)


class RestoreDecisions(unittest.TestCase):
    project = "iceberg-cold-readback-" + "a" * 32

    def container(self, *, role="storage", running=False):
        return {
            "Id": "a" * 64,
            "RestartCount": 0,
            "Config": {
                "Labels": {
                    "com.docker.compose.project": self.project,
                    "com.docker.compose.service": role,
                    "com.docker.compose.project.working_dir": str(
                        readback.control.ROOT
                    ),
                }
            },
            "State": {
                "Running": running,
                "Pid": 7 if running else 0,
                "Status": "running" if running else "exited",
                "Paused": False,
                "Restarting": False,
                "Dead": False,
                "StartedAt": "2026-11-22T17:09:42.551430711Z",
                "OOMKilled": False,
                "Error": "",
                "ExitCode": 0,
            },
        }

    def test_volume_recreation_foreign_labels_or_driver_change_is_rejected(self):
        expected = VOLUME | {
            "Name": "restored",
            "Labels": {"org.examples.cold-storage": RUN},
            "Driver": "local",
            "Options": None,
        }
        readback.validate_restore_volume(expected, expected)
        for changed in (
            {"CreatedAt": "later"},
            {"Labels": {}},
            {"Options": {"device": "/host"}},
            {"Driver": "nfs"},
        ):
            with self.subTest(changed=changed), self.assertRaises(RuntimeError):
                readback.validate_restore_volume(expected | changed, expected)

    def test_body_snapshot_and_original_failed_verdict_must_match(self):
        proof = {
            "run_id": RUN,
            "verification_id": VERIFICATION,
            "config_sha256": "a" * 64,
            "history_sha256": {"config.json": "a" * 64},
            "integrity_passed": True,
            "qualified": False,
            "diagnostic": True,
            "passed": False,
            "snapshot": {"snapshot_id": 2**60 + 17},
            "exports": {
                e: {
                    "proof": {
                        "canonical_body_sha256": "b" * 64,
                        "acknowledged_rows": 3390000,
                    }
                }
                for e in ("duckdb", "clickhouse")
            },
        }
        baseline = copy.deepcopy(proof)
        readback.validate_proof(proof, baseline, RUN, VERIFICATION, "c" * 64)
        for changed in (
            {"qualified": True},
            {"snapshot": {"snapshot_id": 2**60}},
            {"snapshot": {"snapshot_id": float(2**60 + 17)}},
            {"history_sha256": {}},
            {"integrity_passed": False},
        ):
            with self.subTest(changed=changed), self.assertRaises(RuntimeError):
                readback.validate_proof(
                    proof | changed, baseline, RUN, VERIFICATION, "c" * 64
                )
        proof["exports"]["clickhouse"]["proof"]["canonical_body_sha256"] = "d" * 64
        with self.assertRaises(RuntimeError):
            readback.validate_proof(proof, baseline, RUN, VERIFICATION, "c" * 64)

    def test_failed_inspection_cannot_be_used_as_proof_of_missing_client(self):
        with patch.object(readback.control, "call", return_value=""):
            self.assertIsNone(readback.planned_verifier("exact-name", "project"))
        with (
            patch.object(
                readback.control, "call", side_effect=RuntimeError("runtime unknown")
            ),
            self.assertRaises(RuntimeError),
        ):
            readback.planned_verifier("exact-name", "project")

    def test_fencing_refuses_replacement_even_with_matching_project_labels(self):
        owner = "a" * 64
        replacement = self.container(role="verifier", running=True) | {"Id": "b" * 64}
        with (
            patch.object(readback.cold, "inspect", return_value=replacement) as inspect,
            patch.object(readback.control, "call") as call,
            self.assertRaisesRegex(RuntimeError, "sealed restore container identity"),
        ):
            readback.fence_container(owner, self.project, "verifier", 20)
        inspect.assert_called_once_with(owner)
        call.assert_not_called()

    def test_fencing_stops_and_checks_only_the_sealed_container_id(self):
        owner = "a" * 64
        running = self.container(running=True)
        stopped = self.container()
        with (
            patch.object(
                readback.cold, "inspect", side_effect=[running, stopped]
            ) as inspect,
            patch.object(readback.control, "call") as call,
        ):
            result = readback.fence_container(owner, self.project, "storage", 30)
        self.assertEqual(result, stopped)
        self.assertEqual([args.args[0] for args in inspect.call_args_list], [owner] * 2)
        call.assert_called_once_with(
            ["docker", "stop", "--timeout", "30", owner], timeout=40
        )

    def test_fencing_rejects_restarted_process_even_when_original_id_is_retained(self):
        running, stopped = self.container(running=True), self.container()
        stopped["State"]["StartedAt"] = "2026-11-22T17:09:42.551430712Z"
        with (
            patch.object(readback.cold, "inspect", side_effect=[running, stopped]),
            patch.object(readback.control, "call"),
            self.assertRaisesRegex(RuntimeError, "restore process changed"),
        ):
            readback.fence_container(running["Id"], self.project, "storage", 30)

    def test_network_must_be_internal_and_owned(self):
        identifier = "b" * 64
        value = {"NetworkSettings": {"Networks": {"one": {"NetworkID": identifier}}}}
        for internal, project, found in (
            (False, self.project, identifier),
            (True, "foreign", identifier),
            (True, self.project, "c" * 64),
        ):
            with (
                self.subTest(internal=internal, project=project),
                patch.object(
                    readback.control,
                    "call",
                    return_value=json.dumps(
                        [
                            {
                                "Id": found,
                                "Internal": internal,
                                "Labels": {"com.docker.compose.project": project},
                            }
                        ]
                    ),
                ),
                self.assertRaises(RuntimeError),
            ):
                readback.internal_network(value, self.project)

    def test_network_rejects_extra_attachment_before_inspection(self):
        links = {name: {"NetworkID": "b" * 64} for name in ("default", "extra")}
        with (
            patch.object(readback.control, "call") as call,
            self.assertRaisesRegex(RuntimeError, "exactly one private network"),
        ):
            readback.internal_network(
                {"NetworkSettings": {"Networks": links}}, self.project
            )
        call.assert_not_called()

    def test_foreign_restore_container_is_never_treated_as_owned(self):
        value = self.container(role="verifier")
        value["Config"]["Labels"]["com.docker.compose.project"] = "foreign"
        with (
            patch.object(readback.cold, "inspect", return_value=value),
            self.assertRaises(RuntimeError),
        ):
            readback.observed(value["Id"], self.project, "verifier")

    def test_exit_status_is_typed_and_diagnostic_verdict_stays_distinct(self):
        state = self.container(role="verifier")["State"]
        for diagnostic, code, valid in (
            (False, 0, True),
            (True, 1, True),
            (True, 0, False),
            (False, False, False),
        ):
            with self.subTest(diagnostic=diagnostic, code=code):
                arguments = dict(
                    state=state | {"ExitCode": code}, diagnostic=diagnostic
                )
                if valid:
                    self.assertTrue(
                        readback.check_readback(
                            "restore-verifier-exit", readback.control.ROOT, **arguments
                        )
                    )
                else:
                    with self.assertRaises(RuntimeError):
                        readback.check_readback(
                            "restore-verifier-exit", readback.control.ROOT, **arguments
                        )


if __name__ == "__main__":
    unittest.main()
