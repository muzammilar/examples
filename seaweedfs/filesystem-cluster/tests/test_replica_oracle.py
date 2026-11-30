"""Corruption/missing-ACK controls for the independent native-copy verifier."""

from contextlib import redirect_stdout
import hashlib
import io
import json
from pathlib import Path
import sys
import tempfile
import unittest
from unittest.mock import patch
from urllib.error import HTTPError

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "scripts"))
import native_audit
from report import journal_proof


class ReplicaOracle(unittest.TestCase):
    def setUp(self):
        root = Path(__file__).resolve().parents[1]
        (root / ".build").mkdir(exist_ok=True)
        self.directory = tempfile.TemporaryDirectory(dir=root / ".build")
        self.addCleanup(self.directory.cleanup)
        self.lab = Path(self.directory.name).resolve()
        self.root = self.lab / "results"
        self.run = "a" * 32
        (self.root / "journals").mkdir(parents=True)
        (self.root / "fixture.json").write_text(
            json.dumps({"id": "fixture-a", "runs": [self.run]})
        )
        self.body = hashlib.shake_256(f"95513:{self.run}:0".encode()).digest(13)
        self.row = {
            "run": self.run,
            "sequence": 0,
            "bytes": 13,
            "sha256": hashlib.sha256(self.body).hexdigest(),
        }
        self.journal = self.root / "journals" / (self.run + ".jsonl")
        self.journal.write_text(
            "".join(
                json.dumps(self.row | {"event": event}) + "\n"
                for event in ["attempt", "ack"]
            )
        )
        self.corrupt = False
        self.missing = False

    def get(self, url):
        if "/status?" in url:
            return json.dumps({"Volumes": [{"Id": 1}]}).encode()
        if "?metadata=true" in url:
            if self.missing:
                raise HTTPError(url, 404, "missing", None, None)
            return json.dumps(
                {"FileSize": 13, "chunks": [{"file_id": "1,abcdef", "size": 13}]}
            ).encode()
        return b"X" * 13 if self.corrupt and "volume1:" in url else self.body

    def run_audit(self, proof=None):
        if proof is None:
            proof = journal_proof(self.lab)
        out = io.StringIO()
        with patch.object(native_audit, "get", self.get), redirect_stdout(out):
            native_audit.main(proof, self.root)
        return json.loads(out.getvalue())

    def test_all_three_bodies_are_checked(self):
        result = self.run_audit()
        self.assertEqual(
            (
                result["acks"],
                result["direct_replica_reads"],
                result["physical_body_bytes"],
            ),
            (1, 3, 39),
        )

    def test_http_namespace_is_verified_with_same_oracle(self):
        root = self.root / "native-http"
        (root / "journals").mkdir(parents=True)
        (root / "fixture.json").write_text(
            json.dumps({"parent_fixture": "fixture-a", "runs": [self.run]})
        )
        (root / "journals" / self.journal.name).write_bytes(self.journal.read_bytes())
        result = self.run_audit()
        self.assertEqual((result["acks"], result["direct_replica_reads"]), (2, 6))

    def test_foreign_http_fixture_is_rejected(self):
        root = self.root / "native-http"
        root.mkdir()
        (root / "fixture.json").write_text(
            json.dumps({"parent_fixture": "other", "runs": []})
        )
        with self.assertRaisesRegex(RuntimeError, "another lab fixture"):
            self.run_audit()

    def test_one_same_length_corrupt_replica_fails(self):
        self.corrupt = True
        with self.assertRaisesRegex(RuntimeError, "Native replica body mismatch"):
            self.run_audit()

    def test_missing_ack_is_not_an_optional_absence(self):
        self.missing = True
        with self.assertRaises(HTTPError):
            self.run_audit()

    def test_truncated_intent_is_rejected(self):
        self.journal.write_text(json.dumps(self.row | {"event": "attempt"}))
        with self.assertRaisesRegex(RuntimeError, "Incomplete external journal"):
            self.run_audit()

    def test_wrong_witness_hash_is_rejected_before_readback(self):
        self.journal.write_text(
            json.dumps(self.row | {"event": "attempt", "sha256": "0" * 64}) + "\n"
        )
        with self.assertRaisesRegex(RuntimeError, "independent payload oracle"):
            self.run_audit()

    def test_terminal_order_and_no_ack_gate(self):
        for events, message in (
            (["ack", "attempt"], "Duplicate or misordered outcome"),
            (["attempt", "ack", "ack"], "Duplicate or misordered outcome"),
            (["attempt", "ambiguous"], "No acknowledged progress"),
        ):
            with self.subTest(events=events):
                self.journal.write_text(
                    "".join(
                        json.dumps(self.row | {"event": event}) + "\n"
                        for event in events
                    )
                )
                with self.assertRaisesRegex(RuntimeError, message):
                    self.run_audit()

    def test_proof_refuses_mutated_mounted_journal_before_copy_reads(self):
        proof = journal_proof(self.lab)
        self.journal.write_bytes(self.journal.read_bytes() + b"\n")
        with patch.object(native_audit, "get") as get:
            with self.assertRaisesRegex(RuntimeError, "Journal proof input changed"):
                native_audit.main(proof, self.root)
            get.assert_not_called()

    def test_completed_body_reads_cannot_qualify_an_advanced_journal(self):
        proof = journal_proof(self.lab)
        get = self.get

        def changed(url):
            if "volume2:8080/1," in url:
                with self.journal.open("ab") as stream:
                    stream.write(b"\n")
            return get(url)

        with patch.object(self, "get", changed):
            with self.assertRaisesRegex(RuntimeError, "Journal proof input changed"):
                self.run_audit(proof)

    def test_missing_proof_roster_and_dangling_http_fixture_fail_closed(self):
        proof = journal_proof(self.lab)
        with self.assertRaisesRegex(RuntimeError, "proof run roster differs"):
            self.run_audit(proof | {"corpora": []})
        child = self.root / "native-http/fixture.json"
        child.parent.mkdir()
        child.symlink_to(child.parent / "missing.json")
        with self.assertRaisesRegex(RuntimeError, "HTTP fixture changed"):
            self.run_audit(proof)
        with self.assertRaisesRegex(RuntimeError, "symlinked evidence"):
            journal_proof(self.lab)

    def test_pending_publication_becomes_required_after_independent_readback(self):
        body = hashlib.shake_256(f"95513:{self.run}:1".encode()).digest(13)
        pending = self.row | {"sequence": 1, "sha256": hashlib.sha256(body).hexdigest()}
        with self.journal.open("a") as stream:
            for event in ("attempt", "ambiguous"):
                stream.write(json.dumps(pending | {"event": event}) + "\n")
        proof = journal_proof(self.lab)
        published = False

        def read(url):
            if "/1?metadata=" in url:
                if not published:
                    raise HTTPError(url, 404, "missing", None, None)
                return json.dumps(
                    {"FileSize": 13, "chunks": [{"file_id": "1,second", "size": 13}]}
                ).encode()
            if "/1,second?" in url:
                return body
            return self.get(url)

        def check():
            out = io.StringIO()
            with patch.object(native_audit, "get", read), redirect_stdout(out):
                native_audit.main(proof, self.root)
            return json.loads(out.getvalue())

        self.assertEqual(check()["ambiguous_absent"], 1)
        published = True
        self.assertEqual(check()["ambiguous_present"], 1)
        receipt = self.root / "observed-publications" / (self.run + "-1.json")
        self.assertEqual(json.loads(receipt.read_bytes()), pending)
        published = False
        with self.assertRaises(HTTPError):
            check()


if __name__ == "__main__":
    unittest.main()
