"""Offline retained-failure receipts and explicitly simulated SQL snapshots."""

import gzip
import hashlib
import json
from pathlib import Path
import subprocess
import tempfile
import unittest
from unittest.mock import patch

import enrichment_lab as lab
import retained_history as native

BINARY = native.BINARY


def save(path, value):
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(json.dumps(value) + "\n")


def digest(path):
    return hashlib.sha256(path.read_bytes()).hexdigest()


def journal(path, rows):
    with gzip.open(path, "wt") as stream:
        for row in rows:
            stream.write(json.dumps(row) + "\n")


class RetainedHistory(unittest.TestCase):
    def setUp(self):
        if not BINARY.is_file():
            self.skipTest("Run make check-retained-history")
        self.temporary = tempfile.TemporaryDirectory()
        self.addCleanup(self.temporary.cleanup)
        self.state = Path(self.temporary.name).resolve()
        self.case = self.state / "cases/current"
        self.case.mkdir(parents=True)
        save(self.case / "failure.json", {"passed": False, "original": "keep"})
        save(
            self.case / "experiment.json",
            {
                "owner": {"owner": "owned"},
                "input": "orders",
                "output": "orders.enriched",
            },
        )
        self.facts = {
            "owner": "owned",
            "seal": False,
            "offsets": {
                topic: "\n".join(f"{topic}:{p}:0" for p in range(6))
                for topic in ("orders", "orders.enriched")
            },
        }

    def run_native(self, mode, facts=None, root=None):
        result = subprocess.run(
            [str(BINARY), mode, str(self.state), str(root or self.case)],
            input=json.dumps(facts or {}),
            text=True,
            capture_output=True,
            timeout=15,
        )
        if result.returncode:
            raise RuntimeError(result.stderr)
        return json.loads(result.stdout)

    def interrupted(self):
        receipt = {
            "original_status": "failed",
            "sha256": {
                name: digest(self.case / name)
                for name in ("failure.json", "experiment.json")
            },
            "proofs": {},
        }
        for side in ("source", "enriched"):
            directory = self.case / side / "verifications/new"
            result = {
                "strict_verification": True,
                "diagnostic_only": False,
                "diagnostic_order_errors": 0,
                "topic": "orders.enriched" if side == "enriched" else "orders",
                "acknowledged_loss": 0,
                "corruption": 0,
                "observed_acknowledged": 2,
                "acknowledged": 2,
                "run_id": self.case.name,
                "mirrored_offset_policy": side == "enriched",
            }
            save(directory / "verification.json", result)
            receipt["proofs"][side] = {
                "path": str(directory.relative_to(self.state)),
                "sha256": digest(directory / "verification.json"),
                "result": result,
            }
        save(self.case / "post-interruption-reconciliation.json", receipt)
        return receipt

    def sql_inputs(self):
        writer = [
            {"stage": "intent", "id": "a", "time": 1},
            {"stage": "ack", "id": "a", "time": 2, "seconds": 0.1, "version": 1},
            {"stage": "intent", "id": "b", "time": 3},
            {"stage": "ambiguous", "id": "b", "time": 4, "seconds": 0.2},
        ]
        journal(self.case / "postgres-writer.jsonl.gz", writer)
        journal(
            self.case / "postgres-reader.jsonl.gz",
            [
                {"stage": "intent", "id": "reader", "time": 1},
                {
                    "stage": "read",
                    "id": "reader",
                    "time": 2,
                    "seconds": 0.15,
                    "version": 1,
                },
            ],
        )
        prior = self.state / "cases/prior"
        prior.mkdir()
        journal(
            prior / "postgres-writer.jsonl.gz",
            [
                {"stage": "intent", "id": "prior", "time": 0},
                {
                    "stage": "ack",
                    "id": "prior",
                    "time": 0.5,
                    "seconds": 0.1,
                    "version": 10,
                },
            ],
        )
        return {
            "actual": {"a": 1, "b": 2, "prior": 10},
            "phases": [{"phase": "setup", "time": 0}, {"phase": "recovery", "time": 3}],
        }, writer

    def test_present_missing_and_changed_interrupted_receipts_preserve_failure(self):
        original = (self.case / "failure.json").read_bytes()
        self.assertFalse(self.run_native("interrupted"))
        self.interrupted()
        self.assertTrue(self.run_native("interrupted"))
        self.assertEqual((self.case / "failure.json").read_bytes(), original)
        save(self.case / "failure.json", {"changed": True})
        with self.assertRaisesRegex(RuntimeError, "original interrupted"):
            self.run_native("interrupted")

    def test_each_interrupted_proof_has_exact_run_policy_counts_and_hash(self):
        for field, wrong in (
            ("strict_verification", "true"),
            ("acknowledged_loss", 1),
            ("corruption", 1),
            ("observed_acknowledged", 1),
            ("run_id", "other"),
            ("mirrored_offset_policy", False),
        ):
            receipt = self.interrupted()
            path = self.case / "enriched/verifications/new/verification.json"
            result = json.loads(path.read_text())
            result[field] = wrong
            save(path, result)
            receipt["proofs"]["enriched"]["sha256"] = digest(path)
            receipt["proofs"]["enriched"]["result"] = result
            save(self.case / "post-interruption-reconciliation.json", receipt)
            with self.subTest(field=field), self.assertRaises(RuntimeError):
                self.run_native("interrupted")
        self.interrupted()
        (self.case / "source/verifications/new/verification.json").write_text("{}")
        with self.assertRaisesRegex(RuntimeError, "verification changed"):
            self.run_native("interrupted")

    def test_rounded_float_count_does_not_equal_large_integer_receipt(self):
        receipt = self.interrupted()
        path = self.case / "source/verifications/new/verification.json"
        result = json.loads(path.read_text())
        result.update(
            acknowledged=9007199254740993, observed_acknowledged=9007199254740992.0
        )
        save(path, result)
        receipt["proofs"]["source"]["sha256"] = digest(path)
        receipt["proofs"]["source"]["result"] = result
        save(self.case / "post-interruption-reconciliation.json", receipt)
        with self.assertRaises(RuntimeError):
            self.run_native("interrupted")

    def test_symlink_and_cross_side_verification_cannot_be_adopted(self):
        receipt = self.interrupted()
        receipt["proofs"]["source"] = receipt["proofs"]["enriched"]
        save(self.case / "post-interruption-reconciliation.json", receipt)
        with self.assertRaisesRegex(RuntimeError, "outside"):
            self.run_native("interrupted")
        self.interrupted()
        path = self.case / "source/verifications/new/verification.json"
        target = self.case / "copy.json"
        target.write_bytes(path.read_bytes())
        path.unlink()
        path.symlink_to(target)
        with self.assertRaisesRegex(RuntimeError, "linked"):
            self.run_native("interrupted")

    def test_setup_fields_keep_failed_verdict_and_revalidate_current_offsets(self):
        self.assertFalse(self.run_native("setup-inputs", self.facts)["eligible"])
        fields = self.run_native("setup", {**self.facts, "seal": True})["fields"]
        self.assertEqual(fields["original_status"], "failed")
        save(
            self.case / "setup-only-reconciliation.json",
            {**fields, "postgres_reconciliation": {"loss": 0}},
        )
        self.assertTrue(self.run_native("setup", self.facts)["eligible"])
        wrong = json.loads(json.dumps(self.facts))
        wrong["offsets"]["orders"] = wrong["offsets"]["orders"].replace(
            "orders:0:0", "orders:0:1"
        )
        with self.assertRaises(RuntimeError):
            self.run_native("setup", wrong)
        wrong["offsets"]["orders"] = "\n".join("orders:0:0" for _ in range(6))
        with self.assertRaises(RuntimeError):
            self.run_native("setup", wrong)
        fields["failure_sha256"] = "0" * 64
        save(self.case / "setup-only-reconciliation.json", fields)
        with self.assertRaises(RuntimeError):
            self.run_native("setup", self.facts)

    def test_setup_rejects_started_journals_wrong_owner_and_broken_receipt(self):
        facts = {**self.facts, "seal": True}
        with self.assertRaisesRegex(RuntimeError, "different lab"):
            self.run_native("setup", {**facts, "owner": "foreign"})
        (self.case / "source").mkdir()
        (self.case / "source/producer.jsonl.gz").touch()
        with self.assertRaisesRegex(RuntimeError, "journals started"):
            self.run_native("setup", facts)
        (self.case / "source/producer.jsonl.gz").unlink()
        (self.case / "setup-only-reconciliation.json").write_text('{"partial":')
        with self.assertRaises(RuntimeError):
            self.run_native("setup", self.facts)

    def test_raw_nul_metadata_and_sql_rows_are_rejected(self):
        path = self.case / "experiment.json"
        original = path.read_bytes()
        path.write_bytes(original + b"\0invalid")
        with self.assertRaisesRegex(RuntimeError, "raw NUL"):
            self.run_native("setup-inputs", {**self.facts, "seal": True})
        path.write_bytes(original)
        facts, _ = self.sql_inputs()
        path = self.case / "postgres-writer.jsonl.gz"
        data = gzip.decompress(path.read_bytes()).replace(b"\n", b"\0invalid\n", 1)
        path.write_bytes(gzip.compress(data))
        with self.assertRaisesRegex(RuntimeError, "raw NUL"):
            self.run_native("sql", facts)

    def test_sql_owner_history_acknowledgements_and_ambiguity_stay_separate(self):
        facts, _ = self.sql_inputs()
        report = self.run_native("sql", facts)
        self.assertEqual(report["acknowledged"], 2)
        self.assertEqual(report["ambiguous_applied"], 1)
        self.assertEqual(report["phases"]["setup:ack"]["p50_ms"], 100)
        self.assertEqual(
            report["phases"]["recovery:ambiguous"]["rate_per_second"], None
        )
        facts["actual"].pop("b")
        self.assertEqual(self.run_native("sql", facts)["ambiguous_absent"], 1)
        self.assertEqual(self.run_native("sql", facts, root=self.state)["phases"], {})
        for actual in (
            {"b": 2, "prior": 10},
            {"a": 9, "prior": 10},
            {"a": 1, "prior": 10, "alien": 1},
        ):
            with self.subTest(actual=actual), self.assertRaises(RuntimeError):
                self.run_native("sql", {**facts, "actual": actual})

    def test_sql_duplicate_outcome_and_corrupt_or_trailing_gzip_refuse(self):
        facts, writer = self.sql_inputs()
        path = self.case / "postgres-writer.jsonl.gz"
        journal(path, writer + [writer[1]])
        with self.assertRaises(RuntimeError):
            self.run_native("sql", facts)
        journal(path, writer)
        original = path.read_bytes()
        for raw in (original[:-5], original + b"garbage", b"{not gzip}"):
            path.write_bytes(raw)
            with self.assertRaises(RuntimeError):
                self.run_native("sql", facts)

    def test_invalid_latency_phase_and_numeric_versions_cannot_pass(self):
        facts, writer = self.sql_inputs()
        for value in ("1", True, 1.0):
            with self.assertRaises(RuntimeError):
                self.run_native("sql", {**facts, "actual": {"a": value, "prior": 10}})
        writer[1]["seconds"] = -1
        journal(self.case / "postgres-writer.jsonl.gz", writer)
        with self.assertRaises(RuntimeError):
            self.run_native("sql", facts)

    def test_bridge_keeps_missing_receipt_and_tooling_failure_fail_closed(self):
        with patch.object(lab, "STATE", self.state):
            self.assertFalse(native.check("interrupted", self.case))
            with self.assertRaisesRegex(RuntimeError, "changed during the experiment"):
                native.check("interrupted", self.case, expected_sha="0" * 64)
            with patch.object(
                native, "source_hashes", return_value={"fake": "0" * 64}
            ), self.assertRaisesRegex(RuntimeError, "stale"):
                native.check("interrupted", self.case)

    def test_interrupted_receipt_cannot_upgrade_failure_or_mismatch_side_counts(self):
        receipt = self.interrupted()
        receipt["original_status"] = "passed"
        save(self.case / "post-interruption-reconciliation.json", receipt)
        with self.assertRaises(RuntimeError):
            self.run_native("interrupted")
        receipt = self.interrupted()
        save(self.case / "failure.json", {"passed": True})
        receipt["sha256"]["failure.json"] = digest(self.case / "failure.json")
        save(self.case / "post-interruption-reconciliation.json", receipt)
        with self.assertRaises(RuntimeError):
            self.run_native("interrupted")
        save(self.case / "failure.json", {"passed": False})
        receipt = self.interrupted()
        path = self.case / "enriched/verifications/new/verification.json"
        result = json.loads(path.read_text())
        result.update(acknowledged=3, observed_acknowledged=3)
        save(path, result)
        receipt["proofs"]["enriched"].update(sha256=digest(path), result=result)
        save(self.case / "post-interruption-reconciliation.json", receipt)
        with self.assertRaisesRegex(RuntimeError, "counts differ"):
            self.run_native("interrupted")

    def test_empty_sql_reference_is_valid_without_inventing_acknowledgements(self):
        report = self.run_native("sql", {"actual": {}, "phases": []})
        self.assertEqual(
            report,
            {
                "acknowledged": 0,
                "loss": 0,
                "ambiguous_applied": 0,
                "ambiguous_absent": 0,
                "phases": {},
            },
        )
