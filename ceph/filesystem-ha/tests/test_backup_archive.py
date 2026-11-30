"""Actual-byte backup gates reject corruption, missing bodies and archive links."""

import hashlib
import importlib.util
import io
import json
from pathlib import Path
import sys
import tarfile
import tempfile
from types import SimpleNamespace
import unittest
from unittest.mock import patch

SCRIPTS = Path(__file__).resolve().parents[1] / "scripts"
sys.path.insert(0, str(SCRIPTS))
spec = importlib.util.spec_from_file_location(
    "ceph_backup_control", SCRIPTS / "backup.py"
)
backup = importlib.util.module_from_spec(spec)
spec.loader.exec_module(backup)


class ArchiveChecks(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.identity = backup.backup_report.require_reporter()

    def setUp(self):
        self.temp = tempfile.TemporaryDirectory()
        self.addCleanup(self.temp.cleanup)
        self.root = Path(self.temp.name).resolve()
        self.enterContext(patch.object(backup.lab, "ROOT", self.root))
        self.backup_id = "b" * 32
        self.run = "a" * 32
        self.results = self.root / "results"
        self.relative = f"backups/{self.backup_id}/{self.run}.tar"
        self.path = self.results / self.relative
        self.path.parent.mkdir(parents=True)
        self.external = self.results / "exports/test/journal.jsonl"
        self.external.parent.mkdir(parents=True)
        self.body = hashlib.shake_256(f"42193:{self.run}:0".encode()).digest(128)
        record = dict(
            run=self.run,
            sequence=0,
            bytes=128,
            path="/objects/" + self.run + "/0",
            sha256=hashlib.sha256(self.body).hexdigest(),
        )
        self.witness = (
            json.dumps(record | {"event": "attempt"})
            + "\n"
            + json.dumps(record | {"event": "ack"})
            + "\n"
        ).encode()
        self.external.write_bytes(self.witness)

    def archive(self, body=None, link=None, omit=False, duplicate=False):
        with tarfile.open(self.path, "w:") as stream:
            members = [("journal.jsonl", self.witness)]
            if not omit:
                members.append(("bodies/0", self.body if body is None else body))
            if duplicate:
                members.append(members[-1])
            for name, data in members:
                entry = tarfile.TarInfo(name)
                entry.size = len(data)
                stream.addfile(entry, io.BytesIO(data))
            if link:
                entry = tarfile.TarInfo("bodies/1")
                entry.type = link
                entry.linkname = "journal.jsonl"
                stream.addfile(entry)

    def validate(self):
        return backup.backup_report.native(
            "--validate-archive", (self.path, self.run, self.external)
        )

    def manifest(self):
        path = self.path.parent / "manifest.json"
        value = {
            "backup": self.backup_id,
            "quiescent_cut": True,
            "file_level_only": True,
            "source_fixture": {"id": "c" * 32, "run": self.run, "fsid": "old-fsid"},
            "entries": [{"path": self.relative, "run": self.run, **self.validate()}],
            "total_acks": 1,
            "total_bytes": 128,
        }
        path.write_text(json.dumps(value))
        return path, value

    def test_exact_actual_bytes(self):
        self.archive()
        self.assertEqual(
            self.validate(),
            {
                "acks": 1,
                "bytes": 128,
                "sha256": hashlib.sha256(self.path.read_bytes()).hexdigest(),
                "archive_bytes": self.path.stat().st_size,
                "journal_sha256": hashlib.sha256(self.witness).hexdigest(),
                "ambiguous_or_incomplete": 0,
            },
        )

    def test_same_length_corruption_rejected(self):
        self.archive(body=b"x" * 128)
        with self.assertRaisesRegex(RuntimeError, "oracle"):
            self.validate()

    def test_missing_ack_body_rejected(self):
        self.archive(omit=True)
        with self.assertRaisesRegex(RuntimeError, "ACK set"):
            self.validate()

    def test_archive_link_rejected(self):
        for kind in (tarfile.SYMTYPE, tarfile.LNKTYPE):
            self.archive(link=kind)
            with self.assertRaisesRegex(RuntimeError, "entry or link"):
                self.validate()

    def test_duplicate_member_rejected(self):
        self.archive(duplicate=True)
        with self.assertRaisesRegex(RuntimeError, "Duplicate archive member"):
            self.validate()

    def test_wrong_external_witness_rejected(self):
        self.archive()
        self.external.write_bytes(self.witness + b"\n")
        with self.assertRaisesRegex(RuntimeError, "external ACK cut"):
            self.validate()

    def test_raw_nul_in_witness_is_rejected(self):
        self.witness = self.witness[:-1] + b"\0invalid\n"
        self.external.write_bytes(self.witness)
        self.archive()
        with self.assertRaisesRegex(RuntimeError, "Raw NUL"):
            self.validate()

    def test_unacknowledged_intent_is_counted_without_an_archived_body(self):
        attempt = json.loads(self.witness.splitlines()[0])
        attempt.update(
            sequence=1,
            path=f"/objects/{self.run}/1",
            sha256=hashlib.sha256(
                hashlib.shake_256(f"42193:{self.run}:1".encode()).digest(128)
            ).hexdigest(),
        )
        self.witness += (json.dumps(attempt) + "\n").encode()
        self.external.write_bytes(self.witness)
        self.archive()
        proof = self.validate()
        self.assertEqual((proof["acks"], proof["ambiguous_or_incomplete"]), (1, 1))

    def test_linked_evidence_rejected(self):
        self.archive()
        saved = self.path.rename(self.path.with_suffix(".saved"))
        self.path.symlink_to(saved)
        with self.assertRaisesRegex(RuntimeError, "regular unlinked"):
            self.validate()

    def test_manifest_and_dispatch_identity_proof(self):
        self.archive()
        path, manifest = self.manifest()
        verification = backup.verify_manifest(path, self.identity)
        self.assertEqual(verification["manifest"], manifest)
        identity = verification["archives"][self.relative]
        backup.check_archive_identity(self.path, identity)
        copy = self.path.with_suffix(".replace")
        copy.write_bytes(self.path.read_bytes())
        copy.replace(self.path)
        with self.assertRaisesRegex(RuntimeError, "changed after native validation"):
            backup.check_archive_identity(self.path, identity)

    def test_manifest_rejects_mismatched_journal_digest_and_duplicate_run(self):
        self.archive()
        path, manifest = self.manifest()
        row = manifest["entries"][0]
        row["journal_sha256"] = "0" * 64
        path.write_text(json.dumps(manifest))
        with self.assertRaisesRegex(RuntimeError, "differs from manifest"):
            backup.verify_manifest(path, self.identity)
        row["journal_sha256"] = hashlib.sha256(self.witness).hexdigest()
        manifest["entries"].append(row)
        path.write_text(json.dumps(manifest))
        with self.assertRaisesRegex(RuntimeError, "duplicate backup run"):
            backup.verify_manifest(path, self.identity)

    def test_raw_nul_in_manifest_is_rejected(self):
        self.archive()
        path, _ = self.manifest()
        path.write_bytes(path.read_bytes() + b"\0invalid\n")
        with self.assertRaisesRegex(RuntimeError, "Raw NUL"):
            backup.verify_manifest(path, self.identity)

    def test_restore_preflights_before_live_calls_or_fixture_creation(self):
        self.archive()
        path, _ = self.manifest()
        self.archive(body=b"x" * 128)
        with (
            patch.object(sys, "argv", ["backup.py", "restore"]),
            patch.dict(backup.os.environ, {"BACKUP_MANIFEST": str(path)}),
            patch.object(backup.lab, "native") as native,
            self.assertRaisesRegex(RuntimeError, "oracle"),
        ):
            backup.main()
        native.assert_not_called()
        self.assertFalse((self.results / "fixture.json").exists())
        self.assertEqual(list(self.results.glob("backup-restore-*")), [])

    def test_archive_replaced_during_preparation_does_not_create_fixture(self):
        self.archive()
        path, _ = self.manifest()

        def resources_only(*args):
            self.assertEqual(args, ("resources.py",))
            copy = self.path.with_suffix(".replace")
            copy.write_bytes(self.path.read_bytes())
            copy.replace(self.path)
            return SimpleNamespace(stdout="{}")

        with (
            patch.object(sys, "argv", ["backup.py", "restore"]),
            patch.dict(backup.os.environ, {"BACKUP_MANIFEST": str(path)}),
            patch.object(backup.lab, "native", side_effect=resources_only) as native,
            patch.object(backup.checks, "ssh", return_value=SimpleNamespace(stdout="new-fsid")),
            self.assertRaisesRegex(RuntimeError, "changed after native validation"),
        ):
            backup.main()
        native.assert_called_once_with("resources.py")
        self.assertFalse((self.results / "fixture.json").exists())


if __name__ == "__main__":
    unittest.main()
