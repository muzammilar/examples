"""Negative controls for persisted-history reconciliation, independent of native DB."""

import hashlib
import json
import os
import subprocess
import tempfile
import unittest
from pathlib import Path

from live_journal import reconcile
import write_journal_results as native
from unittest.mock import patch


class JournalReconciliation(unittest.TestCase):
    def test_acknowledged_loss_wrong_bodies_duplicates_and_unknown_rows_fail(self):
        header = "id,customer,symbol,day,qty,price\n"
        seed_row = "0,2,3,4,5,6\n"
        row = [1, 7, 8, 9, 10, 11]
        good = "1,7,8,9,10,11\n"
        events = [
            {"kind": "intent", "id": 1, "row": row},
            {"kind": "write", "id": 1, "status": "ok"},
        ]
        with tempfile.TemporaryDirectory() as directory:
            seed, output = (
                Path(directory).resolve() / "seed.csv",
                Path(directory).resolve() / "out.csv",
            )
            seed.write_text(header + seed_row)
            output.write_text(header + seed_row + good)
            self.assertEqual(reconcile(seed, output, events)["acknowledged"], 1)
            for body in [
                seed_row,
                seed_row + good + good,
                seed_row + good.replace("11", "12"),
                seed_row + good + "2,1,1,1,1,1\n",
                seed_row.replace("2", "3") + good,
            ]:
                with self.subTest(body=body), self.assertRaises(RuntimeError):
                    output.write_text(header + body)
                    reconcile(seed, output, events)

    def test_applied_ambiguous_intent_is_not_counted_as_acknowledged(self):
        header = "id,customer,symbol,day,qty,price\n"
        events = [
            {"kind": "intent", "id": 1, "row": [1, 2, 3, 4, 5, 6]},
            {"kind": "write", "id": 1, "status": "error"},
        ]
        with tempfile.TemporaryDirectory() as directory:
            seed, output = (
                Path(directory).resolve() / "seed.csv",
                Path(directory).resolve() / "out.csv",
            )
            seed.write_text(header)
            output.write_text(header + "1,2,3,4,5,6\n")
            proof = reconcile(seed, output, events)
            self.assertEqual(proof["acknowledged"], 0)
            self.assertEqual(proof["applied_unacknowledged_intents"], 1)
            with self.assertRaisesRegex(RuntimeError, "reused"):
                reconcile(seed, output, events + [events[0]])
            with self.assertRaisesRegex(RuntimeError, "preceding intent"):
                reconcile(seed, output, [events[1]])

    def test_strict_bigint_schema_and_witness_relationships(self):
        with tempfile.TemporaryDirectory() as directory:
            seed, output = (
                Path(directory).resolve() / "seed.csv",
                Path(directory).resolve() / "out.csv",
            )
            header = "id,customer,symbol,day,qty,price\n"
            seed.write_text(header)
            row = [1, -(2**63), 2**63 - 1, 4, 5, 6]
            intent = {"kind": "intent", "id": 1, "row": row}
            ack = {"kind": "write", "id": 1, "status": "ok"}
            body = ",".join(map(str, row))
            output.write_text(header + body + "\n")
            self.assertEqual(
                reconcile(seed, output, [intent, ack])["live_rows_verified"], 1
            )
            for events in (
                [intent, ack, ack],
                [ack, intent],
                [intent | {"id": 2}],
                [intent | {"id": True}],
                [intent | {"row": [1, 2, 3]}],
                [intent | {"row": [1, 2**63, 3, 4, 5, 6]}],
            ):
                with self.subTest(events=events), self.assertRaises(RuntimeError):
                    reconcile(seed, output, events)
            for bad in (
                body + ",7",
                body.replace("1,", "01,", 1),
                "1,2,3,4,5,9223372036854775808",
                '"1",2,3,4,5,6',
            ):
                output.write_text(header + bad + "\n")
                with self.subTest(body=bad), self.assertRaises(RuntimeError):
                    reconcile(seed, output, [intent, ack])
            seed.write_text(header.replace("price", "wrong"))
            output.write_text(seed.read_text())
            with self.assertRaisesRegex(RuntimeError, "schema"):
                reconcile(seed, output, [])

    def test_seed_duplicates_and_live_overlap_cannot_publish_a_complete_body_proof(
        self,
    ):
        with tempfile.TemporaryDirectory() as directory:
            seed, output = (
                Path(directory).resolve() / "seed.csv",
                Path(directory).resolve() / "out.csv",
            )
            header, row = "id,customer,symbol,day,qty,price\n", "1,2,3,4,5,6\n"
            seed.write_text(header + row + row)
            output.write_text(seed.read_text())
            with self.assertRaisesRegex(RuntimeError, "unique"):
                reconcile(seed, output, [])
            seed.write_text(header + row)
            output.write_text(header + row + row)
            with self.assertRaisesRegex(RuntimeError, "overlaps"):
                reconcile(
                    seed,
                    output,
                    [{"kind": "intent", "id": 1, "row": [1, 2, 3, 4, 5, 6]}],
                )

    def test_exact_descriptor_digest_and_line_endings(self):
        with tempfile.TemporaryDirectory() as directory:
            seed, output = (
                Path(directory).resolve() / "seed.csv",
                Path(directory).resolve() / "out.csv",
            )
            for ending in (b"\n", b"\r\n", b"\r", b""):
                body = b"id,customer,symbol,day,qty,price\r\n1,2,3,4,5,6" + ending
                seed.write_bytes(body)
                output.write_bytes(body)
                proof = reconcile(seed, output, [])
                self.assertEqual(proof["seed_rows_verified"], 1)
                self.assertEqual(
                    proof["export_sha256"], hashlib.sha256(body).hexdigest()
                )

    def test_link_fifo_noncanonical_path_and_duplicate_json_refuse(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory).resolve()
            seed, output = root / "seed.csv", root / "out.csv"
            seed.write_text("id,customer,symbol,day,qty,price\n")
            output.symlink_to(seed)
            with self.assertRaisesRegex(RuntimeError, "linked"):
                reconcile(seed, output, [])
            output.unlink()
            os.mkfifo(output)
            with self.assertRaisesRegex(RuntimeError, "regular"):
                reconcile(seed, output, [])
            output.unlink()
            output.write_bytes(seed.read_bytes())
            for path in (root / "sub/../out.csv",):
                with self.assertRaisesRegex(RuntimeError, "normalized"):
                    reconcile(seed, path, [])
            for witness, diagnostic in (
                (b'[{"kind":"intent","id":1,"id":2}]', b"duplicate"),
                (b'[]\0[{"kind":"write","id":99,"status":"ok"}]', b"raw NUL"),
            ):
                with self.subTest(diagnostic=diagnostic):
                    result = subprocess.run(
                        [native.BINARY, "--reconcile-bodies", seed, output],
                        input=witness,
                        capture_output=True,
                        env={},
                        timeout=5,
                    )
                    self.assertEqual(result.returncode, 2)
                    self.assertEqual(result.stdout, b"")
                    self.assertIn(diagnostic, result.stderr)

    def test_witness_frame_limit_refuses_without_partial_stdout(self):
        with tempfile.TemporaryFile() as stream:
            for _ in range(65):
                stream.write(b" " * (1024 * 1024))
            stream.seek(0)
            result = subprocess.run(
                [native.BINARY, "--reconcile-bodies", "/unused-seed", "/unused-output"],
                stdin=stream,
                capture_output=True,
                env={},
                timeout=10,
            )
        self.assertEqual(result.returncode, 2)
        self.assertEqual(result.stdout, b"")
        self.assertIn(b"64 MiB", result.stderr)

    def test_live_and_restore_preflight_before_any_mutation(self):
        import live_journal
        import journal_restore
        import duckdb_recovery
        import publish_duckdb_recovery

        for entry, args in (
            (live_journal.run, ()),
            (journal_restore.restore, (Path("missing"),)),
            (duckdb_recovery.run, ()),
            (publish_duckdb_recovery.publish, (Path("missing"),)),
        ):
            with (
                self.subTest(entry=entry.__module__),
                patch.object(
                    native, "preflight", side_effect=RuntimeError("stale body checker")
                ),
                patch.object(live_journal.bench, "capture") as transport,
            ):
                with self.assertRaisesRegex(RuntimeError, "stale body checker"):
                    entry(*args)
                transport.assert_not_called()

    def test_reconciliation_rejects_changed_workflow_tool(self):
        pin = ("source", "binary")
        with (
            patch.object(native, "preflight", return_value=("source", "rebuilt")),
            patch.object(native.subprocess, "run") as launch,
            self.assertRaisesRegex(native.ReporterChanged, "workflow admission"),
        ):
            reconcile(Path("seed"), Path("export"), [], expected_pin=pin)
        launch.assert_not_called()
        with (
            patch.object(native, "preflight", return_value=pin),
            patch.object(native.subprocess, "run"),
            patch.object(native, "identity", return_value=("new", "binary")),
            self.assertRaisesRegex(native.ReporterChanged, "during verification"),
        ):
            reconcile(Path("seed"), Path("export"), [], expected_pin=pin)


if __name__ == "__main__":
    unittest.main()
