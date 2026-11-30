"""Captured retirement admission controls; native inspection is explicitly faked."""

import json
from pathlib import Path
import unittest
from unittest.mock import patch
import uuid

import recovery_control as control
import recovery_retirement as retirement
from test_recovery_cleanup import write, RUN, THIRD
import test_recovery_retirement as fixtures


class ReadonlyRetirement(unittest.TestCase):
    def setUp(self):
        self.fixture = fixtures.RetirementGates(
            "test_valid_archival_keeps_failed_verdict"
        )
        self.addCleanup(self.fixture.doCleanups)
        self.fixture.setUp()
        self.retirement = self.fixture.receipt()
        self.case = self.fixture.case

    def test_corrected_catalog_never_rounds_the_large_snapshot_integer(self):
        receipt = json.loads((self.retirement / "receipt.json").read_text())
        metadata, _, snapshot, bodies, artifacts = self.fixture.evidence()
        catalog = (
            self.case
            / ("recovery-" + RUN)
            / "verifications"
            / THIRD
            / "verify-start-catalog.json"
        )
        value = json.loads(catalog.read_text())
        value["load_table"]["metadata"]["current-snapshot-id"] = float(
            snapshot["snapshot_id"]
        )
        write(catalog, value)
        with self.assertRaisesRegex(RuntimeError, "catalog changed"):
            retirement._check_corrected(
                self.case, receipt, metadata, snapshot, bodies, artifacts, 1500
            )

    def test_future_attempt_is_read_for_identity_but_not_added_to_old_artifacts(self):
        before = {}
        retirement.readonly_artifacts(self.case, before, 2500)
        identity = str(uuid.uuid4())
        directory = self.case / ("recovery-" + RUN) / "verifications" / identity
        write(
            directory / "invocation.json",
            {"run_id": RUN, "verification_id": identity, "utc_ns": 2600},
        )
        (directory / "unrelated-future-body").symlink_to(directory / "missing")
        after = {}
        retirement.readonly_artifacts(self.case, after, 2500)
        self.assertEqual(before, after)
        self.assertFalse(any(identity in name for name in after))

    def completed(self):
        directory = self.case / "preservation" / ("corrected-verification-" + THIRD)
        write(
            directory / "invocation.json",
            {"run_id": RUN, "verification_id": THIRD, "started_ns": 1500},
        )
        write(
            directory / "result.json",
            {
                "verification_id": THIRD,
                "data_verification_passed": True,
                "original_case_passed": False,
                "error": None,
                "completed_ns": 2500,
                "reference": control.verification_proof(self.case, THIRD),
            },
        )
        write(directory / "resource-summary.json", {})
        client = next(
            path
            for path in (self.case / "processes").iterdir()
            if json.loads((path / "launch.json").read_text())
            .get("extra", {})
            .get("RECOVERY_VERIFICATION_ID")
            == THIRD
        )
        role = json.loads((client / "launch.json").read_text())["role"]
        rows = [
            {
                "role": name,
                "container_id": identity,
                "host_started_ns": 1600,
                "host_ended_ns": 1700,
            }
            for name, identity in (
                ("storage", "storage"),
                ("clickhouse", "clickhouse"),
                (role, "new-id"),
            )
        ]
        resources = directory / "resources.jsonl"
        resources.write_text("".join(json.dumps(row) + "\n" for row in rows))
        return directory, rows

    def test_completed_collector_requires_durable_resources_and_exact_sampled_ids(self):
        directory, rows = self.completed()
        arguments = (
            self.case,
            directory,
            {"images": {"recovery-tools": "own-image"}},
            self.fixture.metadata["source_sha256"],
            {"Id": "storage"},
            {"Id": "clickhouse"},
            1500,
        )
        # Resource math is already native and covered separately. These minimal
        # rows isolate this collector's exact-ID/cutoff and durable-framing gate.
        with patch.object(
            control, "owned", side_effect=self.fixture.native
        ), patch.object(retirement, "require_coverage"), patch.object(
            retirement, "summarize", return_value={}
        ):
            self.assertEqual(retirement.completed_export(*arguments)[-1], 1500)
            resources = directory / "resources.jsonl"
            resources.write_text(resources.read_text() + '{"partial":')
            with self.assertRaisesRegex(RuntimeError, "incomplete finalized"):
                retirement.completed_export(*arguments)
            rows[0]["container_id"] = "replacement"
            resources.write_text("".join(json.dumps(row) + "\n" for row in rows))
            with self.assertRaisesRegex(RuntimeError, "sampler identity/time"):
                retirement.completed_export(*arguments)

    def test_duplicate_or_empty_application_sources_are_not_an_owned_build(self):
        reference = json.loads((self.retirement / "receipt.json").read_text())
        source = dict(self.fixture.metadata["source_sha256"])
        source["app/other/main.go"] = source["app/main.go"]
        for sources in (source, {}):
            with self.subTest(sources=sources), self.assertRaises(RuntimeError):
                retirement.corrected_client(
                    self.case,
                    reference,
                    {"images": {"recovery-tools": "own-image"}},
                    sources,
                )

    def test_saved_fences_cannot_alias_one_container_across_invocations(self):
        source = next(
            path
            for path in (self.case / "processes").iterdir()
            if json.loads((path / "ended.json").read_text())["id"] == "new-id"
        )
        directory = self.case / "processes" / uuid.uuid4().hex
        for name in ("launch.json", "ended.json"):
            value = json.loads((source / name).read_text())
            if name == "launch.json":
                value.update(invocation=directory.name, created_host_ns=1700)
            write(directory / name, value)
        fences = list(retirement._readonly_fence_set(self.case, 1000, 2500).values())
        with self.assertRaisesRegex(RuntimeError, "saved later helper native fence"):
            retirement._check_readonly_fences(self.case, 1000, 2500, fences)

    def test_raw_nul_and_rounded_restart_or_missing_start_cannot_qualify_client(self):
        reference = json.loads((self.retirement / "receipt.json").read_text())
        directory = next(
            path
            for path in (self.case / "processes").iterdir()
            if json.loads((path / "ended.json").read_text())["id"] == "new-id"
        )
        started, ended = directory / "started.json", directory / "ended.json"
        old_start, old_end = started.read_bytes(), ended.read_bytes()
        arguments = (
            self.case,
            reference,
            {"images": {"recovery-tools": "own-image"}},
            self.fixture.metadata["source_sha256"],
        )
        started.write_bytes(old_start + b"\x00hidden")
        with self.assertRaisesRegex(RuntimeError, "NUL"):
            retirement.corrected_client(*arguments)
        started.write_bytes(old_start)
        for missing_time in (False, True):
            left, right = json.loads(old_start), json.loads(old_end)
            if missing_time:
                left["state"]["StartedAt"] = right["state"]["StartedAt"] = None
            else:
                left["restart_count"] = 2**53 + 1
                right["restart_count"] = float(2**53)
            write(started, left)
            write(ended, right)
            with self.subTest(missing_time=missing_time), self.assertRaises(
                RuntimeError
            ):
                retirement.corrected_client(*arguments)
        started.write_bytes(old_start)
        ended.write_bytes(old_end)

    def test_non_v4_verification_and_unbound_collector_artifacts_are_refused(self):
        invalid = "00000000-0000-2000-8000-000000000000"
        directory = self.case / ("recovery-" + RUN) / "verifications" / invalid
        write(
            directory / "invocation.json",
            {"run_id": RUN, "verification_id": invalid, "utc_ns": 2600},
        )
        with self.assertRaisesRegex(RuntimeError, "version-4"):
            retirement.readonly_artifacts(self.case, {}, 2500)
        foreign = self.case / "foreign"
        for name in (
            "invocation.json",
            "result.json",
            "profile.json",
            "resources.jsonl",
            "resource-summary.json",
        ):
            write(foreign / name, {})
        with self.assertRaisesRegex(RuntimeError, "preservation job"):
            retirement._completed_artifacts(
                self.case, {"completed_export": "foreign", "verification_id": THIRD}, {}
            )

    def test_helper_sampler_role_cannot_replace_a_backend_role(self):
        reference = json.loads((self.retirement / "receipt.json").read_text())
        path = next(
            path / "launch.json"
            for path in (self.case / "processes").iterdir()
            if json.loads((path / "ended.json").read_text())["id"] == "new-id"
        )
        value = json.loads(path.read_text())
        for role in ("storage", "clickhouse", ""):
            value["role"] = role
            write(path, value)
            with self.subTest(role=role), self.assertRaisesRegex(
                RuntimeError, "sampler role"
            ):
                retirement.corrected_client(
                    self.case,
                    reference,
                    {"images": {"recovery-tools": "own-image"}},
                    self.fixture.metadata["source_sha256"],
                )

    def test_resource_capture_larger_than_request_bound_is_read_natively(self):
        directory, rows = self.completed()
        batch = "".join(json.dumps(row) + "\n" for row in rows)
        payload = batch * ((4 * 1024 * 1024) // len(batch) + 1)
        self.assertGreater(len(payload), 4 * 1024 * 1024)
        (directory / "resources.jsonl").write_text(payload)
        arguments = (
            self.case,
            directory,
            {"images": {"recovery-tools": "own-image"}},
            self.fixture.metadata["source_sha256"],
            {"Id": "storage"},
            {"Id": "clickhouse"},
            1500,
        )
        with patch.object(
            control, "owned", side_effect=self.fixture.native
        ), patch.object(retirement, "require_coverage"), patch.object(
            retirement, "summarize", return_value={}
        ), patch.object(
            retirement, "_readonly_check", wraps=retirement._readonly_check
        ) as request:
            self.assertEqual(retirement.completed_export(*arguments)[-1], 1500)
            self.assertNotIn("records", request.call_args.kwargs)
