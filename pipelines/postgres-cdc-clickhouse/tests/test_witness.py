"""Witnesses survive runs but must never leak between independent fixtures."""

import hashlib
import json
import os
from pathlib import Path
import sys
import tempfile
import unittest
from unittest.mock import patch

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "scripts"))
import correctness
from correctness_evidence import CorrectnessEvidence

RUN = "0123456789abcdef" * 2
BODY = {
    "id": 1000001,
    "customer_id": 1,
    "amount_cents": 1003,
    "event_second": 1700000001,
}
RECEIPT = f"{RUN}:1"
DIGEST = hashlib.sha256(b"1000001:1:1003:1700000001").hexdigest()
INTENT = dict(BODY, event="intent", sequence=1, receipt=RECEIPT, sha256=DIGEST)
ACK = dict(INTENT, event="ack")
RECEIPTS = [[*BODY.values(), RECEIPT]]
REPLICAS = [
    dict(event="verified", host=host, rows=1000001, body_sha256="a" * 64)
    for host in ("ch1", "ch2", "ch3")
]


def journal(*records):
    return "".join(json.dumps(record) + "\n" for record in records)


class FixtureWitness(unittest.TestCase):
    def test_declared_current_case_with_missing_journal_blocks_before_readback(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory).resolve()
            for run in (RUN, "f" * 32):
                case = root / "results/cases" / run
                case.mkdir(parents=True)
                (case / "case.json").write_text(
                    json.dumps({"fixture": "live", "run": run})
                )
                if run == RUN:
                    (case / "witness.jsonl").write_text(journal(INTENT, ACK))
            report = root / "report"
            with (
                patch.object(correctness, "ROOT", root),
                patch.object(correctness, "fixture", return_value={"id": "live"}),
                patch.object(correctness, "app") as app,
                patch.object(correctness, "pg") as pg,
            ):
                with self.assertRaisesRegex(
                    RuntimeError, "Missing or linked source witness"
                ):
                    correctness.reconcile(report)
                app.assert_not_called()
                pg.assert_not_called()
                self.assertFalse((report / "reconciled.json").exists())

    def test_previous_fixture_is_not_current_acknowledged_state(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory).resolve()
            case = root / "results/cases/previous"
            case.mkdir(parents=True)
            (case / "case.json").write_text(json.dumps({"fixture": "previous"}))
            (case / "witness.jsonl").write_text("old history must not be interpreted\n")
            with (
                patch.object(correctness, "ROOT", root),
                patch.object(correctness, "fixture", return_value={"id": "current"}),
                patch.object(correctness, "app") as app,
            ):
                with self.assertRaisesRegex(RuntimeError, "No external source witness"):
                    correctness.reconcile(root / "report")
                app.assert_not_called()


@unittest.skipUnless(
    os.getenv("CDC_CHECK_WITNESS_EVIDENCE") == "1", "build CDC verifier"
)
class NativeWitness(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.native = CorrectnessEvidence()

    def check(self, *, body=None, receipts=RECEIPTS, replicas=REPLICAS):
        return self.native.check(
            "witness",
            histories=[
                {"run": RUN, "body": journal(INTENT, ACK) if body is None else body}
            ],
            receipts=receipts,
            replicas=replicas,
        )

    def test_exact_source_and_three_readbacks(self):
        self.assertEqual(
            self.check(),
            {
                "replicas": REPLICAS,
                "histories": [
                    {"journal": f"results/cases/{RUN}/witness.jsonl", "acks": 1}
                ],
                "total_acks": 1,
                "wrong_or_missing": 0,
            },
        )

    def test_source_rows_require_bijection_with_the_acknowledgements(self):
        for receipts in (
            [],
            RECEIPTS + RECEIPTS,
            RECEIPTS + [[1, 1, 1, 1, "unwitnessed"]],
            [[None, None, None, None, RECEIPT]],
            [[1, *RECEIPTS[0][1:]]],
        ):
            with self.subTest(receipts=receipts), self.assertRaises(ValueError):
                self.check(receipts=receipts)

    def test_rejects_duplicate_replicas_conflicting_rows_and_body_hashes(self):
        for replicas in (
            REPLICAS[:2],
            [REPLICAS[0]] * 3,
            REPLICAS[:2] + [dict(REPLICAS[2], rows=1000000)],
            REPLICAS[:2] + [dict(REPLICAS[2], body_sha256="b" * 64)],
        ):
            with self.subTest(replicas=replicas), self.assertRaises(ValueError):
                self.check(replicas=replicas)

    def test_bad_ambiguous_or_partial_histories_are_never_published(self):
        for body in (
            journal(ACK),
            journal(INTENT),
            journal(INTENT, ACK, ACK),
            journal(INTENT, dict(ACK, event="ambiguous")),
            journal(INTENT, dict(ACK, receipt=RECEIPT + "0")),
            journal(INTENT, dict(ACK, sha256="f" * 64)),
            '{"event":"ambiguous",' + journal(INTENT, ACK)[1:],
            journal(INTENT, ACK).rstrip("\n"),
            journal(INTENT, ACK)[:-1] + "\0trailing\n",
        ):
            with self.subTest(body=body), self.assertRaises(ValueError):
                self.check(body=body)

    def test_controller_keeps_sql_receipts_but_never_saves_failed_reconciliation(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory).resolve()
            case = root / "results/cases" / RUN
            case.mkdir(parents=True)
            (case / "case.json").write_text(json.dumps({"fixture": "live", "run": RUN}))
            (case / "witness.jsonl").write_text(journal(INTENT, ACK))
            report = root / "report"
            with (
                patch.object(correctness, "ROOT", root),
                patch.object(correctness, "fixture", return_value={"id": "live"}),
                patch.object(correctness, "app", return_value=REPLICAS),
                patch.object(correctness, "pg", return_value="[]") as pg,
            ):
                with self.assertRaisesRegex(ValueError, "Acknowledged insert"):
                    correctness.reconcile(report)
                self.assertIn("LEFT JOIN orders", pg.call_args.args[0])
                self.assertIn("o.revision=1 AND NOT o.cancelled", pg.call_args.args[0])
                self.assertEqual(
                    json.loads((report / "source-receipts.json").read_text()), []
                )
                self.assertFalse((report / "reconciled.json").exists())
                pg.return_value = json.dumps(RECEIPTS)
                self.assertEqual(correctness.reconcile(report)[0]["acks"], 1)

    def test_appends_during_readback_or_native_verification_block_publication(self):
        for after_native in (False, True):
            with (
                self.subTest(after_native=after_native),
                tempfile.TemporaryDirectory() as directory,
            ):
                root = Path(directory).resolve()
                case = root / "results/cases" / RUN
                case.mkdir(parents=True)
                (case / "case.json").write_text(
                    json.dumps({"fixture": "live", "run": RUN})
                )
                history = case / "witness.jsonl"
                history.write_text(journal(INTENT, ACK))
                pending = journal(dict(INTENT, sequence=2, receipt=f"{RUN}:2"))
                real_check = CorrectnessEvidence.check

                def app(*args):
                    if not after_native:
                        with history.open("a") as stream:
                            stream.write(pending)
                    return REPLICAS

                def check(evidence, *args, **fields):
                    result = real_check(evidence, *args, **fields)
                    if after_native:
                        with history.open("a") as stream:
                            stream.write(pending)
                    return result

                report = root / "report"
                with (
                    patch.object(correctness, "ROOT", root),
                    patch.object(correctness, "fixture", return_value={"id": "live"}),
                    patch.object(correctness, "app", side_effect=app),
                    patch.object(correctness, "pg", return_value=json.dumps(RECEIPTS)),
                    patch.object(CorrectnessEvidence, "check", check),
                    self.assertRaisesRegex(
                        (RuntimeError, ValueError),
                        "witness changed during reconciliation|Incomplete source witness",
                    ),
                ):
                    correctness.reconcile(report)
                self.assertTrue((report / "source-receipts.json").exists())
                self.assertFalse((report / "reconciled.json").exists())


if __name__ == "__main__":
    unittest.main()
