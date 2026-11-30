"""Negative controls for the independent witness gate; no cluster required."""

import hashlib
import importlib.util
import json
from pathlib import Path
import sys
import tempfile
import unittest
from unittest.mock import patch
from types import SimpleNamespace

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "scripts"))
spec = importlib.util.spec_from_file_location(
    "cephfs_checks", Path(sys.path[0]) / "test.py"
)
checks = importlib.util.module_from_spec(spec)
spec.loader.exec_module(checks)


class History(unittest.TestCase):
    def setUp(self):
        self.directory = tempfile.TemporaryDirectory()
        self.addCleanup(self.directory.cleanup)
        self.root = Path(self.directory.name).resolve()
        self.enterContext(patch.object(checks.lab, "ROOT", self.root))
        exports = self.root / "results/exports/test"
        exports.mkdir(parents=True)
        self.path = exports / "journal.jsonl"
        (self.root / "files-workload").mkdir()
        (self.root / "files-workload/main.cpp").write_bytes(b"test source")
        self.run = "a" * 32
        self.row = {
            "run": self.run,
            "sequence": 0,
            "path": "/objects/" + self.run + "/0",
            "bytes": 13,
            "sha256": hashlib.sha256(
                hashlib.shake_256(("42193:" + self.run + ":0").encode()).digest(13)
            ).hexdigest(),
        }

    def write(self, rows):
        self.path.write_text("".join(json.dumps(row) + "\n" for row in rows))

    def test_ack_and_incomplete_intent_stay_distinct(self):
        self.write([self.row | {"event": "attempt"}])
        self.assertEqual(
            checks.history(self.path, self.run)["ambiguous_or_incomplete"], 1
        )
        self.write([self.row | {"event": "attempt"}, self.row | {"event": "ack"}])
        self.assertEqual(checks.history(self.path, self.run)["acknowledged_bytes"], 13)

    def test_matching_but_wrong_payload_hash_is_rejected(self):
        bad = self.row | {"sha256": "0" * 64}
        self.write([bad | {"event": "attempt"}, bad | {"event": "ack"}])
        with self.assertRaisesRegex(RuntimeError, "independent"):
            checks.history(self.path, self.run)

    def test_ack_without_intent_is_rejected(self):
        self.write([self.row | {"event": "ack"}])
        with self.assertRaises(ValueError):
            checks.history(self.path, self.run)

    def test_duplicate_ack_is_rejected(self):
        self.write(
            [self.row | {"event": "attempt"}] + [self.row | {"event": "ack"}] * 2
        )
        with self.assertRaises(ValueError):
            checks.history(self.path, self.run)

    def test_truncated_history_is_rejected(self):
        self.path.write_text(json.dumps(self.row | {"event": "attempt"}))
        with self.assertRaisesRegex(RuntimeError, "Incomplete"):
            checks.history(self.path, self.run)

    def test_foreign_path_is_rejected(self):
        self.write([self.row | {"event": "attempt", "path": "/objects/foreign/0"}])
        with self.assertRaises(ValueError):
            checks.history(self.path, self.run)

    def test_ack_ambiguous_and_unfinished_attempts_remain_distinct(self):
        rows = []
        for sequence, outcome in [(0, "ack"), (1, "ambiguous"), (2, None)]:
            value = self.row | {
                "sequence": sequence,
                "path": f"/objects/{self.run}/{sequence}",
                "sha256": hashlib.sha256(hashlib.shake_256(
                    f"42193:{self.run}:{sequence}".encode()
                ).digest(13)).hexdigest(),
            }
            rows.append(value | {"event": "attempt"})
            if outcome:
                rows.append(value | {"event": outcome})
        self.write(rows)
        self.assertEqual(checks.history(self.path, self.run), {
            "attempts": 3, "acks": 1, "ambiguous_or_incomplete": 2,
            "acknowledged_bytes": 13,
        })

    def test_counter_types_and_publication_order_are_strict(self):
        for field, value in [
            ("sequence", True), ("sequence", 0.0), ("sequence", -1),
            ("bytes", True), ("bytes", 13.0), ("bytes", 0),
            ("bytes", 16777217),
        ]:
            with self.subTest(field=field, value=value):
                self.write([self.row | {"event": "attempt", field: value}])
                with self.assertRaises(ValueError):
                    checks.history(self.path, self.run)
        for rows in [
            [self.row | {"event": "attempt"}] * 2,
            [self.row | {"event": "ambiguous"}],
            [self.row | {"event": "unknown"}],
        ]:
            self.write(rows)
            with self.assertRaises(ValueError):
                checks.history(self.path, self.run)

    def test_large_integral_sequence_and_crlf_framing(self):
        sequence = 9007199254740993
        row = self.row | {
            "sequence": sequence, "path": f"/objects/{self.run}/{sequence}",
            "sha256": hashlib.sha256(hashlib.shake_256(
                f"42193:{self.run}:{sequence}".encode()
            ).digest(13)).hexdigest(),
        }
        self.path.write_bytes(b"".join(
            json.dumps(row | {"event": event}).encode() + b"\r\n"
            for event in ["attempt", "ack"]
        ))
        self.assertEqual(checks.history(self.path, self.run)["acks"], 1)
        self.path.write_bytes(self.path.read_bytes().replace(b"\r\n", b"\r", 1))
        self.assertEqual(checks.history(self.path, self.run)["acks"], 1)

    def test_raw_nul_is_not_json_eof(self):
        line = json.dumps(self.row | {"event": "attempt"}).encode()
        self.path.write_bytes(line + b"\0invalid\n")
        with self.assertRaises(ValueError):
            checks.history(self.path, self.run)

    def test_only_canonical_owned_exports_are_accepted(self):
        self.write([self.row | {"event": "attempt"}])
        outside = self.root / "foreign.jsonl"
        outside.write_bytes(self.path.read_bytes())
        linked = self.path.with_name("linked.jsonl")
        linked.symlink_to(self.path)
        alias = self.path.parent / "nested/../journal.jsonl"
        (self.path.parent / "nested").mkdir()
        for path in [outside, linked, alias]:
            with self.subTest(path=path), self.assertRaises(RuntimeError):
                checks.history(path, self.run)

    def test_same_count_witness_replacement_cannot_pass_guest_readback(self):
        self.write([self.row | {"event": "attempt"}, self.row | {"event": "ack"}])
        output = self.root / "output"
        output.mkdir()
        source = hashlib.sha256(b"test source").hexdigest()
        stdout = json.dumps(dict(event="source", sha256=source)) + "\n" + json.dumps(
            dict(event="verified", missing_ack=0, wrong=0, acks=1)
        ) + "\n"

        def guest(*args):
            self.assertEqual(args[:4], ("workload.py", "verify", "2", self.run))
            row = self.row | {
                "sequence": 1, "path": f"/objects/{self.run}/1",
                "sha256": hashlib.sha256(hashlib.shake_256(
                    f"42193:{self.run}:1".encode()
                ).digest(13)).hexdigest(),
            }
            self.write([row | {"event": "attempt"}, row | {"event": "ack"}])
            return SimpleNamespace(stdout=stdout, stderr="")

        with patch.object(checks.lab, "native", side_effect=guest):
            with self.assertRaisesRegex(RuntimeError, "changed during guest"):
                checks.verify_export(self.path, self.run, output)
        self.assertEqual(len(list(output.glob("fresh-verify-*.log"))), 1)
        with patch.object(checks.lab, "native", return_value=SimpleNamespace(
            stdout=stdout, stderr=""
        )):
            self.assertEqual(checks.verify_export(self.path, self.run, output)["acks"], 1)

    def test_byte_identical_replacement_during_readback_is_rejected(self):
        self.write([self.row | {"event": "attempt"}, self.row | {"event": "ack"}])
        output = self.root / "output"
        output.mkdir()
        source = hashlib.sha256(b"test source").hexdigest()
        stdout = json.dumps(dict(event="source", sha256=source)) + "\n" + json.dumps(
            dict(event="verified", missing_ack=0, wrong=0, acks=1)
        ) + "\n"

        def guest(*args):
            temporary = self.path.with_suffix(".replacement")
            temporary.write_bytes(self.path.read_bytes())
            temporary.replace(self.path)
            return SimpleNamespace(stdout=stdout, stderr="")

        with patch.object(checks.lab, "native", side_effect=guest):
            with self.assertRaisesRegex(RuntimeError, "changed during guest"):
                checks.verify_export(self.path, self.run, output)

    def test_export_refuses_foreign_guest_path_before_hashing(self):
        response = SimpleNamespace(stdout=json.dumps({
            "export": "/results/exports/../../foreign", "sha256": "0" * 64,
        }))
        with (
            patch.object(checks.lab, "native", return_value=response),
            patch.object(checks.offline_report, "digest") as digest,
            self.assertRaisesRegex(RuntimeError, "owned export"),
        ):
            checks.export(1, self.run)
        digest.assert_not_called()

    def test_stale_checker_refuses_before_cluster_observation(self):
        with (
            patch.object(checks.offline_report, "identity",
                         return_value=("0" * 64, "binary")),
            patch.object(checks.offline_report.subprocess, "check_output",
                         return_value="1" * 64),
            patch.object(checks.lab, "native") as native,
        ):
            with self.assertRaisesRegex(RuntimeError, "stale"):
                checks.fixture()
            native.assert_not_called()


if __name__ == "__main__":
    unittest.main()
