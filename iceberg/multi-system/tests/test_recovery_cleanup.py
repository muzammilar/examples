"""Offline retention gates: never delete a fixture over missing or altered evidence."""

from contextlib import ExitStack
import copy
import hashlib
import json
import os
from pathlib import Path
import shutil
import tempfile
import unittest
from unittest.mock import Mock, patch
import uuid

import recovery_cleanup as cleanup
import recovery_control as control

RUN = "8be792ce-d8dc-47d8-a65d-3ca3774d7c1e"
OTHER = "e99e83e8-8646-428c-ae53-cfc6f940a333"
THIRD = "79b27e0a-d690-489a-900d-d06917e0f5da"
VERIFY = "af8047d7-861c-43af-9a72-f6ae18a4d228"
ACTORS = ("writer-000", "writer-001", "reader-000", "reader-001")
WITNESS_FILES = {
    "bootstrap.jsonl", "seed.jsonl", "seed-checks.jsonl", "config.json",
    "seed-complete.json", *(actor + ".jsonl" for actor in ACTORS),
}



def write(path, value):
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(json.dumps(value))


def sha(path):
    return hashlib.sha256(path.read_bytes()).hexdigest()


def write_verification(case, identifier, utc):
    workload = case / ("recovery-" + case.name)
    checksum = sha(workload / "config.json")
    directory = workload / "verifications" / identifier
    directory.mkdir(parents=True)
    body_proof = {
        "rows_verified": 10,
        "acknowledged_rows": 10,
        "canonical_body_sha256": "d" * 64,
    }
    exports = {}
    for engine in ("duckdb", "clickhouse"):
        csv = directory / (engine + "-rows.csv")
        csv.write_text("event_id,body\n1,known\n")
        exported = {
            "run_id": case.name,
            "verification_id": identifier,
            "config_sha256": checksum,
            "csv_file": csv.name,
            "csv_sha256": sha(csv),
            "proof": body_proof,
            "started_ns": utc - 10,
            "ended_ns": utc - 1,
            "duration_ns": 9,
            "native_counters": {},
        }
        write(directory / (engine + "-proof.json"), exported)
        exports[engine] = exported
    write(
        directory / "invocation.json",
        {
            "run_id": case.name,
            "verification_id": identifier,
            "config_sha256": checksum,
            "diagnostic": False,
        },
    )
    value = {
        key: True
        for key in (
            "passed",
            "qualified",
            "integrity_passed",
            "actor_lifecycle_passed",
            "strict_mutation_history_passed",
            "reader_contract_passed",
        )
    }
    value.update(
        run_id=case.name,
        verification_id=identifier,
        config_sha256=checksum,
        diagnostic=False,
        qualification_issues=[],
        utc_ns=utc,
        history_sha256={name: sha(workload / name) for name in WITNESS_FILES},
        exports=exports,
        snapshot={"table_uuid": "native-" + case.name},
    )
    storage_path = directory / "storage-metrics.json"
    write(
        storage_path,
        {
            "passed": True,
            "run_id": case.name,
            "verification_id": identifier,
            "config_sha256": checksum,
            "snapshot": value["snapshot"],
            "totals": {
                "files": 1,
                "rows": 10,
                "file_bytes": 300,
                "column_chunks": 1,
                "compressed_chunk_bytes": 100,
                "uncompressed_chunk_bytes": 200,
            },
            "files": [{"path": "s3://warehouse/known.parquet"}],
            "encoded_parquet_chunk_compression_ratio": 2.0,
        },
    )
    value["storage_metrics"] = {
        "file": storage_path.name,
        "sha256": sha(storage_path),
        "snapshot": value["snapshot"],
    }
    write(directory / "verified.json", value)
    return {
        "verification_id": identifier,
        "verification_sha256": sha(directory / "verified.json"),
    }


def fixture(root, identifier=RUN, created=10):
    case = root / "results" / "manual" / "production" / identifier
    case.mkdir(parents=True)
    volume = {
        "Name": "owned-storage",
        "CreatedAt": "2026-11-22T00:00:00Z",
        "Mountpoint": "/docker/owned",
    }
    metadata = {
        "kind": "iceberg-storage-crash",
        "project": control.PROJECT,
        "run_id": identifier,
        "created_ns": created,
        "volume": volume,
        "source_sha256": {"app/main.go": "a" * 64},
    }
    write(case / "case.json", metadata)
    cleanup.register_fixture(case)
    write(
        case / "profile.json",
        {
            "images": {
                role: "own-image"
                for role in ("recovery-tools", "recovery-writer", "recovery-reader")
            }
        },
    )
    for name in (
        "resource-summary.json",
        "phase-resources.json",
        "operation-summary.json",
    ):
        write(case / name, {})
    workload = case / ("recovery-" + identifier)
    cfg = {
        "version": 1,
        "run_id": identifier,
        "table": "recovery_" + uuid.UUID(identifier).hex,
        "writers": 2,
        "readers": 2,
        "seed_rows": 10,
        "created_ns": created + 1,
    }
    write(workload / "config.json", cfg)
    checksum = sha(workload / "config.json")
    actors = ACTORS
    for name in WITNESS_FILES:
        if name.endswith(".jsonl"):
            (workload / name).write_text(
                json.dumps({"run_id": identifier, "utc_ns": created + 2}) + "\n"
            )
    write(
        workload / "seed-complete.json",
        {
            "run_id": identifier,
            "config_sha256": checksum,
            "rows": 10,
            "utc_ns": created + 3,
        },
    )
    for actor in actors:
        write(
            workload / (actor + "-ended.json"),
            {
                "run_id": identifier,
                "config_sha256": checksum,
                "clean_shutdown": True,
                "engine": "duckdb" if actor == "reader-000" else "clickhouse",
                "utc_ns": created + 4,
            },
        )
    for number, role in enumerate([*actors, "tool-seed", "tool-verify"]):
        invocation = uuid.uuid4().hex
        directory = case / "processes" / invocation
        service = (
            "recovery-writer"
            if role.startswith("writer")
            else "recovery-reader"
            if role.startswith("reader")
            else "recovery-tools"
        )
        write(
            directory / "launch.json",
            {
                "run_id": identifier,
                "invocation": invocation,
                "service": service,
                "role": role,
                "created_host_ns": created + 5,
                "command": "recovery-seed"
                if role == "tool-seed"
                else "recovery-verify"
                if role == "tool-verify"
                else "recovery-read",
            },
        )
        start = {
            "id": f"client-{number}",
            "image_id": "own-image",
            "restart_count": 0,
            "state": {
                "Running": True,
                "Pid": number + 100,
                "StartedAt": "generation",
                "ExitCode": 0,
                "OOMKilled": False,
            },
            "built_source": {
                "sources": {"main.go": "a" * 64},
                "binary_sha256": "b" * 64,
            },
        }
        write(directory / "started.json", start)
        end = copy.deepcopy(start)
        end.update(clean=True, forced=False, aborted=False)
        end["state"].update(Running=False, Pid=0)
        write(directory / "ended.json", end)
        write(directory / "START", {"released_host_ns": created + 6})
    reference = write_verification(case, VERIFY, created + 100)
    write(
        case / "result.json",
        {"passed": True, **reference, "completed_ns": created + 110},
    )
    return case, metadata


def reverify_receipt(case, stamp, identifier=OTHER):
    reference = write_verification(case, identifier, stamp["latest_operation_ns"] + 100)
    directory = case / "reverifications" / identifier
    invocation = {
        "run_id": case.name,
        "verification_id": identifier,
        "started_ns": stamp["latest_operation_ns"] + 90,
    }
    write(directory / "invocation.json", invocation)
    write(directory / "resources.json", {})
    metadata = json.loads((case / "case.json").read_text())
    manifest = {}
    for name in (
        "case.json",
        "result.json",
        "profile.json",
        "resource-summary.json",
        "phase-resources.json",
        "operation-summary.json",
    ):
        cleanup.add_artifact(manifest, case / name, case)
    cleanup.check_clients(
        case, json.loads((case / "result.json").read_text()), metadata, manifest
    )
    cleanup.check_verification(
        case, reference, metadata, manifest, stamp["latest_operation_ns"]
    )
    cleanup.add_artifact(manifest, directory / "invocation.json", case)
    cleanup.add_artifact(manifest, directory / "resources.json", case)
    write(
        directory / "receipt.json",
        {
            "passed": True,
            **reference,
            "run_id": case.name,
            "invocation": invocation,
            "volume": metadata["volume"],
            "fixture": stamp,
            "case_sha256": sha(case / "case.json"),
            "base_result_sha256": sha(case / "result.json"),
            "artifacts": manifest,
            "completed_ns": stamp["latest_operation_ns"] + 110,
        },
    )
    return directory


class NativeVersionEvidence(unittest.TestCase):
    def setUp(self):
        temporary = tempfile.TemporaryDirectory()
        self.addCleanup(temporary.cleanup)
        self.root = Path(temporary.name).resolve()
        root_patch = patch.object(control, "ROOT", self.root)
        root_patch.start()
        self.addCleanup(root_patch.stop)
        self.case, self.metadata = fixture(self.root)
        self.directory = self.case / ("recovery-" + RUN) / "verifications" / VERIFY
        self.proof = json.loads((self.directory / "verified.json").read_text())
        self.storage = json.loads((self.directory / "storage-metrics.json").read_text())
        self.versions = {
            "engine": "v2.0.1",
            "platform": "linux_arm64",
            "duckdb_go_version": "v2.20000.0",
            "lab_binary_sha256": "a" * 64,
            "extensions": [
                {
                    "name": name,
                    "version": "abc123",
                    "install_path": (
                        "/opt/duckdb/extensions/v2.0.1/linux_arm64/"
                        + name
                        + ".duckdb_extension"
                    ),
                    "sha256": "b" * 64,
                    "installed": True,
                    "loaded": name != "avro",
                }
                for name in ("avro", "httpfs", "iceberg")
            ],
        }

    def bind(self):
        path = self.directory / "native-versions.json"
        write(path, self.versions)
        reference = {"file": path.name, "sha256": sha(path)}
        self.proof["native_versions"] = reference
        self.storage["native_versions"] = copy.deepcopy(reference)

    def check(self):
        storage_path = self.directory / "storage-metrics.json"
        write(storage_path, self.storage)
        self.proof["storage_metrics"]["sha256"] = sha(storage_path)
        write(self.directory / "verified.json", self.proof)
        manifest = {}
        cleanup.check_verification(
            self.case,
            {
                "verification_id": VERIFY,
                "verification_sha256": sha(self.directory / "verified.json"),
            },
            self.metadata,
            manifest,
            0,
        )
        return manifest

    def test_old_seed_can_be_reverified_by_new_native_engine(self):
        self.metadata["duckdb_version"] = "v1.5.5"
        self.bind()
        self.assertTrue(
            any(name.endswith("native-versions.json") for name in self.check())
        )

    def test_legacy_without_refs_is_allowed_but_new_metadata_requires_them(self):
        self.check()
        self.metadata["duckdb_version"] = "v2.0.1"
        with self.assertRaisesRegex(RuntimeError, "version evidence is required"):
            self.check()

    def test_changed_document_is_rejected_even_when_outer_proof_is_rehashed(self):
        self.bind()
        self.versions["engine"] = "v1.5.5"
        write(self.directory / "native-versions.json", self.versions)
        with self.assertRaisesRegex(RuntimeError, "version evidence changed"):
            self.check()

    def test_both_refs_must_match_and_use_exact_filename(self):
        self.bind()
        self.storage["native_versions"]["sha256"] = "c" * 64
        with self.assertRaisesRegex(RuntimeError, "version references differ"):
            self.check()
        for reference in (self.proof, self.storage):
            reference["native_versions"] = {
                "file": "../native-versions.json",
                "sha256": "a" * 64,
            }
        with self.assertRaisesRegex(RuntimeError, "version references differ"):
            self.check()

    def test_native_engine_and_go_binding_are_checked_together(self):
        for engine, binding in (("v9.0.0", "v2.20000.0"), ("v2.0.1", "v2.10505.0")):
            with self.subTest(engine=engine, binding=binding):
                self.versions.update(engine=engine, duckdb_go_version=binding)
                self.bind()
                with self.assertRaisesRegex(RuntimeError, "engine/binding identity"):
                    self.check()

    def test_legacy_native_engine_binding_remains_supported(self):
        self.versions.update(engine="v1.5.5", duckdb_go_version="v2.10505.0")
        for extension in self.versions["extensions"]:
            extension["install_path"] = extension["install_path"].replace(
                "v2.0.1", "v1.5.5"
            )
        self.bind()
        self.check()

    def test_extension_set_path_flags_and_hashes_are_not_trusted(self):
        original = copy.deepcopy(self.versions)
        for key, value in (
            ("name", "httpfs"),
            ("version", "not-a-revision"),
            ("sha256", "missing"),
            ("installed", 1),
            ("loaded", "true"),
            (
                "install_path",
                "/opt/duckdb/extensions/v2.0.1/linux_arm64/../avro.duckdb_extension",
            ),
        ):
            with self.subTest(key=key):
                self.versions = copy.deepcopy(original)
                self.versions["extensions"][0][key] = value
                self.bind()
                with self.assertRaisesRegex(RuntimeError, "native extension"):
                    self.check()


def storage_capture(volume):
    return {
        "Id": "a" * 64,
        "Config": {"Labels": {"com.docker.compose.service": "storage"}},
        "State": {"Running": True, "Health": {"Status": "healthy"}, "Pid": 20},
        "Mounts": [{
            "Type": "volume",
            "Destination": "/data",
            "Name": volume["Name"],
            "Source": volume["Mountpoint"],
            "RW": True,
        }],
    }


class EvidenceGates(unittest.TestCase):
    def setUp(self):
        self.temp = tempfile.TemporaryDirectory()
        self.addCleanup(self.temp.cleanup)
        self.root = Path(self.temp.name).resolve()
        self.patch = patch.object(control, "ROOT", self.root)
        self.patch.start()
        self.addCleanup(self.patch.stop)
        self.case, self.metadata = fixture(self.root)
        self.stamp = cleanup.fixture_stamp([(self.case, self.metadata)])

    def test_complete_case_passes_with_both_csv_and_proof_files(self):
        proof = cleanup.check_case(self.case, self.stamp)
        self.assertEqual(proof["run_id"], RUN)
        self.assertTrue(
            any(name.endswith("duckdb-proof.json") for name in proof["artifacts"])
        )
        self.assertTrue(
            any(name.endswith("clickhouse-rows.csv") for name in proof["artifacts"])
        )

    def test_failed_or_missing_case_cannot_authorize_cleanup(self):
        for name in ("failure.json", "cleanup-errors.json"):
            write(self.case / name, {"error": "preserve"})
            with self.assertRaisesRegex(RuntimeError, "failed recovery"):
                cleanup.check_case(self.case, self.stamp)
            (self.case / name).unlink()
        (self.case / "result.json").unlink()
        with self.assertRaises(FileNotFoundError):
            cleanup.check_case(self.case, self.stamp)

    def test_mutated_or_added_witness_is_not_ignored(self):
        workload = self.case / ("recovery-" + RUN)
        path = workload / "writer-000.jsonl"
        original = path.read_bytes()
        path.write_bytes(original + b"{}\n")
        with self.assertRaisesRegex(RuntimeError, "witness bytes changed"):
            cleanup.check_case(self.case, self.stamp)
        path.write_bytes(original)
        (workload / "unregistered.jsonl").write_text("{}\n")
        with self.assertRaisesRegex(RuntimeError, "witness file set changed"):
            cleanup.check_case(self.case, self.stamp)

    def test_wrong_actor_completion_identity_fails(self):
        path = self.case / ("recovery-" + RUN) / "reader-000-ended.json"
        value = json.loads(path.read_text())
        value["run_id"] = OTHER
        write(path, value)
        with self.assertRaisesRegex(RuntimeError, "actor completion identity"):
            cleanup.check_case(self.case, self.stamp)

    def test_reused_native_container_cannot_prove_two_client_fences(self):
        first, second, *_ = sorted((self.case / "processes").iterdir())
        container = json.loads((first / "started.json").read_text())["id"]
        for name in ("started.json", "ended.json"):
            path = second / name
            value = json.loads(path.read_text())
            value["id"] = container
            write(path, value)
        with self.assertRaisesRegex(RuntimeError, "matching positive fencing"):
            cleanup.check_case(self.case, self.stamp)

    def test_corrupt_csv_or_standalone_engine_proof_fails(self):
        directory = self.case / ("recovery-" + RUN) / "verifications" / VERIFY
        csv = directory / "duckdb-rows.csv"
        body = csv.read_bytes()
        csv.write_bytes(body + b"corrupt")
        with self.assertRaisesRegex(RuntimeError, "CSV/proof changed"):
            cleanup.check_case(self.case, self.stamp)

        csv.write_bytes(body)
        path = directory / "clickhouse-proof.json"
        value = json.loads(path.read_text())
        value["proof"]["rows_verified"] += 1
        write(path, value)
        with self.assertRaisesRegex(RuntimeError, "CSV/proof changed"):
            cleanup.check_case(self.case, self.stamp)

    def test_native_storage_measurement_is_bound_to_verification(self):
        path = (
            self.case
            / ("recovery-" + RUN)
            / "verifications"
            / VERIFY
            / "storage-metrics.json"
        )
        path.write_text("{}\n")
        with self.assertRaisesRegex(
            RuntimeError, "storage measurement evidence changed"
        ):
            cleanup.check_case(self.case, self.stamp)

    def test_snapshot_identity_cannot_round_to_a_different_integer(self):
        directory = self.case / ("recovery-" + RUN) / "verifications" / VERIFY
        verified = directory / "verified.json"
        stored = directory / "storage-metrics.json"
        proof = json.loads(verified.read_text())
        storage = json.loads(stored.read_text())
        proof["qualification_issues"] = None
        snapshot = {"snapshot_id": 9007199254740993}
        proof["snapshot"] = snapshot
        proof["storage_metrics"]["snapshot"] = snapshot

        def reference():
            write(stored, storage)
            proof["storage_metrics"]["sha256"] = sha(stored)
            write(verified, proof)
            return {"verification_id": VERIFY, "verification_sha256": sha(verified)}

        storage["snapshot"] = snapshot
        cleanup.check_verification(self.case, reference(), self.metadata, {}, 0)
        storage["snapshot"] = {"snapshot_id": float(snapshot["snapshot_id"])}
        manifest = {}
        with self.assertRaisesRegex(RuntimeError, "storage measurement identity differs"):
            cleanup.check_verification(self.case, reference(), self.metadata, manifest, 0)
        self.assertEqual(manifest, {})

    def test_stale_original_requires_new_receipt_after_later_fixture(self):
        newer = fixture(self.root, OTHER, created=2000)
        stamp = cleanup.fixture_stamp([(self.case, self.metadata), newer])
        with self.assertRaisesRegex(RuntimeError, "explicit verify-history"):
            cleanup.check_case(self.case, stamp)
        directory = reverify_receipt(self.case, stamp, identifier=THIRD)
        proof = cleanup.check_case(self.case, stamp)
        self.assertEqual(proof["verification_id"], THIRD)
        self.assertTrue((directory / "receipt.json").exists())
        self.assertEqual(
            json.loads((self.case / "result.json").read_text())["verification_id"],
            VERIFY,
        )

    def test_wrong_receipt_identity_cannot_replace_original(self):
        directory = reverify_receipt(self.case, self.stamp)
        path = directory / "receipt.json"
        value = json.loads(path.read_text())
        value["run_id"] = THIRD
        write(path, value)
        with self.assertRaisesRegex(RuntimeError, "receipt identity"):
            cleanup.check_case(self.case, self.stamp)

    def test_stale_receipt_fingerprint_fails_after_another_case(self):
        reverify_receipt(self.case, self.stamp)
        newer = fixture(self.root, THIRD, created=3000)
        stamp = cleanup.fixture_stamp([(self.case, self.metadata), newer])
        with self.assertRaisesRegex(RuntimeError, "stale reverification"):
            cleanup.check_case(self.case, stamp)

    def test_latest_incomplete_reverification_blocks_cleanup(self):
        directory = self.case / "reverifications" / OTHER
        write(
            directory / "invocation.json",
            {"run_id": RUN, "verification_id": OTHER, "started_ns": 10000},
        )
        with self.assertRaises(FileNotFoundError):
            cleanup.check_case(self.case, self.stamp)

    def test_same_start_cannot_hide_a_failed_reverification(self):
        verified = reverify_receipt(self.case, self.stamp, identifier=OTHER)
        competing = self.case / "reverifications" / THIRD
        invocation = json.loads((verified / "invocation.json").read_text())
        write(competing / "invocation.json", invocation | {"verification_id": THIRD})
        write(competing / "receipt.json", {"passed": False})
        with self.assertRaisesRegex(RuntimeError, "start is ambiguous"):
            cleanup.check_case(self.case, self.stamp)

    def test_index_refuses_duplicate_torn_and_deleted_registered_case(self):
        with self.assertRaisesRegex(RuntimeError, "already registered"):
            cleanup.register_fixture(self.case)
        index = self.root / "results/fixture-index.jsonl"
        original = index.read_bytes()
        index.write_bytes(original + b"{")
        with self.assertRaisesRegex(RuntimeError, "torn fixture index"):
            cleanup.index_records()
        index.write_bytes(original)
        shutil.rmtree(self.case)
        with self.assertRaises(FileNotFoundError):
            cleanup.cases_by_volume()

    def test_unregistered_directory_blocks_cleanup(self):
        (self.case.parent / OTHER).mkdir()
        with self.assertRaisesRegex(RuntimeError, "missing or unregistered"):
            cleanup.cases_by_volume()

    def test_index_refuses_duplicate_fields_and_dangling_links(self):
        index = self.root / "results/fixture-index.jsonl"
        original = index.read_bytes()
        index.write_bytes(b'{"version": 1, ' + original[1:])
        with self.assertRaisesRegex(RuntimeError, "duplicate key"):
            cleanup.index_records()
        index.unlink()
        index.symlink_to("absent-fixture-index")
        with self.assertRaisesRegex(RuntimeError, "symlinked evidence"):
            cleanup.index_records()
        self.assertTrue(index.is_symlink())

    def test_case_refuses_nul_even_with_matching_index_digest(self):
        case_metadata = self.case / "case.json"
        case_metadata.write_bytes(case_metadata.read_bytes() + b"\0trailing bytes")
        index = self.root / "results/fixture-index.jsonl"
        record = json.loads(index.read_bytes()) | {"case_sha256": sha(case_metadata)}
        index.write_text(json.dumps(record) + "\n")
        with self.assertRaisesRegex(RuntimeError, "NUL in fixture registry"):
            cleanup.cases_by_volume()

    def test_invalid_timestamps_still_change_fingerprint_without_moving_cutoff(self):
        workload = self.case / ("recovery-" + self.case.name)
        for suffix, value in (
            (".json", b'{"ended_ns":999999}\0garbage'),
            (".json", b'\xef\xbb\xbf{"ended_ns":999999}'),
            (".jsonl", b'{"ended_ns":999999}\0garbage\n'),
        ):
            with self.subTest(suffix=suffix, value=value):
                (workload / ("diagnostic" + suffix)).write_bytes(value)
                current = cleanup.fixture_stamp([(self.case, self.metadata)])
                self.assertNotEqual(current["fingerprint"], self.stamp["fingerprint"])
                self.assertEqual(current["latest_operation_ns"], self.stamp["latest_operation_ns"])

    def test_closed_fixture_checks_are_offline(self):
        checked = cleanup.check_histories()
        directory = self.root / "results/lifecycle" / OTHER
        fixtures = [
            {
                "volume": self.metadata["volume"],
                "cases": checked[cleanup.volume_key(self.metadata["volume"])],
            }
        ]
        write(
            directory / "intent.json", {"action": "docker-down", "fixtures": fixtures}
        )
        write(
            directory / "receipt.json",
            {
                "action": "docker-down",
                "passed": True,
                "project": control.PROJECT,
                "intent_sha256": sha(directory / "intent.json"),
                "fixtures": fixtures,
                "after": {"containers": [], "volumes": [], "networks": []},
                "image_tags_after": {},
            },
        )
        with patch.object(
            control,
            "call",
            side_effect=AssertionError("no Docker/native query allowed"),
        ):
            self.assertEqual(cleanup.check_histories(require_closure=True), checked)

        receipt_path = directory / "receipt.json"
        valid_receipt = json.loads(receipt_path.read_text())
        write(receipt_path, valid_receipt | {"after": {}})
        with self.assertRaisesRegex(RuntimeError, "all lifecycle resource categories"):
            cleanup.check_histories(require_closure=True)
        write(directory / "intent.json", {"action": "down", "fixtures": fixtures})
        write(receipt_path, valid_receipt | {"intent_sha256": sha(directory / "intent.json")})
        with self.assertRaisesRegex(RuntimeError, "invalid closed-fixture"):
            cleanup.check_histories(require_closure=True)

    def test_failed_case_blocks_destructive_commands(self):
        write(self.case / "failure.json", {"error": "native corruption"})
        with (
            patch.object(
                cleanup,
                "project_inventory",
                return_value={"containers": [], "volumes": [], "networks": []},
            ),
            patch.object(control, "call") as mutation,
        ):
            with self.assertRaisesRegex(RuntimeError, "failed recovery"):
                cleanup.teardown("docker-down")
        mutation.assert_not_called()

    def test_unknown_native_uuid_blocks_deletion(self):
        volume = self.metadata["volume"] | {
            "Labels": {"com.docker.compose.volume": "storage"}
        }
        storage = storage_capture(volume)
        with (
            patch.object(
                cleanup,
                "project_inventory",
                return_value={
                    "containers": [storage],
                    "volumes": [volume],
                    "networks": [],
                },
            ),
            patch.object(
                cleanup, "catalog_recoveries", return_value={OTHER: "unregistered"}
            ),
            patch.object(control, "call") as mutation,
        ):
            with self.assertRaisesRegex(RuntimeError, "catalog UUIDs differ"):
                cleanup.teardown("docker-down")
        mutation.assert_not_called()


class LifecycleControls(unittest.TestCase):
    def test_owned_catalog_must_mount_the_selected_volume(self):
        volume = {"Name": "storage", "CreatedAt": "today", "Mountpoint": "/owned"}
        capture = storage_capture(volume)
        cleanup.check_catalog_mount(capture, cleanup.volume_key(volume))
        capture["Mounts"][0]["Name"] = "different-volume"
        with self.assertRaisesRegex(RuntimeError, "selected writable storage volume"):
            cleanup.check_catalog_mount(capture, cleanup.volume_key(volume))

    def test_docker_down_refuses_unadmitted_volume_with_configured_name(self):
        declared = {"storage": {"name": "owned_storage"}}
        empty = {"containers": [], "volumes": [], "networks": []}

        def read_only(command, **_):
            if command == ["docker", "volume", "ls", "-q"]:
                return "unrelated\nowned_storage\n"
            if command[-3:] == ["config", "--format", "json"]:
                return json.dumps({"services": dict.fromkeys(cleanup.SERVICES), "volumes": declared})
            raise AssertionError("unexpected lifecycle mutation: " + str(command))

        with (
            patch.object(cleanup, "cases_by_volume", return_value={}),
            patch.object(cleanup, "project_inventory", return_value=empty),
            patch.object(cleanup, "check_histories", return_value={}),
            patch.object(cleanup, "image_inventory", return_value={}),
            patch.object(control, "call", side_effect=read_only),
            self.assertRaisesRegex(RuntimeError, "outside the admitted project"),
        ):
            cleanup.teardown("docker-down")

    def test_down_retains_storage_container_and_network_id(self):
        volume = {"Name": "storage", "CreatedAt": "today", "Mountpoint": "/owned"}
        before = {"containers": [storage_capture(volume)], "volumes": [volume],
                  "networks": [{"Id": "b" * 64}]}
        self.assertIs(cleanup.check_lifecycle("after", action="down", before=before, after=before), True)
        for discarded in ("containers", "networks"):
            with (
                self.subTest(discarded=discarded),
                self.assertRaisesRegex(RuntimeError, "changed retained storage or networks"),
            ):
                cleanup.check_lifecycle(
                    "after", action="down", before=before, after=before | {discarded: []}
                )

    def test_inventory_rejects_wrong_resource_identity_before_cleanup(self):
        label = "com.docker.compose.project"
        network = {
            "Id": "a" * 64,
            "Labels": {label: control.PROJECT, "com.docker.compose.network": "default"},
        }
        inventory = {"containers": [], "volumes": [], "networks": [network]}
        listed = {"containers": [], "volumes": [], "networks": ["a" * 64]}

        def check():
            return cleanup.check_lifecycle(
                "inventory", inventory=inventory, listed=listed, project=control.PROJECT,
                services=sorted(cleanup.SERVICES),
            )

        self.assertIs(check(), True)
        network["Id"] = "b" * 64
        with self.assertRaisesRegex(RuntimeError, "differ from listing"):
            check()
        network["Id"] = "a" * 64
        network["Labels"][label] = "another-checkout"
        with self.assertRaisesRegex(RuntimeError, "another project"):
            check()

    def test_application_remnant_needs_zero_pid_before_id_is_returned(self):
        entry = {
            "Id": "a" * 64,
            "Config": {"Labels": {"com.docker.compose.service": "runner"}},
            "State": {"Running": False, "Pid": 10},
        }
        inventory = {"containers": [entry]}
        with self.assertRaisesRegex(RuntimeError, "remains running"):
            cleanup.check_lifecycle("remnants", inventory=inventory)
        entry["State"]["Pid"] = 0
        self.assertEqual(cleanup.check_lifecycle("remnants", inventory=inventory), ["a" * 64])

    def test_unsupported_python_stops_before_any_native_or_teardown_call(self):
        with (
            patch.object(cleanup.sys, "version_info", (3, 9)),
            patch.object(control, "local_docker") as native,
            patch.object(cleanup, "teardown") as destroy,
        ):
            with self.assertRaisesRegex(RuntimeError, "Python 3.11"):
                cleanup.main()
        native.assert_not_called()
        destroy.assert_not_called()

    def test_catalog_uses_only_static_local_oauth_and_never_follows_redirects(self):
        token = json.dumps({"access_token": "local.token"}) + "\n200"
        namespaces = json.dumps({"namespaces": [["lab"]]}) + "\n200"
        tables = (
            json.dumps(
                {
                    "identifiers": [
                        {"namespace": ["lab"], "name": "recovery_" + uuid.UUID(RUN).hex}
                    ]
                }
            )
            + "\n200"
        )
        metadata = (
            json.dumps(
                {"metadata": {"format-version": 2, "table-uuid": "native-table"}}
            )
            + "\n200"
        )
        with patch.object(
            control, "call", side_effect=[token, namespaces, tables, metadata]
        ) as native:
            self.assertEqual(
                cleanup.catalog_recoveries({"Id": "owned-storage"}),
                {RUN: "native-table"},
            )
        for recorded in native.call_args_list:
            arguments = recorded.args[0]
            self.assertEqual(
                arguments[:5], ["docker", "exec", "owned-storage", "curl", "-q"]
            )
            self.assertNotIn("--location", arguments)
            self.assertIn("--max-filesize", arguments)
            self.assertTrue(arguments[-1].startswith("http://127.0.0.1:8181/v1/"))
        self.assertIn(
            "client_id=demo&client_secret=demo", native.call_args_list[0].args[0][-2]
        )

    def test_catalog_rejects_redirect_and_header_injection_token(self):
        for response in (
            "{}\n302",
            json.dumps({"access_token": "bad\r\nHeader: injected"}) + "\n200",
            json.dumps({"access_token": "x" * 65537}) + "\n200",
        ):
            with (
                self.subTest(response=response),
                patch.object(control, "call", return_value=response) as native,
            ):
                with self.assertRaises(RuntimeError):
                    cleanup.catalog_recoveries({"Id": "owned-storage"})
                native.assert_called_once()

    def test_empty_current_fixture_does_not_launch_a_verifier(self):
        volume = {
            "Name": "owned",
            "CreatedAt": "now",
            "Mountpoint": "/owned",
            "Labels": {"com.docker.compose.volume": "storage"},
        }
        with tempfile.TemporaryDirectory() as directory, ExitStack() as stack:
            stack.enter_context(
                patch.object(control, "ROOT", Path(directory).resolve())
            )
            stack.enter_context(
                patch.object(
                    cleanup,
                    "project_inventory",
                    return_value={
                        "containers": [],
                        "volumes": [volume],
                        "networks": [],
                    },
                )
            )
            stack.enter_context(
                patch.object(
                    control, "service", side_effect=[storage_capture(volume), {"Id": "query"}]
                )
            )
            stack.enter_context(
                patch.object(cleanup, "catalog_recoveries", return_value={})
            )
            sampler = stack.enter_context(patch.object(cleanup, "ResourceSampler"))
            self.assertEqual(cleanup.verify_history(), {})
            sampler.assert_not_called()

    def test_interruption_stops_current_verifier_and_never_starts_next_case(self):
        with tempfile.TemporaryDirectory() as directory, ExitStack() as stack:
            root = Path(directory).resolve()
            stack.enter_context(patch.object(control, "ROOT", root))
            case, metadata = fixture(root)
            later, _ = fixture(root, OTHER, created=2000)
            volume = metadata["volume"] | {
                "Labels": {"com.docker.compose.volume": "storage"}
            }
            stack.enter_context(
                patch.object(
                    cleanup,
                    "project_inventory",
                    return_value={
                        "containers": [],
                        "volumes": [volume],
                        "networks": [],
                    },
                )
            )
            stack.enter_context(
                patch.object(
                    control, "service", side_effect=[storage_capture(volume), {"Id": "query"}]
                )
            )
            stack.enter_context(
                patch.object(
                    cleanup,
                    "catalog_recoveries",
                    return_value={RUN: "first", OTHER: "second"},
                )
            )
            stopped = stack.enter_context(patch.object(control, "stop_actors"))
            sampler = Mock()
            sampler.close.return_value = ([], {})
            stack.enter_context(
                patch.object(cleanup, "ResourceSampler", return_value=sampler)
            )
            original = KeyboardInterrupt("stop requested")
            stack.enter_context(
                patch.object(cleanup, "check_case", side_effect=original)
            )
            tool = stack.enter_context(patch.object(control, "tool"))
            with self.assertRaises(KeyboardInterrupt) as raised:
                cleanup.verify_history()
            self.assertIs(raised.exception, original)
            sampler.close.assert_called_once()
            stopped.assert_called_once()
            tool.assert_not_called()
            (receipt,) = (case / "reverifications").glob("*/receipt.json")
            self.assertFalse(json.loads(receipt.read_text())["passed"])
            self.assertFalse(list((later / "reverifications").glob("*")))

    def test_history_verification_publishes_receipt_after_final_client_observations(
        self,
    ):
        with tempfile.TemporaryDirectory() as directory, ExitStack() as stack:
            root = Path(directory).resolve()
            stack.enter_context(patch.object(control, "ROOT", root))
            case, metadata = fixture(root)
            original = (case / "result.json").read_bytes()
            volume = metadata["volume"] | {
                "Labels": {"com.docker.compose.volume": "storage"}
            }
            inventory = {"containers": [], "volumes": [volume], "networks": []}
            sampler = Mock()
            sampler.close.return_value = ([], {})
            stack.enter_context(
                patch.object(cleanup, "project_inventory", return_value=inventory)
            )
            stack.enter_context(
                patch.object(
                    cleanup, "catalog_recoveries", return_value={RUN: "native-" + RUN}
                )
            )
            stack.enter_context(
                patch.object(
                    control, "service", side_effect=[storage_capture(volume), {"Id": "query"}]
                )
            )
            stack.enter_context(
                patch.object(cleanup, "ResourceSampler", return_value=sampler)
            )
            stack.enter_context(patch.object(control, "profile", return_value={}))

            def tool(case, command, clients, sampler, plan, *, verification):
                reference = write_verification(case, verification, 1000)
                actor = Mock(role="tool-reverify")
                clients["tool-reverify"] = actor
                return reference

            def proof(case, identifier):
                path = (
                    case
                    / ("recovery-" + case.name)
                    / "verifications"
                    / identifier
                    / "verified.json"
                )
                return {"verification_id": identifier, "verification_sha256": sha(path)}

            def stopped(case, clients, sampler):
                # A final observation must precede manifest capture; this mutates an already-fenced process log only.
                path = next((case / "processes").iterdir()) / "last-observation.log"
                path.write_text("positively fenced\n")

            stack.enter_context(patch.object(control, "tool", side_effect=tool))
            stack.enter_context(
                patch.object(control, "verification_proof", side_effect=proof)
            )
            stack.enter_context(
                patch.object(control, "stop_actors", side_effect=stopped)
            )
            checked = cleanup.verify_history()
            self.assertEqual((case / "result.json").read_bytes(), original)
            (receipt,) = (case / "reverifications").glob("*/receipt.json")
            value = json.loads(receipt.read_text())
            self.assertTrue(value["passed"])
            self.assertTrue(
                any(
                    path.endswith("last-observation.log") for path in value["artifacts"]
                )
            )
            self.assertEqual(
                checked[cleanup.volume_key(metadata["volume"])][0]["verification_id"],
                value["verification_id"],
            )
            sampler.close.assert_called_once()

    def test_wrong_image_owner_never_authorizes_removal(self):
        value = {
            "Id": "foreign",
            "Config": {"Labels": {"org.examples.owner": "another-example"}},
        }
        with patch.object(
            control, "call", side_effect=["image-id", json.dumps([value])]
        ) as call:
            with self.assertRaisesRegex(RuntimeError, "ownership label"):
                cleanup.image_inventory()
        self.assertFalse(any("rm" in item.args[0] for item in call.call_args_list))

    def test_remaining_owned_resource_is_not_successful_teardown(self):
        before = {"containers": [], "volumes": [], "networks": []}
        after = before | {"volumes": [{"Name": "still-owned"}]}
        with tempfile.TemporaryDirectory() as directory, ExitStack() as stack:
            root = Path(directory).resolve()
            stack.enter_context(patch.object(control, "ROOT", root))
            stack.enter_context(
                patch.object(cleanup, "cases_by_volume", return_value={})
            )
            stack.enter_context(
                patch.object(cleanup, "project_inventory", side_effect=[before, after])
            )
            stack.enter_context(
                patch.object(cleanup, "image_inventory", return_value={})
            )
            stack.enter_context(
                patch.object(
                    control,
                    "call",
                    side_effect=lambda command, **_: ""
                    if command == ["docker", "volume", "ls", "-q"]
                    else json.dumps({"services": dict.fromkeys(cleanup.SERVICES)}),
                )
            )
            with self.assertRaisesRegex(RuntimeError, "remain after teardown"):
                cleanup.teardown("docker-down")
            self.assertFalse(list((root / "results").glob("lifecycle/*/receipt.json")))
            self.assertTrue(list((root / "results").glob("lifecycle/*/intent.json")))

    def test_same_lock_remains_open_during_checks_and_teardown(self):
        with tempfile.TemporaryDirectory() as directory, ExitStack() as stack:
            root = Path(directory).resolve()
            held = []
            stack.enter_context(patch.object(control, "ROOT", root))
            stack.enter_context(
                patch.object(
                    cleanup.fcntl,
                    "flock",
                    side_effect=lambda fd, _: held.append(
                        fd.fileno() if hasattr(fd, "fileno") else fd
                    ),
                )
            )
            stack.enter_context(patch.object(control, "local_docker"))
            stack.enter_context(
                patch.object(
                    cleanup.sys if hasattr(cleanup, "sys") else __import__("sys"),
                    "argv",
                    ["cleanup", "docker-down"],
                )
            )

            def destroy(action):
                self.assertEqual(action, "docker-down")
                self.assertEqual(len(held), 1)
                os.fstat(held[0])

            stack.enter_context(patch.object(cleanup, "teardown", side_effect=destroy))
            cleanup.main()
            with self.assertRaises(OSError):
                os.fstat(held[0])


class CompoundDispatchTests(unittest.TestCase):
    def test_catalog_snapshot_preserves_native_int64(self):
        identifier = 2**60 + 17
        replies = [
            {"access_token": "local.token"},
            {"namespaces": [["lab"]]},
            {
                "identifiers": [
                    {"namespace": ["lab"], "name": "recovery_" + uuid.UUID(RUN).hex}
                ]
            },
            {
                "metadata-location": "s3://warehouse/metadata/v1.json",
                "metadata": {
                    "format-version": 2,
                    "table-uuid": "native-table",
                    "current-snapshot-id": identifier,
                },
            },
        ]
        with patch.object(
            control, "call", side_effect=[json.dumps(r) + "\n200" for r in replies]
        ):
            self.assertEqual(
                cleanup.catalog_recoveries({"Id": "owned"}, snapshots=True),
                {
                    RUN: {
                        "table_uuid": "native-table",
                        "snapshot_id": identifier,
                        "metadata_location": "s3://warehouse/metadata/v1.json",
                    }
                },
            )

    def test_catalog_snapshot_requires_complete_exact_identity(self):
        for identifier, location in (
            (None, "s3://warehouse/x"),
            (2.0, "s3://warehouse/x"),
            (-1, "s3://warehouse/x"),
            (17, ""),
        ):
            with self.subTest(identifier=identifier, location=location):
                replies = [
                    {"access_token": "local.token"},
                    {"namespaces": [["lab"]]},
                    {
                        "identifiers": [
                            {
                                "namespace": ["lab"],
                                "name": "recovery_" + uuid.UUID(RUN).hex,
                            }
                        ]
                    },
                    {
                        "metadata-location": location,
                        "metadata": {
                            "format-version": 2,
                            "table-uuid": "native-table",
                            "current-snapshot-id": identifier,
                        },
                    },
                ]
                with (
                    patch.object(
                        control,
                        "call",
                        side_effect=[json.dumps(r) + "\n200" for r in replies],
                    ),
                    self.assertRaises(RuntimeError),
                ):
                    cleanup.catalog_recoveries({"Id": "owned"}, snapshots=True)

    def test_identified_failure_uses_preservation_not_healthy_case_qualification(self):
        case = control.ROOT / "results/production" / cleanup.COMPOUND_ARCHIVE_ID
        expected = {"original_status": "failed", "data_preservation_passed": True}
        with (
            patch(
                "compound_archive.preserved_case", return_value=expected
            ) as preserved,
            patch.object(
                cleanup,
                "base_artifacts",
                side_effect=AssertionError("must not qualify failed live run"),
            ),
        ):
            self.assertEqual(cleanup.check_case(case, {"fingerprint": "p"}), expected)
        preserved.assert_called_once_with(
            case, {"fingerprint": "p"}, require_fresh=True
        )

    def test_failed_fingerprint_requires_original_failure_at_its_pinned_id(self):
        with tempfile.TemporaryDirectory() as temp:
            root = Path(temp).resolve()
            with patch.object(control, "ROOT", root):
                case, metadata = fixture(root, cleanup.COMPOUND_ARCHIVE_ID)
                with self.assertRaisesRegex(RuntimeError, "original failed case identity"):
                    cleanup.fixture_stamp([(case, metadata)])

    def verify(self, failure=None):
        case = control.ROOT / "results/production" / cleanup.COMPOUND_ARCHIVE_ID
        with (
            patch.object(cleanup, "project_inventory", return_value={}),
            patch.object(
                cleanup, "cases_by_volume", return_value={"volume": [(case, {})]}
            ),
            patch.object(cleanup, "current_volume", return_value="volume"),
            patch.object(control, "service", return_value={}),
            patch.object(cleanup, "check_catalog_mount"),
            patch.object(
                cleanup, "catalog_recoveries", return_value={case.name: "native"}
            ),
            patch.object(cleanup, "fixture_stamp", return_value={"fingerprint": "p"}),
            patch.object(cleanup, "check_case", side_effect=failure),
            patch.object(cleanup, "check_histories", return_value="closed"),
            patch.object(
                cleanup,
                "ResourceSampler",
                side_effect=AssertionError("no new normal verifier"),
            ),
            patch.object(control, "tool") as tool,
        ):
            result = cleanup.verify_history()
        tool.assert_not_called()
        return result

    def test_history_replays_terminal_preservation_without_new_normal_actor(self):
        self.assertEqual(self.verify(), "closed")

    def test_missing_or_invalid_preservation_still_blocks_history(self):
        with self.assertRaisesRegex(RuntimeError, "history re-verification failed"):
            self.verify(RuntimeError("preservation incomplete"))

    def test_other_failed_cases_do_not_get_the_exception(self):
        case = control.ROOT / "results/production" / str(uuid.uuid4())
        with (
            patch.object(cleanup, "load", return_value={}),
            patch.object(
                cleanup, "base_artifacts", side_effect=RuntimeError("unqualified case")
            ),
            patch(
                "compound_archive.preserved_case",
                side_effect=AssertionError("wrong case"),
            ),
            self.assertRaisesRegex(RuntimeError, "unqualified case"),
        ):
            cleanup.check_case(case, {})


if __name__ == "__main__":
    unittest.main()
