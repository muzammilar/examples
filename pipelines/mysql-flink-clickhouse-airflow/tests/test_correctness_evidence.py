"""Native ACK/body/fence controls; no live service or cloud traffic."""

import hashlib
import importlib.util
import json
import os
from pathlib import Path
import runpy
import sys
import tempfile
import unittest
from unittest.mock import patch

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "scripts"))
import correctness
from correctness_evidence import CorrectnessEvidence
import lab

RUN = "a" * 32
FIXTURE = "b" * 32


@unittest.skipUnless(
    os.getenv("CDC_CHECK_CORRECTNESS_EVIDENCE"), "Run make check-correctness-evidence"
)
class CorrectnessChecks(unittest.TestCase):
    def setUp(self):
        temporary = tempfile.TemporaryDirectory()
        self.addCleanup(temporary.cleanup)
        self.root = Path(temporary.name).resolve()
        self.case = self.root / "results/cases" / RUN
        self.case.mkdir(parents=True)
        (self.case / "case.json").write_text(json.dumps(dict(fixture=FIXTURE, run=RUN)))
        self.oracle = CorrectnessEvidence(self.root)
        self.bodies = [
            dict(event="verified", host=host, rows=10, body_sha256="c" * 64)
            for host in ("ch1", "ch2", "ch3")
        ]

    def journal(self, rows, name="seed.jsonl"):
        path = self.case / name
        path.write_text("".join(json.dumps(row) + "\n" for row in rows))
        return path

    def seed(self):
        intent = dict(
            event="intent", receipt=RUN, operation="seed", orders=10, customers=10000
        )
        self.journal([intent, dict(intent, event="ack")])
        return dict(
            fixture=FIXTURE,
            replicas=self.bodies,
            receipts=[[RUN, "seed", 1, 10, 10]],
            inserted=[],
        )

    def witness(self):
        body = [11, 1, 1003, 501, 1700000001]
        receipt = RUN + ":1"
        row = dict(
            event="intent",
            sequence=1,
            receipt=receipt,
            id=body[0],
            customer_id=body[1],
            amount_cents=body[2],
            cost_cents=body[3],
            event_second=body[4],
            sha256=hashlib.sha256(":".join(map(str, body)).encode()).hexdigest(),
        )
        self.journal([row, dict(row, event="ack")], "witness.jsonl")
        return dict(
            fixture=FIXTURE,
            replicas=self.bodies,
            receipts=[[receipt, "live", 11, 11, 1]],
            inserted=[[receipt, *body]],
        )

    def test_complete_seed_and_immutable_insert_bind_source_rows(self):
        for create in (self.seed, self.witness):
            for path in self.case.glob("*.jsonl"):
                path.unlink()
            request = create()
            report = self.oracle.check("reconcile", **request)
            self.assertEqual(report["total_acknowledged_transactions"], 1)
            self.assertEqual(report["wrong_or_missing"], 0)
            request["receipts"] = []
            with self.assertRaisesRegex(RuntimeError, "source receipt"):
                self.oracle.check("reconcile", **request)

    def test_wrong_full_body_or_duplicate_replica_never_passes(self):
        request = self.witness()
        request["inserted"][0][3] += 1
        with self.assertRaisesRegex(RuntimeError, "immutable insert body"):
            self.oracle.check("reconcile", **request)
        request = self.witness()
        request["replicas"][2] = request["replicas"][1]
        with self.assertRaisesRegex(RuntimeError, "replica"):
            self.oracle.check("reconcile", **request)

    def test_duplicate_intent_changed_ack_and_ambiguous_witness_refuse(self):
        for mutate in ("duplicate", "changed", "ambiguous", "unfinished"):
            request = self.seed()
            path = self.case / "seed.jsonl"
            records = [json.loads(line) for line in path.read_text().splitlines()]
            if mutate == "duplicate":
                records.insert(1, records[0])
            if mutate == "changed":
                records[1]["orders"] = 11
            if mutate == "ambiguous":
                records[1]["event"] = "ambiguous"
            if mutate == "unfinished":
                records = records[:1]
            self.journal(records)
            with self.subTest(mutate=mutate), self.assertRaises(RuntimeError):
                self.oracle.check("reconcile", **request)

    def test_partial_frame_linked_journal_and_wrong_case_refuse(self):
        request = self.seed()
        path = self.case / "seed.jsonl"
        path.write_bytes(path.read_bytes().rstrip(b"\n"))
        with self.assertRaisesRegex(RuntimeError, "Incomplete"):
            self.oracle.check("reconcile", **request)
        self.seed()
        outside = self.root / "foreign.jsonl"
        outside.write_bytes(path.read_bytes())
        path.unlink()
        path.symlink_to(outside)
        with self.assertRaisesRegex(RuntimeError, "linked"):
            self.oracle.check("reconcile", **request)
        path.unlink()
        self.seed()
        (self.case / "case.json").write_text(
            json.dumps(dict(fixture=FIXTURE, run="d" * 32))
        )
        with self.assertRaisesRegex(RuntimeError, "another case"):
            self.oracle.check("reconcile", **request)

    def test_source_groups_require_complete_distinct_partition_roster(self):
        rows = [
            f"margins-source-orders cdc.orders.orders {n} 12 12 0 - - -"
            for n in range(4)
        ]
        self.assertTrue(
            self.oracle.check(
                "source-group", group="margins-source-orders", raw="\n".join(rows)
            )
        )
        self.assertFalse(
            self.oracle.check(
                "source-group", group="margins-source-orders", raw="\n".join(rows[:1])
            )
        )
        with self.assertRaises(RuntimeError):
            self.oracle.check(
                "source-group",
                group="margins-source-orders",
                raw="\n".join(rows + [rows[0]]),
            )

    def fence(self):
        records = [
            dict(event="fence", id=RUN, partition=n, offset=10 + n) for n in range(4)
        ]
        return records, self.oracle.check("fence-records", id=RUN, records=records)

    def test_output_fence_identity_offsets_and_target_barriers(self):
        records, ends = self.fence()
        rows = [dict(partition=n, last_offset=10 + n, copies=1) for n in range(4)]
        self.assertTrue(self.oracle.check("barriers", rows=rows, ends=ends))
        quoted = [{key: str(value) for key, value in row.items()} for row in rows]
        self.assertTrue(self.oracle.check("barriers", rows=quoted, ends=ends))
        self.assertFalse(self.oracle.check("barriers", rows=rows[:1], ends=ends))
        with self.assertRaises(RuntimeError):
            self.oracle.check("barriers", rows=rows + [rows[0]], ends=ends)
        records[0]["id"] = "d" * 32
        with self.assertRaises(RuntimeError):
            self.oracle.check("fence-records", id=RUN, records=records)
        records[0]["id"] = RUN
        records[0]["offset"] = 2**63
        with self.assertRaises(RuntimeError):
            self.oracle.check("fence-records", id=RUN, records=records)

    def test_output_group_needs_strictly_later_complete_current_offsets(self):
        _, ends = self.fence()
        rows = [
            f"mysql-margins-capture margins.enriched {n} {11+n} {11+n} 0 - - -"
            for n in range(4)
        ]
        self.assertTrue(
            self.oracle.check("output-group", raw="\n".join(rows), ends=ends)
        )
        self.assertFalse(
            self.oracle.check("output-group", raw="\n".join(rows[:1]), ends=ends)
        )
        with self.assertRaises(RuntimeError):
            self.oracle.check(
                "output-group", raw="\n".join(rows + [rows[0]]), ends=ends
            )

    def test_shipping_ack_must_describe_the_actual_atomic_range(self):
        intent = dict(
            event="intent",
            operation="shipping-correction",
            receipt=RUN,
            first_id=10001,
            last_id=11000,
            rows=1000,
        )
        request = dict(
            fixture=FIXTURE,
            replicas=self.bodies,
            receipts=[[RUN, "shipping", 10001, 11000, 1000]],
            inserted=[],
        )
        self.journal([intent, dict(intent, event="ack")], "correction.jsonl")
        self.assertEqual(
            self.oracle.check("reconcile", **request)[
                "total_acknowledged_transactions"
            ],
            1,
        )
        intent["first_id"] = 20001
        self.journal([intent, dict(intent, event="ack")], "correction.jsonl")
        with self.assertRaisesRegex(RuntimeError, "declared range"):
            self.oracle.check("reconcile", **request)

    def test_untracked_source_receipt_or_disappeared_retained_journal_refuse(self):
        request = self.witness()
        request["receipts"].append(["untracked", "live", 12, 12, 1])
        with self.assertRaisesRegex(RuntimeError, "lacks a durable"):
            self.oracle.check("reconcile", **request)
        request = self.witness()
        (self.case / "reconciled.json").write_text(
            json.dumps(
                dict(histories=[dict(path=f"results/cases/{RUN}/seed.jsonl", acks=1)])
            )
        )
        with self.assertRaisesRegex(RuntimeError, "disappeared"):
            self.oracle.check("reconcile", **request)

    def test_linked_controller_bridge_refuses_before_native_execution(self):
        source = Path(correctness.__file__).with_name("correctness_evidence.py")
        linked = self.root / "linked.py"
        linked.symlink_to(source)
        spec = importlib.util.spec_from_file_location("linked_correctness", linked)
        module = importlib.util.module_from_spec(spec)
        spec.loader.exec_module(module)
        with patch.object(module.subprocess, "check_output") as execute:
            with self.assertRaisesRegex(RuntimeError, "unlinked checkout"):
                module.CorrectnessEvidence(self.root)
        execute.assert_not_called()

    def test_stale_or_missing_oracle_blocks_direct_settle_before_mutation(self):
        destination = self.root / "results/check"
        destination.mkdir()
        with patch.object(correctness, "ROOT", self.root), patch(
            "correctness_evidence.subprocess.check_output", return_value="stale"
        ), patch.object(correctness, "mysql") as mysql:
            with self.assertRaisesRegex(RuntimeError, "Stale correctness"):
                correctness.settle(destination)
        mysql.assert_not_called()
        with patch(
            "correctness_evidence.native_identity", side_effect=FileNotFoundError
        ), patch.object(sys, "argv", ["control.py", "down"]), patch.object(
            lab, "ROOT", self.root
        ), patch(
            "lifecycle.remove"
        ) as remove:
            with self.assertRaisesRegex(RuntimeError, "build-report-evidence"):
                runpy.run_path(
                    str(Path(correctness.__file__).with_name("control.py")),
                    run_name="__main__",
                )
        remove.assert_not_called()
