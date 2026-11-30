"""Regression controls for native witness admission, with no backend access."""

import hashlib
import importlib
import json
from pathlib import Path
import sys
import tempfile
import unittest
from unittest.mock import Mock, patch

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "scripts"))
lifecycle = importlib.import_module("lifecycle")
witness_gate = importlib.import_module("witness_gate")

RUN = "a" * 32
ARCHIVE = "b" * 32
ACTOR = f"results/cases/{RUN}/greptime/metrics"


def write(path, value):
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(json.dumps(value) + "\n")


class WitnessGuards(unittest.TestCase):
    def setUp(self):
        temporary = tempfile.TemporaryDirectory()
        self.addCleanup(temporary.cleanup)
        self.root = Path(temporary.name).resolve()
        self.case = self.root / "results/cases" / RUN
        self.actor = self.root / ACTOR
        self.actor.mkdir(parents=True)
        self.fixture = {"run": RUN, "series": 1, "points": 10, "logs": 10}
        write(self.case / "case.json", {"run": RUN})
        write(self.case / "fixture.json", self.fixture)

    def gate(self, mode, *arguments):
        return witness_gate.run(mode, *arguments, root=self.root)

    def stop(self):
        receipt = {
            "verified": True,
            "witnesses": self.gate("witness-inventory")["witnesses"],
            "cases": [RUN],
            "scope": "synthetic stop projection",
        }
        write(self.root / "results/verified-down.json", receipt)
        write(self.root / "results/plan.json", {"state": "removed"})
        return receipt

    def retire(self):
        receipt = self.stop()
        directory = self.root / "results/teardowns" / ARCHIVE
        write(directory / "verified-down.json", receipt)
        write(directory / "plan.json", {"state": "removed"})
        write(
            directory / "status.json",
            receipt
            | {
                "owned_resources_absent": True,
                "removed_workload_image_id": "sha256:" + "c" * 64,
            },
        )
        write(
            self.root / "results/retired-cases.json",
            {RUN: str((directory / "status.json").relative_to(self.root))},
        )
        return directory

    def test_new_witness_invalidates_destructive_receipt(self):
        receipt = self.stop()
        self.assertEqual(self.gate("teardown-admission"), receipt)
        write(self.actor / "configuration.json", {"changed": True})
        with (
            patch.object(lifecycle, "ROOT", self.root),
            patch.object(lifecycle, "command") as docker,
        ):
            with self.assertRaisesRegex(RuntimeError, "stale"):
                lifecycle.destroy()
            docker.assert_not_called()

    def test_restarted_service_leaves_volume_deletion_ineligible(self):
        self.stop()
        with (
            patch.object(lifecycle, "ROOT", self.root),
            patch.object(
                lifecycle, "command", return_value=Mock(stdout="live-cid\n")
            ) as docker,
            patch.object(lifecycle.subprocess, "check_output") as direct_docker,
        ):
            with self.assertRaisesRegex(RuntimeError, "restarted"):
                lifecycle.destroy()
            docker.assert_called_once_with("ps", "--quiet", "--status", "running")
            direct_docker.assert_not_called()

    def test_conflicting_duplicate_verified_fields_are_rejected(self):
        receipt = self.stop()
        path = self.root / "results/verified-down.json"
        path.write_text(
            json.dumps(receipt).replace(
                '"verified": true', '"verified": false, "verified": true'
            )
        )
        with self.assertRaisesRegex(RuntimeError, "Duplicate receipt key"):
            self.gate("teardown-admission")

    def test_foreign_or_incomplete_retirement_cannot_skip_a_fixture(self):
        directory = self.retire()
        self.assertIn(RUN, self.gate("witness-inventory")["retired"])
        (directory / "verified-down.json").unlink()
        with self.assertRaisesRegex(RuntimeError, "verified-down.json"):
            self.gate("witness-inventory")
        write(self.root / "results/retired-cases.json", {RUN: "results/plan.json"})
        with self.assertRaisesRegex(RuntimeError, "completed cleanup evidence"):
            self.gate("witness-inventory")

    def test_changed_and_new_retired_witnesses_are_refused(self):
        self.retire()
        write(self.actor / "configuration.json", {"new": "not in receipt"})
        with self.assertRaisesRegex(RuntimeError, "roster changed"):
            self.gate("witness-inventory")
        (self.actor / "configuration.json").unlink()
        write(self.case / "case.json", {"run": RUN, "changed": True})
        with self.assertRaisesRegex(RuntimeError, "witness changed"):
            self.gate("witness-inventory")

    def test_linked_retirement_parent_is_refused(self):
        directory = self.retire()
        unlinked = directory.with_name("d" * 32)
        directory.rename(unlinked)
        directory.symlink_to(unlinked, target_is_directory=True)
        with self.assertRaisesRegex(RuntimeError, "owned directory"):
            self.gate("witness-inventory")

    def request(self, kind, first=0, last=1):
        return {
            "event": kind,
            "first": first,
            "last_exclusive": last,
            "outcome": "accepted",
            "signal": "metrics",
            "body_sha256": "a" * 64,
        }

    def test_live_poll_skips_torn_tail_and_requires_fresh_same_run(self):
        journal = self.actor / "requests.jsonl"
        journal.write_text(
            "".join(
                json.dumps(self.request("response", i, i + 1)) + "\n" for i in range(5)
            )
            + "{"
        )
        reads = self.actor / "reads.jsonl"
        old = {"event": "read", "kind": "old", "signal": "metrics", "result": "visible"}
        recent = old | {
            "kind": "recent",
            "run": RUN,
            "ack_completed_at": "2026-11-30T00:00:01Z",
        }
        reads.write_text(json.dumps(old) + "\n" + json.dumps(recent) + "\n{")
        self.assertTrue(self.gate("live-observations", "-", ACTOR)[0]["ready"])
        self.assertFalse(
            self.gate("live-observations", "2026-11-30T00:00:01Z", ACTOR)[0][
                "post_restart_visible"
            ]
        )
        self.assertTrue(
            self.gate("live-observations", "2026-11-30T00:00:00Z", ACTOR)[0][
                "post_restart_visible"
            ]
        )
        write(reads, recent | {"run": ARCHIVE})
        with self.assertRaisesRegex(RuntimeError, "Foreign recent"):
            self.gate("live-observations", "-", ACTOR)

    def test_readback_counts_and_missing_ids_bind_to_acknowledged_ranges(self):
        history = self.actor / "requests.jsonl"
        history.write_text(
            "\n".join(
                map(
                    json.dumps,
                    [
                        self.request("intent"),
                        self.request("response"),
                        self.request("intent", 1, 2),
                    ],
                )
            )
            + "\n"
        )
        path = self.actor / "reconciliation-before.json"
        report = {
            "fixture": self.fixture,
            "backend": "greptime",
            "signal": "metrics",
            "protocol": "otlp",
            "mode": "verify-history",
            "complete": True,
            "history_sha256": hashlib.sha256(history.read_bytes()).hexdigest(),
            "result": {
                "acknowledged_records": 1,
                "acknowledged_present": 0,
                "missing_acknowledged_ids": [0],
                "unexpected_ids": [],
                "ambiguous_records": 1,
                "ambiguous_present": 0,
                "ambiguous_absent_at_cut": 1,
            },
        }
        write(path, report)
        output = str(path.relative_to(self.root))
        self.assertEqual(self.gate("readback-admission", ACTOR, output), report)
        write(
            path,
            report | {"result": report["result"] | {"missing_acknowledged_ids": [1]}},
        )
        with self.assertRaisesRegex(RuntimeError, "absent ACK"):
            self.gate("readback-admission", ACTOR, output)
        write(path, report | {"history_sha256": "b" * 64})
        with self.assertRaisesRegex(RuntimeError, "foreign warehouse readback"):
            self.gate("readback-admission", ACTOR, output)


if __name__ == "__main__":
    unittest.main()
