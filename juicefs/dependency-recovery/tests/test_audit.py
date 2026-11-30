"""Exercise the native plan and the Compose reader's evidence handoff offline."""

import hashlib
import json
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest
from unittest.mock import patch

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT / "scripts"))
import audit


class Oracle(unittest.TestCase):
    def setUp(self):
        temporary = tempfile.TemporaryDirectory()
        self.addCleanup(temporary.cleanup)
        self.root = Path(temporary.name).resolve()
        self.run_id = "a" * 32
        self.body = hashlib.shake_256(f"96517:{self.run_id}:0".encode()).digest(16)
        self.sha256 = hashlib.sha256(self.body).hexdigest()
        self.intent = {
            "run": self.run_id,
            "sequence": 0,
            "bytes": len(self.body),
            "sha256": self.sha256,
            "event": "attempt",
        }
        self.ack = dict(self.intent, event="ack")
        self.journal = self.root / "journals" / f"{self.run_id}.jsonl"
        self.journal.parent.mkdir()
        self.write_journal(self.intent, self.ack)
        (self.root / "fixture.json").write_text(
            json.dumps(
                dict(
                    uuid="owned",
                    files=1,
                    live_files=1,
                    payload_bytes=16,
                    runs=[self.run_id],
                )
            )
        )
        self.slice = {"id": 1234, "size": 16, "len": 16}
        self.tree = {
            "Setting": {
                "UUID": "owned",
                "Name": "juicefs-lab",
                "Storage": "s3",
                "Bucket": "http://s3:8333/juicefs",
                "Compression": "none",
            },
            "FSTree": {
                "attr": {"type": "directory"},
                "entries": {
                    self.run_id: {
                        "entries": {
                            "0": {
                                "attr": {"type": "regular", "length": 16},
                                "chunks": [{"index": 0, "slices": [self.slice]}],
                            }
                        }
                    }
                },
            },
        }

    def write_journal(self, *rows):
        self.journal.write_text("".join(json.dumps(row) + "\n" for row in rows))

    def plan(self, *, success=True):
        (self.root / "dump.json").write_text(json.dumps(self.tree))
        completed = subprocess.run(
            [
                ROOT / ".build/report-curator/release/juicefs-qualification-report",
                "--audit-plan",
                self.root,
                "fixture.json",
                "dump.json",
            ],
            capture_output=True,
            text=True,
            timeout=10,
        )
        if success:
            self.assertEqual(completed.returncode, 0, completed.stderr)
            return json.loads(completed.stdout)
        self.assertNotEqual(completed.returncode, 0)
        self.assertEqual(completed.stdout, "")
        return completed.stderr

    def test_slice_key_and_bound_inputs(self):
        plan = self.plan()
        self.assertEqual(
            plan["required"],
            [
                {
                    "key": "juicefs-lab/chunks/0/1/1234_0_16",
                    "bytes": 16,
                    "sha256": self.sha256,
                }
            ],
        )
        self.assertEqual(
            plan["inputs"][str(self.journal.relative_to(self.root))],
            hashlib.sha256(self.journal.read_bytes()).hexdigest(),
        )
        self.slice["off"] = 1
        self.assertIn("slice boundaries", self.plan(success=False))

    def test_changed_ack_checksum_is_rejected(self):
        self.write_journal(self.intent, dict(self.ack, sha256="0" * 64))
        self.assertIn("differs from intent", self.plan(success=False))

    def test_unresolved_intent_is_rejected(self):
        self.write_journal(self.intent)
        self.assertIn("Unreconciled attempt", self.plan(success=False))

    def test_reordered_ack_is_rejected(self):
        self.write_journal(self.ack, self.intent)
        self.assertIn("Unordered or duplicate outcome", self.plan(success=False))

    def test_linked_journal_directory_is_rejected(self):
        directory = self.journal.parent
        saved = directory.rename(self.root / "saved-journals")
        directory.symlink_to(saved, target_is_directory=True)
        self.assertIn("real directory", self.plan(success=False))

    def test_empty_fixture_has_no_native_body_evidence(self):
        fixture_path = self.root / "fixture.json"
        fixture = json.loads(fixture_path.read_text())
        fixture["runs"] = []
        fixture_path.write_text(json.dumps(fixture))
        self.tree["FSTree"]["entries"] = {}
        with patch.object(audit, "copies") as copies:
            result = audit.verify(self.plan(), self.root)
            self.assertEqual(result["acks"], 0)
            self.assertIn("No native bodies were read", result["note"])
            copies.assert_not_called()
        del self.tree["FSTree"]
        self.assertIn("Missing FSTree", self.plan(success=False))

    def test_reader_refuses_unbound_plan(self):
        with self.assertRaisesRegex(ValueError, "Missing audit fixture"):
            audit.verify({"inputs": {}, "required": [], "ambiguous": []}, self.root)

    def test_reader_refuses_changed_mounted_inputs_after_read(self):
        plan = self.plan()

        def change_journal(*_):
            self.write_journal(self.intent)
            return 3, 48

        with patch.object(audit, "copies", side_effect=change_journal):
            with self.assertRaisesRegex(ValueError, "evidence changed"):
                audit.verify(plan, self.root)
        with patch.object(audit, "copies") as copies:
            with self.assertRaisesRegex(ValueError, "evidence changed"):
                audit.verify(plan, self.root)
            copies.assert_not_called()

    def test_distinct_owners_and_every_body_are_required(self):
        plan = self.plan()
        metadata = json.dumps(
            {"chunks": [{"offset": 0, "size": 16, "file_id": "7,abc"}]}
        ).encode()
        owners = [{"url": f"volume{i}:8080"} for i in range(1, 4)]
        found = json.dumps({"locations": owners}).encode()
        with patch.object(
            audit, "get", side_effect=[metadata, found, *([self.body] * 3)]
        ) as get:
            result = audit.verify(plan, self.root)
            self.assertEqual((result["acks"], result["native_replica_bytes"]), (1, 48))
            for i, site in enumerate(get.call_args_list[2:], 1):
                self.assertEqual(
                    site.args, (f"http://volume{i}:8080/7,abc?proxied=true", 16)
                )
        with patch.object(
            audit, "get", side_effect=[metadata, found, self.body, self.body, b"x" * 16]
        ):
            with self.assertRaisesRegex(ValueError, "replica body mismatch"):
                audit.verify(plan, self.root)
        duplicate = json.dumps({"locations": [*owners, owners[0]]}).encode()
        with patch.object(audit, "get", side_effect=[metadata, duplicate]):
            with self.assertRaisesRegex(ValueError, "Not three native volume owners"):
                audit.verify(plan, self.root)
