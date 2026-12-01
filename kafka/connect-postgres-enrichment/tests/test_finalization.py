"""Native final correctness admission, with no Docker transport."""

import copy
import json
import os
from pathlib import Path
import tempfile
import unittest
from unittest.mock import patch

import enrichment_control as control
import enrichment_lab as lab
import retained_history


def verification(side="source", case="case"):
    return dict(
        run_id=case,
        topic="orders.enriched" if side == "enriched" else "orders",
        diagnostic_only=False,
        diagnostic_order_errors=0,
        strict_verification=True,
        acknowledged_loss=0,
        corruption=0,
        observed_acknowledged=1,
        acknowledged=1,
        mirrored_offset_policy=side == "enriched",
    )


def facts(side="source", case="case"):
    return dict(
        case=case,
        owner="owned",
        metadata=dict(
            id=case, owner={"owner": "owned"}, input="orders", output="orders.enriched"
        ),
        plan=dict(
            run_id=case,
            topic="orders.enriched" if side == "enriched" else "orders",
            mirrored=side == "enriched",
        ),
    )


def case_inputs(state, case="case"):
    root = state / "cases" / case
    root.mkdir(parents=True, exist_ok=True)
    (state / "owner.json").write_text(
        json.dumps(dict(project=lab.PROJECT, owner="owned"))
    )
    (root / "experiment.json").write_text(json.dumps(facts(case=case)["metadata"]))
    for side in ("source", "enriched"):
        (root / side).mkdir(exist_ok=True)
        (root / side / "case.json").write_text(json.dumps(facts(side, case)["plan"]))
    return root


def identities():
    return {
        role: dict(id=f"{index:064x}", start="2026-11-20T01:02:03Z")
        for index, role in enumerate(lab.BASE, 1)
    }


class FinalizationTests(unittest.TestCase):
    def test_stale_experiment_pin_refuses_before_launching_verifier(self):
        experiment = control.Experiment.__new__(control.Experiment)
        experiment.retained_sha = "stale"
        with patch.object(lab, "launch") as launch:
            with self.assertRaisesRegex(RuntimeError, "reporter changed"):
                experiment.verify("case", "source")
            launch.assert_not_called()

    def test_manual_reconciliation_pins_reporter_and_preserves_original_failure(self):
        with tempfile.TemporaryDirectory() as directory:
            state = Path(directory)
            case = "a" * 32
            root = case_inputs(state, case)
            failure = '{"passed":false,"error":"original interruption"}'
            (root / "failure.json").write_text(failure)
            (root / "phases.json").write_text("[]")

            def launch(role, actor, *, output):
                output.mkdir(parents=True)
                (output / "verification.json").write_text(
                    json.dumps(verification(actor.name, case))
                )
                return "owned-verifier"

            with patch.object(lab, "STATE", state), patch.object(
                lab, "launch", launch
            ), patch.object(lab, "wait", return_value=True), patch.object(
                control.probes, "reconcile", return_value={"loss": 0}
            ), patch.object(
                control, "check_negative"
            ), patch.object(
                control.signal, "signal"
            ), patch.object(
                control.sys, "argv", ["enrichment_control.py", "reconcile-prior"]
            ), patch.dict(
                os.environ, {"CASE_ID": case}
            ):
                control.main()
            self.assertEqual((root / "failure.json").read_text(), failure)
            receipt = json.loads(
                (root / "post-interruption-reconciliation.json").read_text()
            )
            self.assertEqual(receipt["original_status"], "failed")
            self.assertEqual(set(receipt["proofs"]), {"source", "enriched"})

    def test_strict_receipt_admission(self):
        for side in ("source", "enriched"):
            self.assertIs(
                retained_history.finalization(
                    "verification", result=verification(side), side=side, **facts(side)
                ),
                True,
            )
        for field, value in [
            ("strict_verification", False),
            ("strict_verification", 1),
            ("acknowledged_loss", 1),
            ("corruption", 1),
            ("observed_acknowledged", 0),
            ("acknowledged", True),
            ("acknowledged_loss", 0.0),
            ("mirrored_offset_policy", True),
            ("run_id", "other-case"),
            ("topic", "other-topic"),
            ("diagnostic_only", True),
            ("diagnostic_only", 0),
            ("diagnostic_order_errors", 1),
        ]:
            result = verification()
            result[field] = value
            with self.subTest(field=field, value=value), self.assertRaises(
                RuntimeError
            ):
                retained_history.finalization(
                    "verification", result=result, side="source", **facts()
                )
        with self.assertRaises(RuntimeError):
            retained_history.finalization(
                "verification", result=verification(), side="foreign"
            )

    def test_expected_plan_and_owner_are_bound(self):
        for field, value in [
            ("case", "other"),
            ("owner", "foreign"),
            ("plan", dict(run_id="case", topic="wrong", mirrored=False)),
            ("plan", dict(run_id="case", topic="orders", mirrored=0)),
        ]:
            requested = facts()
            requested[field] = value
            with self.subTest(field=field, value=value), self.assertRaises(
                RuntimeError
            ):
                retained_history.finalization(
                    "verification", result=verification(), side="source", **requested
                )

    def test_survivor_changes_are_permitted_only_for_the_target(self):
        initial = identities()
        self.assertIs(
            retained_history.finalization(
                "survivors", initial=initial, final=initial, target=None
            ),
            True,
        )
        for field in ("id", "start"):
            final = copy.deepcopy(initial)
            final["processor"][field] = "f" * 64 if field == "id" else "later"
            with self.subTest(field=field):
                self.assertIs(
                    retained_history.finalization(
                        "survivors", initial=initial, final=final, target="processor"
                    ),
                    True,
                )
                with self.assertRaisesRegex(
                    RuntimeError, "unrelated survivor restarted"
                ):
                    retained_history.finalization(
                        "survivors", initial=initial, final=final, target="postgres"
                    )

    def test_incomplete_or_malformed_survivor_facts_refuse(self):
        initial = identities()
        for changed in (
            {},
            {key: row for key, row in initial.items() if key != "processor"},
            dict(initial, foreign=initial["processor"]),
            dict(initial, processor=initial["postgres"]),
            dict(initial, processor=dict(id="short", start="now")),
        ):
            with self.subTest(changed=changed), self.assertRaises(RuntimeError):
                retained_history.finalization(
                    "survivors", initial=changed, final=initial, target=None
                )
        with self.assertRaises(RuntimeError):
            retained_history.finalization(
                "survivors", initial=initial, final=initial, target="unknown"
            )

    def test_actual_verifier_entry_preserves_rejected_receipt(self):
        experiment = control.Experiment.__new__(control.Experiment)
        with tempfile.TemporaryDirectory() as directory:
            state = Path(directory)
            case_inputs(state)

            def launch(role, actor, *, output):
                output.mkdir(parents=True)
                (output / "verification.json").write_text(json.dumps(verification()))
                return "owned-verifier"

            with patch.object(lab, "STATE", state), patch.object(
                lab, "launch", launch
            ), patch.object(lab, "wait", return_value=True):
                result = experiment.verify("case", "source")
                self.assertEqual(result["result"], verification())
                with self.assertRaisesRegex(RuntimeError, "strict full-body/ACK"):
                    experiment.verify("case", "enriched")
            self.assertEqual(
                len(list(state.glob("cases/case/*/verifications/*/verification.json"))),
                2,
            )
