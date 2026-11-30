"""Offline qualification of the active typed evidence boundary."""

import copy
import hashlib
import json
from pathlib import Path
import sys
import tempfile
import unittest
from unittest.mock import patch
from types import SimpleNamespace

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "scripts"))
import lab
import retained_evidence as native


class RetainedEvidence(unittest.TestCase):
    def setUp(self):
        self.temporary = tempfile.TemporaryDirectory()
        self.addCleanup(self.temporary.cleanup)
        self.root = Path(self.temporary.name).resolve()
        self.case = self.root / "results/cases/test-case"
        self.directory = self.case / "grafana"
        self.fixture = {
            "run": "test-case",
            "payload_seed": "seed",
            "start_ms": 1,
            "requests": 1,
            "logs_per_request": 1,
            "metric_points": 1,
        }
        self.signals = {}
        for signal in ("metrics", "logs", "traces"):
            path = self.directory / signal / "requests.jsonl"
            path.parent.mkdir(parents=True)
            path.write_text("{}\n")
            self.signals[signal] = {
                "complete": True,
                "history_sha256": hashlib.sha256(path.read_bytes()).hexdigest(),
                "exact_attribute_type_fidelity": True,
                "counts": {
                    "missing_acknowledged_ids": [],
                    "unexpected_ids": [],
                    "duplicate_copies_returned_by_query": 0,
                },
            }
        self.save(self.case / "fixture.json", self.fixture)
        self.save(self.case / "case.json", {"kind": "healthy"})
        self.report = self.case / "readback.json"
        self.value = {
            "backend": "grafana",
            "fixture": self.fixture,
            "projection_diagnostic": False,
            "signals": self.signals,
        }
        self.save(
            self.directory / "fenced.json",
            native.check(self.root, "fence", directory=str(self.directory)),
        )
        self.save(self.report, self.value)

    def save(self, path, value):
        path.write_text(json.dumps(value))

    def classify(self):
        return native.check(
            self.root,
            "classify",
            report=str(self.report),
            backend="grafana",
            fixture=str(self.case / "fixture.json"),
            directory=str(self.directory),
            projection=False,
        )

    def test_exact_context_and_failed_value_cuts(self):
        self.assertFalse(self.classify()["missing"])
        for signal in self.signals:
            value = copy.deepcopy(self.value)
            value["signals"][signal]["counts"]["missing_acknowledged_ids"] = [7]
            self.save(self.report, value)
            self.assertTrue(self.classify()["missing"])

    def test_malformed_inventory_and_wrong_bindings_fail(self):
        mutations = [
            lambda v: v.update(signals={}),
            lambda v: v.update(backend="victoria"),
            lambda v: v["fixture"].update(run="other"),
            lambda v: v.update(projection_diagnostic=True),
            lambda v: v["signals"]["logs"].update(history_sha256="a" * 64),
            lambda v: v["signals"]["traces"].update(
                exact_attribute_type_fidelity=False
            ),
            lambda v: v["signals"]["traces"].pop("exact_attribute_type_fidelity"),
            lambda v: v["signals"]["logs"].update(complete=False),
            lambda v: v["signals"]["logs"]["counts"].update(unexpected_ids=[8]),
        ]
        for mutate in mutations:
            value = copy.deepcopy(self.value)
            mutate(value)
            self.save(self.report, value)
            with self.assertRaises(RuntimeError):
                self.classify()

    def test_false_changed_and_dangling_fences_fail(self):
        path = self.directory / "fenced.json"
        for stopped in (False, "true", None):
            self.save(
                path,
                {
                    "actors_stopped": stopped,
                    "histories": {
                        k: v["history_sha256"] for k, v in self.signals.items()
                    },
                },
            )
            with self.assertRaises(RuntimeError):
                self.classify()
        path.unlink()
        path.symlink_to(self.case / "absent")
        with self.assertRaises(RuntimeError):
            native.check(self.root, "fence", directory=str(self.directory))

    def test_duplicate_and_missing_loki_cut_still_publishes_failure(self):
        value = copy.deepcopy(self.value)
        value["signals"]["logs"]["counts"].update(
            missing_acknowledged_ids=[7], duplicate_copies_returned_by_query=1
        )
        self.save(self.report, value)
        self.assertTrue(self.classify()["duplicates"])
        witnesses = native.check(self.root, "case-witnesses", case=str(self.case))
        result = native.check(
            self.root,
            "loki-summary",
            report=str(self.report),
            case="test-case",
            variant="native",
            before=witnesses,
            after=witnesses,
        )
        self.assertFalse(result["passed"])
        self.assertFalse(result["summary"]["no_returned_duplicates"])
        self.assertEqual(
            result["summary"]["signals"]["logs"]["counts"][
                "missing_acknowledged_ids_first_16"
            ],
            [7],
        )

    def test_loki_cannot_relabel_another_backend_or_changed_source(self):
        witnesses = native.check(self.root, "case-witnesses", case=str(self.case))
        for mutation in (
            lambda v: v.update(backend="victoria"),
            lambda v: v["fixture"].update(run="another-case"),
        ):
            value = copy.deepcopy(self.value)
            mutation(value)
            self.save(self.report, value)
            with self.assertRaises(RuntimeError):
                native.check(
                    self.root,
                    "loki-summary",
                    report=str(self.report),
                    case="test-case",
                    variant="native",
                    before=witnesses,
                    after=witnesses,
                )
        self.save(self.report, self.value)
        with self.assertRaisesRegex(RuntimeError, "witnesses differ"):
            native.check(
                self.root,
                "loki-summary",
                report=str(self.report),
                case="test-case",
                variant="native",
                before={},
                after={},
            )

    def test_existing_fence_is_never_reminted(self):
        with patch.object(lab, "ROOT", self.root), patch.object(
            lab, "running_actors", return_value=[]
        ), patch.object(lab, "save") as save:
            lab.fence(self.directory)
            save.assert_not_called()

    def test_exit_zero_without_fresh_output_does_not_qualify(self):
        output = self.case / "fresh.json"
        with patch.object(lab, "ROOT", self.root), patch.object(
            lab,
            "tool",
            return_value=SimpleNamespace(returncode=0, stdout="", stderr=""),
        ):
            with self.assertRaises(RuntimeError):
                lab.verify(
                    "grafana", self.case / "fixture.json", self.directory, output
                )
            self.assertTrue(output.with_suffix(".log").is_file())

    def test_old_report_cannot_qualify_a_no_op_job(self):
        with patch.object(lab, "ROOT", self.root), patch.object(lab, "tool") as tool:
            with self.assertRaisesRegex(RuntimeError, "already exists"):
                lab.verify(
                    "grafana", self.case / "fixture.json", self.directory, self.report
                )
            tool.assert_not_called()

    def test_readiness_ignores_partial_tail_and_requires_new_recent_ack(self):
        path = self.directory / "reader/reads.jsonl"
        path.parent.mkdir()
        rows = [
            {
                "signal": s,
                "kind": k,
                "result": "fidelity-mismatch",
                "ack_completed_at": "2026-01-01T00:00:02.123456789Z",
            }
            for s in self.signals
            for k in ("old", "recent")
        ]
        path.write_text("\n".join(map(json.dumps, rows)) + '\n{"signal":')
        self.assertTrue(
            native.check(
                self.root, "ready", path=str(path), after="2026-01-01T00:00:01Z"
            )
        )
        self.assertFalse(
            native.check(
                self.root,
                "ready",
                path=str(path),
                after="2026-01-01T00:00:02.123456999Z",
            )
        )
        path.unlink()
        path.symlink_to(self.case / "absent")
        with self.assertRaises(RuntimeError):
            native.check(self.root, "ready", path=str(path))

    def test_changed_fixture_case_binding_and_missing_metadata_block_cleanup(self):
        fixture = dict(self.fixture, run="another-case")
        self.save(self.case / "fixture.json", fixture)
        value = copy.deepcopy(self.value)
        value["fixture"] = fixture
        self.save(self.report, value)
        with self.assertRaisesRegex(RuntimeError, "owning case"):
            self.classify()
        with self.assertRaisesRegex(RuntimeError, "owning case"):
            native.check(self.root, "audit-plan", selected="grafana")
        self.save(self.case / "fixture.json", self.fixture)
        self.save(self.report, self.value)
        self.save(self.case / "case.json", {"kind": "healthy", "run": "another-case"})
        with self.assertRaisesRegex(RuntimeError, "owning case"):
            native.check(self.root, "audit-plan", selected="grafana")
        (self.case / "case.json").unlink()
        with self.assertRaisesRegex(RuntimeError, "lacks case.json"):
            native.check(self.root, "audit-plan", selected="grafana")

    def test_retirement_requires_all_current_source_witnesses(self):
        files = list(self.case.rglob("requests.jsonl")) + [
            self.case / "case.json",
            self.case / "fixture.json",
            self.directory / "fenced.json",
        ]
        hashes = {
            str(path.relative_to(self.root)): hashlib.sha256(
                path.read_bytes()
            ).hexdigest()
            for path in files
        }
        self.save(
            self.root / "results/retired-cases.json",
            {"test-case": "results/cleanup.json"},
        )
        receipt = {
            "cases": ["test-case"],
            "owned_resources_absent": True,
            "witnesses": hashes,
        }
        self.save(self.root / "results/cleanup.json", receipt)
        self.assertEqual(native.check(self.root, "audit-plan", selected="grafana"), [])
        del hashes[
            str((self.directory / "metrics/requests.jsonl").relative_to(self.root))
        ]
        self.save(self.root / "results/cleanup.json", receipt)
        with self.assertRaisesRegex(RuntimeError, "fixture witnesses"):
            native.check(self.root, "audit-plan", selected="grafana")

    def test_whole_audit_plan_and_retirement_ownership(self):
        self.assertEqual(
            len(native.check(self.root, "audit-plan", selected="grafana")), 1
        )
        self.save(
            self.root / "results/retired-cases.json",
            {"test-case": "results/cleanup.json"},
        )
        self.save(
            self.root / "results/cleanup.json",
            {"cases": ["test-case"], "owned_resources_absent": True, "witnesses": {}},
        )
        with self.assertRaisesRegex(RuntimeError, "fixture witnesses"):
            native.check(self.root, "audit-plan", selected="grafana")
        self.save(
            self.root / "results/retired-cases.json", {"test-case": "../foreign.json"}
        )
        with self.assertRaisesRegex(RuntimeError, "escaped"):
            native.check(self.root, "audit-plan", selected="grafana")


if __name__ == "__main__":
    unittest.main()
