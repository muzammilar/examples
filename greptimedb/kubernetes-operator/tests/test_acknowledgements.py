"""Replay the same local journal gates used by live operator experiments."""

from datetime import datetime, timezone
import json
from pathlib import Path
import tempfile
import unittest
from unittest.mock import Mock, patch

import runtime


class AcknowledgementGates(unittest.TestCase):
    def setUp(self):
        temporary = tempfile.TemporaryDirectory()
        self.addCleanup(temporary.cleanup)
        root = Path(temporary.name).resolve()
        bindings = patch.object(runtime, "ROOT", root)
        bindings.start()
        self.addCleanup(bindings.stop)
        self.case = "k8s-rolling-control"
        self.journal = root / f"fault-{self.case}.jsonl"
        self.start = datetime(2026, 11, 16, tzinfo=timezone.utc)

    def append(self, stage, first, at, count=7):
        with self.journal.open("a") as stream:
            stream.write(
                json.dumps(dict(stage=stage, first=first, at=at, count=count)) + "\n"
            )

    def state(self, mode, **fields):
        return runtime.acknowledgement_state(mode, self.case, at=self.start, **fields)

    def test_progress_ignores_only_the_incomplete_tail_and_requires_live_producer(self):
        self.assertEqual(self.state("after"), [])
        with self.assertRaises(RuntimeError):
            self.state("wal-minority")
        self.append("ack", 1, "2026-11-16T00:00:00.000000999Z")
        for first in (2, 3, 4):
            self.append("ack", first, "2026-11-16T00:00:00.000001000Z")
        with self.journal.open("a") as stream:
            stream.write('{"stage":"ack"')
        self.assertEqual([record["first"] for record in self.state("after")], [2, 3, 4])
        exited = Mock()
        exited.poll.side_effect = [None, 0]
        with self.assertRaisesRegex(RuntimeError, "producer exited"):
            runtime.wait_progress(self.case, exited, after=self.start, timeout=2)

    def test_wal_grace_and_independent_final_reconciliation(self):
        self.journal.touch()
        with self.assertRaisesRegex(RuntimeError, "lacks an acknowledged baseline"):
            self.state("wal-minority")
        self.append("ack", 0, "2026-11-16T00:00:00Z", 1)
        self.append("ack", 1, "2026-11-16T00:00:10.000000999Z")
        self.append("ambiguous", 2, "2026-11-16T00:00:11Z")
        self.assertEqual(self.state("wal-minority"), 0)
        self.append("ack", 3, "2026-11-16T00:00:10.000001000Z", 9)
        self.assertEqual(self.state("wal-minority"), 9)
        proof = {
            "acknowledged": 17,
            "observed_attempted": 17,
            "missing_acknowledged": 0,
            "wrong_values": 0,
            "duplicates": 0,
        }
        self.assertEqual(
            self.state("final", reconciliation=proof),
            {
                "acknowledged_rows": 17,
                "first_ack_after_injection_seconds": 0.0,
            },
        )
        with self.assertRaisesRegex(RuntimeError, "reconciliation differs"):
            self.state("final", reconciliation=proof | {"missing_acknowledged": 1})
        with self.journal.open("a") as stream:
            stream.write('{"stage":"ack"')
        with self.assertRaisesRegex(RuntimeError, "incomplete journal record"):
            self.state("final", reconciliation=proof)

    def test_duplicate_acknowledgements_cannot_satisfy_progress(self):
        for at in ("2026-11-16T00:00:01Z", "2026-11-16T00:00:02Z"):
            self.append("ack", 1, at)
        with self.assertRaisesRegex(RuntimeError, "duplicate acknowledged batch ID"):
            self.state("after")
