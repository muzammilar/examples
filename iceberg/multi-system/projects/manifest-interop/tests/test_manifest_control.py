"""Filesystem/decision controls; native engine probes run only through Make."""

import copy
import json
import os
from pathlib import Path
import tempfile
import unittest
from unittest.mock import patch
from unittest.mock import Mock
import uuid

import manifest_control as manifest

requires_native = unittest.skipUnless(
    os.environ.get("MANIFEST_NATIVE_TEST") == "1",
    "Native assessor controls run through make check-probe-replay",
)

RUN = "5742e029-c49e-4e57-8832-ddc6495e1e8d"
TABLE_UUID = "c530feb6-32f9-4738-89bc-df2e8683c852"
PREFIX = f"/warehouse/lab/recovery_{uuid.UUID(RUN).hex}-{TABLE_UUID}/metadata/"
STATE = {"Running": False, "Pid": 0, "OOMKilled": False, "ExitCode": 1}
REQUESTS = [
    {
        "action": action,
        "method": "GET",
        "request_uri": PREFIX + "manifest-m0.avro",
        "signed_host": "127.0.0.1:9999",
        "ns": number,
    }
    for number, action in enumerate(
        ("manifest-connection-close-intent", "manifest-connection-closed"), 1
    )
]
ERROR = {
    "passed": False,
    "dropped_requests": 1,
    "error": "Server returned nothing: " + PREFIX + "manifest-m0.avro",
}


class AssessorBridge(unittest.TestCase):
    identity = {"binary_sha256": "binary", "source_sha256": "source"}

    def call(self, result, evidence=None):
        with patch.object(
            manifest, "require_assessor", return_value=self.identity
        ), patch.object(
            manifest, "assessor_identity", return_value=self.identity
        ), patch.object(
            manifest.subprocess, "run", return_value=result
        ):
            return manifest.outcome(
                "drop-data-manifest",
                STATE,
                ERROR,
                REQUESTS,
                "",
                10000,
                PREFIX,
                evidence=evidence,
            )

    def test_preflight_failure_precedes_docker_or_source_access(self):
        with patch.object(
            manifest, "require_assessor", side_effect=RuntimeError("stale")
        ), patch.object(manifest.control, "local_docker") as docker, patch.object(
            manifest, "source_fixture"
        ) as source:
            with self.assertRaisesRegex(RuntimeError, "stale"):
                manifest.run("unused")
            docker.assert_not_called()
            source.assert_not_called()

    def test_failed_backend_decision_and_streams_are_preserved(self):
        decision = dict(
            passed=False,
            native_query_passed=False,
            backend_contract_passed=False,
            reproduced_native_abort=True,
        )
        result = Mock(
            returncode=0, stdout=json.dumps(decision) + "\n", stderr="diagnostic\n"
        )
        with tempfile.TemporaryDirectory() as temporary:
            evidence = Path(temporary).resolve() / "assessment"
            self.assertEqual(self.call(result, evidence), decision)
            self.assertEqual((evidence / "stdout").read_text(), result.stdout)
            self.assertEqual((evidence / "stderr").read_text(), result.stderr)
            self.assertEqual(
                json.loads((evidence / "input.json").read_text())["requests"], REQUESTS
            )

    def test_native_rejection_preserves_evidence_and_raises(self):
        result = Mock(returncode=2, stdout="", stderr="invalid witness\n")
        with tempfile.TemporaryDirectory() as temporary:
            evidence = Path(temporary).resolve() / "assessment"
            with self.assertRaisesRegex(RuntimeError, "invalid witness"):
                self.call(result, evidence)
            self.assertEqual(
                json.loads((evidence / "completed.json").read_text())["returncode"], 2
            )
            self.assertEqual((evidence / "stderr").read_text(), result.stderr)

    def test_malformed_decision_and_changed_binary_are_rejected(self):
        result = Mock(returncode=0, stdout='{"passed":true}', stderr="")
        with self.assertRaisesRegex(RuntimeError, "invalid decision"):
            self.call(result)
        with patch.object(
            manifest, "require_assessor", return_value=self.identity
        ), patch.object(
            manifest, "assessor_identity", side_effect=[self.identity, {}]
        ), patch.object(
            manifest.subprocess, "run", return_value=result
        ):
            with self.assertRaisesRegex(RuntimeError, "changed during assessment"):
                manifest.outcome(
                    "drop-data-manifest", STATE, ERROR, REQUESTS, "", 10000, PREFIX
                )

    def test_timeout_partial_streams_are_retained(self):
        with tempfile.TemporaryDirectory() as temporary:
            evidence = Path(temporary).resolve() / "assessment"
            error = manifest.subprocess.TimeoutExpired(
                "assessor", 30, output=b"partial", stderr=b"stalled"
            )
            with patch.object(
                manifest, "require_assessor", return_value=self.identity
            ), patch.object(
                manifest, "assessor_identity", return_value=self.identity
            ), patch.object(
                manifest.subprocess, "run", side_effect=error
            ):
                with self.assertRaises(manifest.subprocess.TimeoutExpired):
                    manifest.outcome(
                        "drop-data-manifest",
                        STATE,
                        ERROR,
                        REQUESTS,
                        "",
                        10000,
                        PREFIX,
                        evidence=evidence,
                    )
            self.assertEqual((evidence / "stdout").read_text(), "partial")
            self.assertTrue((evidence / "failure.json").is_file())


@requires_native
class Outcomes(unittest.TestCase):
    def assess(
        self,
        state=None,
        report=None,
        requests=None,
        stderr="",
        mode="drop-data-manifest",
    ):
        return manifest.outcome(
            mode,
            STATE if state is None else state,
            ERROR if report is None else report,
            REQUESTS if requests is None else requests,
            stderr,
            10000,
            PREFIX,
        )

    def test_handled_error_passes_but_native_query_did_not(self):
        result = self.assess()
        self.assertTrue(result["passed"])
        self.assertFalse(result["native_query_passed"])
        self.assertTrue(result["expected_sql_error"])

    def test_native_abort_remains_a_failed_backend_result(self):
        result = manifest.outcome(
            "drop-data-manifest",
            STATE | {"ExitCode": 2},
            None,
            REQUESTS,
            "SIGABRT: Server returned nothing",
            10000,
            PREFIX,
        )
        self.assertFalse(result["passed"])
        self.assertFalse(result["backend_contract_passed"])
        self.assertTrue(result["reproduced_native_abort"])

    def test_success_wrong_error_and_unknown_process_are_rejected(self):
        for changes in (
            {"ExitCode": 0},
            {"Running": True},
            {"Pid": 22},
            {"OOMKilled": True},
            {"ExitCode": 137},
        ):
            with self.subTest(changes=changes), self.assertRaises(RuntimeError):
                self.assess(state=STATE | changes)
        with self.assertRaises(RuntimeError):
            self.assess(report=ERROR | {"error": "unrelated timeout"})

    def test_fault_witness_cannot_be_absent_foreign_unpaired_or_reversed(self):
        variants = [[], REQUESTS[1:]]
        for key, value in (
            ("method", "HEAD"),
            ("request_uri", "/foreign/m.avro"),
            ("request_uri", PREFIX + "snap-1.avro"),
            ("ns", 0),
            ("signed_host", "different"),
            ("error", "close failed"),
        ):
            changed = copy.deepcopy(REQUESTS)
            changed[1][key] = value
            variants.append(changed)
        for requests in variants:
            with self.subTest(requests=requests), self.assertRaises(RuntimeError):
                self.assess(requests=requests)

    def test_healthy_count_and_checksum_are_both_required(self):
        report = {
            "passed": True,
            "dropped_requests": 0,
            "rows": 10000,
            "amount_sum": 50005000,
        }
        self.assess(
            state=STATE | {"ExitCode": 0}, report=report, requests=[], mode="healthy"
        )
        for changes in (
            {"rows": 9999},
            {"amount_sum": 50004999},
            {"dropped_requests": 1},
            {"passed": False},
        ):
            with self.subTest(changes=changes), self.assertRaises(RuntimeError):
                self.assess(
                    state=STATE | {"ExitCode": 0},
                    report=report | changes,
                    requests=[],
                    mode="healthy",
                )


class SourceFixture(unittest.TestCase):
    def setUp(self):
        temporary = tempfile.TemporaryDirectory()
        self.addCleanup(temporary.cleanup)
        self.root = Path(temporary.name).resolve()
        self.case = self.root / "results" / "production" / RUN
        self.workload = self.case / ("recovery-" + RUN)
        self.inspection = str(uuid.uuid4())
        self.directory = self.workload / "observations" / self.inspection
        self.directory.mkdir(parents=True)
        self.config = {
            "version": 1,
            "run_id": RUN,
            "table": "recovery_" + uuid.UUID(RUN).hex,
            "seed_rows": 10000,
            "batch_rows": 10000,
        }
        self.write(self.workload / "config.json", self.config)
        self.metadata = {
            "volume": {"Name": "owned", "CreatedAt": "created", "Mountpoint": "/owned"}
        }
        self.write(self.case / "case.json", self.metadata)
        snapshot = {
            "table_uuid": TABLE_UUID,
            "snapshot_id": 9007199254740993,
            "metadata_location": "s3://warehouse"
            + PREFIX.removeprefix("/warehouse")
            + "v1.metadata.json",
        }
        self.proof = {
            "passed": True,
            "run_id": RUN,
            "config_sha256": manifest.cleanup.digest(self.workload / "config.json"),
            "phase": "before",
            "observation_id": self.inspection,
            "catalog": snapshot,
            "pin": {
                "observation_id": self.inspection,
                "snapshot": snapshot,
                "proof": {"rows": 10000, "seed_rows": 10000, "body_sha256": "a" * 64},
            },
        }
        self.write(self.directory / "inspection.json", self.proof)
        self.write(
            self.directory / "catalog.json",
            {
                "available": True,
                "run_id": RUN,
                "config_sha256": self.proof["config_sha256"],
                "load_table": {
                    "metadata-location": snapshot["metadata_location"],
                    "metadata": {
                        "table-uuid": TABLE_UUID,
                        "current-snapshot-id": snapshot["snapshot_id"],
                        "snapshots": [{"snapshot-id": snapshot["snapshot_id"]}],
                    },
                },
            },
        )
        for patcher in (
            patch.object(manifest.control, "ROOT", self.root),
            patch.object(
                manifest.cleanup,
                "cases_by_volume",
                return_value={"owned": [(self.case, self.metadata)]},
            ),
        ):
            patcher.start()
            self.addCleanup(patcher.stop)

    def write(self, path, value):
        path.write_text(json.dumps(value) + "\n")

    @requires_native
    def test_exact_registered_inspection_preserves_int64_pin(self):
        selected = manifest.source_fixture(self.case, inspection=self.inspection)
        self.assertEqual(selected[3]["snapshot_id"], 9007199254740993)
        self.assertEqual(selected[4], 10000)

    def test_outside_traversal_and_symlink_cases_are_rejected(self):
        linked = self.root / "results" / "linked"
        linked.symlink_to(self.case, target_is_directory=True)
        for path in (self.root, self.case / ".." / RUN, linked):
            with self.subTest(path=path), self.assertRaises(RuntimeError):
                manifest.source_fixture(path, inspection=self.inspection)

    @requires_native
    def test_failed_or_cross_config_inspection_is_not_a_data_fixture(self):
        for changes in ({"passed": False}, {"config_sha256": "b" * 64}):
            self.write(self.directory / "inspection.json", self.proof | changes)
            with self.assertRaises(RuntimeError):
                manifest.source_fixture(self.case, inspection=self.inspection)

    @requires_native
    def test_default_failed_case_cannot_select_a_diagnostic_verification(self):
        self.write(
            self.case / "result.json",
            {"passed": False, "verification_id": str(uuid.uuid4())},
        )
        with self.assertRaisesRegex(
            RuntimeError, "default source result must be successful"
        ):
            manifest.source_fixture(self.case)

    @requires_native
    def test_inspection_rejects_inexact_numeric_catalog_pin(self):
        source = self.directory / "catalog.json"
        raw = json.loads(source.read_text())
        raw["load_table"]["metadata"]["current-snapshot-id"] = 9007199254740992.0
        self.write(source, raw)
        with self.assertRaisesRegex(RuntimeError, "Non-integral"):
            manifest.source_fixture(self.case, inspection=self.inspection)

    @requires_native
    def test_inspection_rejects_metadata_names_the_probe_cannot_replay(self):
        raw_path = self.directory / "catalog.json"
        raw = json.loads(raw_path.read_text())
        snapshot = self.proof["catalog"]
        base = snapshot["metadata_location"].rsplit("/", 1)[0] + "/"
        for location in (
            base + "subdir/v1.metadata.json",
            base + "test[1].metadata.json",
            base + "test*.metadata.json",
            base + "test{1}.metadata.json",
            base + "v1.metadata.json?version=1",
            "S3" + base[2:] + "v1.metadata.json",
        ):
            with self.subTest(location=location):
                snapshot["metadata_location"] = location
                raw["load_table"]["metadata-location"] = location
                self.write(self.directory / "inspection.json", self.proof)
                self.write(raw_path, raw)
                with self.assertRaisesRegex(
                    RuntimeError, "outside the exact owned table"
                ):
                    manifest.source_fixture(self.case, inspection=self.inspection)

    def test_live_probe_rejects_float_snapshot_in_start_or_result(self):
        snapshot = self.proof["catalog"] | {"snapshot_id": 2**53}
        rounded = snapshot | {"snapshot_id": float(2**53)}
        self.assertEqual(rounded, snapshot)  # Python value equality is insufficient.
        engine = "v" + manifest.control.DUCKDB_VERSION
        value = {"State": STATE | {"StartedAt": "start"}, "RestartCount": 0}
        client = Mock(forced=False, aborted=False, initial=value)
        report = {
            "run_id": RUN,
            "config_sha256": self.proof["config_sha256"],
            "mode": "healthy",
            "native_engine_version": engine,
            "snapshot": snapshot,
        }
        for index, damaged in enumerate(("started", "result")):
            with self.subTest(damaged=damaged):
                directory = self.workload / f"manifest-probe-{index}"

                def start(*_):
                    directory.mkdir()
                    self.write(
                        directory / "native-version.json",
                        {"native_engine_version": engine},
                    )
                    for name in ("started", "result"):
                        saved = (
                            report | {"snapshot": rounded}
                            if name == damaged else report
                        )
                        self.write(directory / (name + ".json"), saved)
                    return client

                with (
                    patch.object(manifest.control, "start_client", side_effect=start),
                    patch.object(manifest.control, "wait_coverage"),
                    patch.object(manifest.control, "release"),
                    patch.object(manifest.control, "inspect_client", return_value=value),
                    patch.object(
                        manifest.control, "observe_client", return_value=(value, "", "")
                    ),
                    patch.object(manifest.control, "retain_end"),
                    patch.object(manifest, "outcome") as outcome,
                    self.assertRaisesRegex(
                        RuntimeError, "native probe report identity differs"
                    ),
                ):
                    manifest.run_probe(
                        self.case, "healthy", {"verification_timeout_seconds": 1},
                        snapshot, 10000, {}, Mock(), {}, {}, {}, {},
                    )
                outcome.assert_not_called()

    @requires_native
    def test_inspection_rejects_ambiguous_bytes_and_linked_parent(self):
        path = self.directory / "inspection.json"
        good = path.read_text()
        for raw, message in (
            (good.rstrip() + "\x00{}", "NUL byte"),
            (
                good.replace('"passed": true', '"passed": false, "passed": true'),
                "Duplicate key",
            ),
        ):
            with self.subTest(message=message):
                path.write_text(raw)
                with self.assertRaisesRegex(RuntimeError, message):
                    manifest.source_fixture(self.case, inspection=self.inspection)
        path.write_text(good)
        moved = self.directory.with_name("detached")
        self.directory.rename(moved)
        self.directory.symlink_to(moved, target_is_directory=True)
        with self.assertRaisesRegex(RuntimeError, "linked source fixture artifact"):
            manifest.source_fixture(self.case, inspection=self.inspection)

    @requires_native
    def test_verified_source_still_requires_the_full_recovery_gate(self):
        identifier = str(uuid.uuid4())
        directory = self.workload / "verifications" / identifier
        directory.mkdir(parents=True)
        path = directory / "verified.json"
        self.write(
            path,
            {
                "run_id": RUN,
                "passed": True,
                "diagnostic": False,
                "config_sha256": self.proof["config_sha256"],
                "snapshot": self.proof["catalog"],
                "exports": {"duckdb": {"proof": {"rows_verified": 10000}}},
            },
        )
        reference = {
            "verification_id": identifier,
            "verification_sha256": manifest.cleanup.digest(path),
        }
        self.write(self.case / "result.json", {"passed": True} | reference)
        with patch.object(manifest.cleanup, "check_verification") as canonical:
            selection = manifest.source_fixture(self.case)
            canonical.assert_called_once_with(
                self.case, reference, self.metadata, {}, 0
            )
            self.assertEqual(selection[3:5], (self.proof["catalog"], 10000))
        with patch.object(
            manifest.cleanup,
            "check_verification",
            side_effect=RuntimeError("unqualified export"),
        ):
            with self.assertRaisesRegex(RuntimeError, "unqualified export"):
                manifest.source_fixture(self.case, verification=identifier)
        with patch.object(
            manifest.cleanup, "check_verification", side_effect=lambda *_: path.touch()
        ):
            # The qualification follows bytes, so an unchanged touch is allowed.
            manifest.source_fixture(self.case)
        with patch.object(
            manifest.cleanup,
            "check_verification",
            side_effect=lambda *_: path.write_text("{}"),
        ):
            with self.assertRaisesRegex(RuntimeError, "source fixture changed"):
                manifest.source_fixture(self.case)

    def test_native_volume_replacement_is_rejected_before_launch(self):
        live = {
            "Id": "storage",
            "State": {
                "Running": True,
                "OOMKilled": False,
                "Health": {"Status": "healthy"},
            },
        }
        volume = self.metadata["volume"] | {
            "Labels": {"com.docker.compose.project": manifest.control.PROJECT}
        }
        with (
            patch.object(manifest.control, "service", return_value=live),
            patch.object(manifest.control, "data_volume", return_value="owned"),
            patch.object(
                manifest.control,
                "call",
                return_value=json.dumps([volume | {"CreatedAt": "replaced"}]),
            ),
        ):
            with self.assertRaisesRegex(RuntimeError, "volume differs"):
                manifest.active_fixture(self.metadata)

    @requires_native
    def test_backend_abort_is_saved_and_controller_exits_nonzero(self):
        original = {
            str(p.relative_to(self.case)): p.read_bytes()
            for p in self.case.rglob("*")
            if p.is_file()
        }
        source = manifest.source_fixture(self.case, inspection=self.inspection)
        sampler = Mock()
        sampler.close.return_value = ([], {"available": True})
        with (
            patch.object(manifest.control, "local_docker"),
            patch.object(manifest, "require_assessor", return_value={}),
            patch.object(manifest, "assessor_identity", return_value={}),
            patch.object(manifest, "source_fixture", return_value=source),
            patch.object(
                manifest,
                "active_fixture",
                return_value=({"Id": "storage"}, {"Id": "query"}),
            ),
            patch.object(
                manifest.control, "profile", return_value={"network_ids": set()}
            ),
            patch.object(manifest.control, "sources", return_value={}),
            patch.object(manifest, "ResourceSampler", return_value=sampler),
            patch.object(
                manifest,
                "run_probe",
                side_effect=[
                    {"passed": True},
                    {"passed": False, "reproduced_native_abort": True},
                ],
            ),
        ):
            with self.assertRaisesRegex(RuntimeError, "native abort"):
                manifest.run(self.case, inspection=self.inspection)
        result = next((self.root / "results" / "manifest-io").glob("*/*/result.json"))
        saved = json.loads(result.read_text())
        self.assertFalse(saved["passed"])
        self.assertTrue(saved["reproduced_native_abort"])
        self.assertEqual(
            original,
            {
                str(p.relative_to(self.case)): p.read_bytes()
                for p in self.case.rglob("*")
                if p.is_file()
            },
        )


if __name__ == "__main__":
    unittest.main()
