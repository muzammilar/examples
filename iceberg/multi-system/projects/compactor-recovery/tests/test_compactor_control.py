"""Controller safety boundaries; native S3/Spark execution is a separate gate."""

from copy import deepcopy
import hashlib
import json
import os
from pathlib import Path
import tempfile
from types import SimpleNamespace
import unittest
from unittest.mock import patch
import uuid

import compactor_control as compactor

native_test = unittest.skipUnless(
    os.environ.get("COMPACTOR_NATIVE_TEST") == "1", "native checker"
)


class ControllerSafety(unittest.TestCase):
    def test_reporting_error_does_not_replace_interruption(self):
        primary = KeyboardInterrupt("controller interrupted")
        with patch.object(
            compactor.control, "save", side_effect=OSError("witness disk unavailable")
        ):
            compactor.record_failure(Path("/unused"), primary)
        self.assertIn("witness disk unavailable", " ".join(primary.__notes__))

    @native_test
    def test_auxiliary_source_manifest_must_match_the_frozen_namespace(self):
        expected = {"iceberg-compaction/compact.py": "a" * 64}
        value = {"Id": "owned"}
        metadata = {"source_sha256": expected}
        with patch.object(
            compactor.control, "call", return_value="a" * 64 + "  compact.py\n"
        ):
            self.assertEqual(
                compactor.helper_sources(value, "recovery-compactor", metadata),
                {"sources": expected},
            )
        for body in (
            "b" * 64 + "  compact.py\n",
            "a" * 64 + "  ../compact.py\n",
            "a" * 64 + "  compact.py\n" + "a" * 64 + "  compact.py\n",
            "a" * 64 + "  compact.py\0\n",
        ):
            with (
                self.subTest(body=body),
                patch.object(compactor.control, "call", return_value=body),
            ):
                with self.assertRaises(RuntimeError):
                    compactor.helper_sources(value, "recovery-compactor", metadata)

    def test_failed_inspection_is_unknown_not_proof_to_stop_or_replace(self):
        with (
            patch.object(
                compactor.control,
                "inspect_client",
                side_effect=RuntimeError("daemon unavailable"),
            ),
            patch.object(compactor.control, "call") as mutate,
        ):
            with self.assertRaisesRegex(RuntimeError, "daemon unavailable"):
                compactor.end_helper(
                    SimpleNamespace(role="fault-compactor"), None, stop=True
                )
            mutate.assert_not_called()

    def test_gate_journal_cannot_escape_its_owned_case(self):
        with tempfile.TemporaryDirectory() as temporary:
            case = Path(temporary).resolve()
            client = SimpleNamespace(directory=case / "maintenance" / "invocation")
            for path in ("../other", "/etc/passwd", "upload/../../../other"):
                with self.subTest(path=path), self.assertRaises(RuntimeError):
                    compactor.gate_file(case, client, path)

    @native_test
    def test_spark_report_requires_exactly_one_completed_invocation(self):
        with tempfile.TemporaryDirectory() as temporary:
            case = Path(temporary).resolve()
            client = SimpleNamespace(directory=case / "maintenance" / "invocation")
            output = client.directory / "spark"
            output.mkdir(parents=True)
            with self.assertRaises(RuntimeError):
                compactor.spark_report(case, client)
            file = output / "compaction-first-resources.json"
            file.write_text(json.dumps({"passed": False, "stop": {"passed": True}}))
            with self.assertRaises(RuntimeError):
                compactor.spark_report(case, client)
            file.write_text(json.dumps({"passed": True, "stop": {"passed": True}}))
            self.assertEqual(compactor.spark_report(case, client), file)
            file.write_text(json.dumps({"passed": 1, "stop": {"passed": True}}))
            with self.assertRaisesRegex(RuntimeError, "did not complete cleanly"):
                compactor.spark_report(case, client)
            (output / "compaction-second-resources.json").write_text(file.read_text())
            with self.assertRaises(RuntimeError):
                compactor.spark_report(case, client)

    @native_test
    def test_survivor_restarts_are_not_hidden_by_current_readiness(self):
        original = {
            "Id": "storage",
            "Image": "same-image",
            "State": {
                "Running": True,
                "OOMKilled": False,
                "Pid": 1,
                "StartedAt": "original",
            },
            "RestartCount": 0,
        }
        current = original | {
            "State": original["State"] | {"Pid": 2, "StartedAt": "restarted"}
        }
        with (
            patch.object(compactor.control, "check_actors"),
            patch.object(compactor.control, "owned", return_value=current),
        ):
            with self.assertRaisesRegex(RuntimeError, "survivor restarted"):
                compactor.survivors(original, original, {})

    @native_test
    def test_replacement_snapshots_keep_exact_integral_ids(self):
        identifier = 2**53 + 1
        row = {"operation": "replace", "snapshot_id": identifier}
        self.assertEqual(compactor.replacement_ids({"operations": [row]}), {identifier})
        for operations in ([row, row], [row | {"snapshot_id": float(identifier)}]):
            with self.subTest(operations=operations), self.assertRaises(RuntimeError):
                compactor.replacement_ids({"operations": operations})

    @native_test
    def test_end_proof_requires_original_incarnation_and_intentional_kill(self):
        initial = {
            "id": "compactor",
            "image_id": "pinned",
            "restart_count": 0,
            "state": {"Running": True, "Pid": 42, "StartedAt": "same"},
        }
        ended = initial | {
            "state": initial["state"]
            | {"Running": False, "Pid": 0, "ExitCode": 137, "OOMKilled": False},
            "forced": True,
            "aborted": False,
            "clean": False,
        }
        self.assertIsNone(
            compactor.runtime_check(
                "ended", initial=initial, ended=ended, expected_kill=True
            )
        )
        for invalid in (
            ended | {"forced": False},
            ended | {"restart_count": 1},
            ended | {"restart_count": 0.0},
            ended | {"id": None},
            ended | {"state": ended["state"] | {"OOMKilled": True}},
        ):
            with self.assertRaises(RuntimeError):
                compactor.runtime_check(
                    "ended", initial=initial, ended=invalid, expected_kill=True
                )


@native_test
class HeldUploadAdmission(unittest.TestCase):
    def setUp(self):
        temporary = tempfile.TemporaryDirectory()
        self.addCleanup(temporary.cleanup)
        run, invocation = str(uuid.uuid4()), uuid.uuid4().hex
        self.case = Path(temporary.name).resolve() / run
        helper = self.case / "maintenance" / invocation
        self.gate = SimpleNamespace(invocation=invocation)
        run_directory = Path("upload-gate-" + run)
        prefix = "s3://warehouse/lab/recovery-example/data/"
        uri = prefix + "candidate.parquet"
        relative = run_directory / "requests/request-103/backend-complete.json"
        self.journal = helper / "gate" / relative
        self.journal.parent.mkdir(parents=True)
        (helper / "launch.json").write_text(
            json.dumps(
                {
                    "run_id": run,
                    "invocation": invocation,
                    "service": "compaction-upload-gate",
                    "extra": {
                        "GATE_RUN_ID": run,
                        "GATE_HOLD_FINAL_ACKS": "true",
                        "GATE_OBJECT_PREFIX": prefix,
                        "GATE_RESULTS_DIR": f"/results/maintenance/{invocation}/gate",
                    },
                }
            )
        )
        config_bytes = json.dumps(
            {
                "run_id": run,
                "object_prefix": prefix,
                "hold_final_acks": True,
            }
        ).encode()
        self.config = helper / "gate" / run_directory / "config.json"
        self.config.write_bytes(config_bytes)
        context = {
            "version": 1,
            "run_id": run,
            "object_prefix": prefix,
            "config_sha256": hashlib.sha256(config_bytes).hexdigest(),
        }
        self.record = context | {
            "record_id": "request-103",
            "object_uri": uri,
            "journal_file": relative.as_posix(),
            "operation": "put-object",
            "method": "PUT",
            "backend_status": 200,
            "ack_held": True,
            "event": "backend-complete-ack-held",
            "backend_completed_ns": 11,
        }
        self.status = context | {
            "active_holds": [deepcopy(self.record)],
            "fatal_error": "",
            "hold_final_acks": True,
            "stopping": False,
        }
        self.candidate = {
            "run_id": run,
            "passed": True,
            "phase": "candidate",
            "candidate": {"uri": uri},
            "started_ns": 12,
        }
        self.journal.write_text(json.dumps(self.record))
        self.checker = compactor.require_checker()

    def signal(self):
        return compactor.kill_held_compactor(
            self.case,
            self.gate,
            self.record,
            self.candidate,
            "fault-container",
            self.checker,
        )

    def admit(self, status, record):
        compactor.check_held_upload(
            self.case,
            self.gate.invocation,
            status,
            record,
            self.candidate,
            self.checker,
        )

    def test_exact_durable_hold_is_required_before_the_signal(self):
        saved = self.case / "gate-status.json"
        self.journal.write_text(json.dumps(self.record | {"backend_completed_ns": 10}))
        with (
            patch.object(compactor, "gate_status", return_value=self.status),
            patch.object(compactor.control, "call") as call,
        ):
            with self.assertRaisesRegex(
                RuntimeError, "durable held-upload journal differs"
            ):
                self.signal()
            self.assertFalse(saved.exists())
            call.assert_not_called()

            def deliver(argv):
                self.assertEqual(
                    argv, ["docker", "kill", "--signal", "SIGKILL", "fault-container"]
                )
                self.assertEqual(
                    json.loads(saved.read_text())["active_holds"], [self.record]
                )

            self.journal.write_text(json.dumps(self.record))
            call.side_effect = deliver
            self.assertGreater(self.signal(), 0)
            call.assert_called_once()

    def test_outdated_admission_is_refused_before_the_signal(self):
        self.checker = ("0" * 64, "0" * 64)
        with (
            patch.object(compactor, "gate_status", return_value=self.status),
            patch.object(compactor.control, "call") as call,
        ):
            with self.assertRaisesRegex(RuntimeError, "changed since case startup"):
                self.signal()
            call.assert_not_called()

    def test_cancelled_wrongly_shaped_and_replacement_holds_fail_closed(self):
        replacement = self.record | {"record_id": "request-5"}
        for holds in ([], {"row": self.record}, [replacement]):
            status = self.status | {"active_holds": holds}
            with (
                self.subTest(holds=holds),
                self.assertRaisesRegex(RuntimeError, "hold is not proved"),
            ):
                self.admit(status, self.record)

    def test_referenced_journal_and_config_stay_with_the_exact_launch(self):
        with self.assertRaisesRegex(RuntimeError, "journal path differs"):
            self.admit(
                self.status, self.record | {"journal_file": "../../foreign.json"}
            )
        original = self.config.read_bytes()
        self.config.write_bytes(original + b"\n")
        with self.assertRaisesRegex(RuntimeError, "evidence bytes changed"):
            self.admit(self.status, self.record)
        self.config.write_bytes(original)
        replacement = self.journal.with_name("other.json")
        self.journal.rename(replacement)
        self.journal.symlink_to(replacement)
        with self.assertRaisesRegex(RuntimeError, "symlinked evidence"):
            self.admit(self.status, self.record)

    def test_hold_identity_keeps_integral_nanosecond_stamps(self):
        stamp = 2**53 + 1
        record = self.record | {"backend_completed_ns": stamp}
        rounded = record | {"backend_completed_ns": float(stamp)}
        self.candidate["started_ns"] = stamp + 1
        self.journal.write_text(json.dumps(record))
        status = self.status | {"active_holds": [record]}
        self.admit(status, record)
        with self.assertRaisesRegex(RuntimeError, "journal differs"):
            self.admit(status, rounded)
        for holds in ([rounded], [record, record]):
            with self.assertRaisesRegex(RuntimeError, "hold is not proved"):
                self.admit(status | {"active_holds": holds}, record)

    def test_torn_raw_journal_tail_refuses_the_fault(self):
        self.journal.write_bytes(json.dumps(self.record).encode() + b"\0garbage")
        with self.assertRaisesRegex(RuntimeError, "NUL in JSON evidence"):
            self.admit(self.status, self.record)


if __name__ == "__main__":
    unittest.main()
