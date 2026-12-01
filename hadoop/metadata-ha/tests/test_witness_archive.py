import hashlib
import io
import json
from pathlib import Path
import tarfile
import tempfile
from types import SimpleNamespace
import unittest
from unittest.mock import patch

from replica_evidence import ReplicaEvidence
import teardown


RUN = "1" * 32
FIXTURE = "a" * 32
JOURNAL = f"./{RUN}/journal.jsonl"
RECORD = b'{"event":"ack","sequence":1}\n'


def tar_bytes(entries):
    handle = io.BytesIO()
    with tarfile.open(fileobj=handle, mode="w:") as bundle:
        for name, value in entries:
            member = tarfile.TarInfo(name)
            if value is None:
                member.type = tarfile.SYMTYPE
                member.linkname = JOURNAL
                bundle.addfile(member)
            else:
                member.size = len(value)
                bundle.addfile(member, io.BytesIO(value))
    return handle.getvalue()


class WitnessArchiveTests(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.evidence = ReplicaEvidence()

    def setUp(self):
        directory = tempfile.TemporaryDirectory()
        self.addCleanup(directory.cleanup)
        self.root = Path(directory.name).resolve()
        self.archive = self.root / "test.tar"

    def check(self, raw, required=(JOURNAL,)):
        self.archive.write_bytes(raw)
        return self.evidence.check(
            "witness-archive", archive=str(self.archive), required_journals=required
        )

    def test_same_archive_bytes_bind_journal_and_complete_tar(self):
        raw = tar_bytes([(JOURNAL, RECORD), (f"./{RUN}/phase", b"healthy")])
        self.assertEqual(
            self.check(raw),
            {
                "archive_sha256": hashlib.sha256(raw).hexdigest(),
                "journals": {JOURNAL: hashlib.sha256(RECORD).hexdigest()},
            },
        )

    def test_refuses_missing_repeated_linked_and_invalid_members(self):
        for entries, message in (
            ([(f"./{RUN}/phase", b"test")], "known case witness is missing"),
            ([(JOURNAL, RECORD), (JOURNAL[2:], RECORD)], "Repeated"),
            ([(JOURNAL, RECORD), ("./extra", None)], "Unexpected type"),
            ([(JOURNAL, RECORD), ("../extra", b"x")], "Unsafe"),
            ([(JOURNAL, RECORD.rstrip() + b"\x00\n")], "Invalid JSON"),
        ):
            with (
                self.subTest(entries=entries),
                self.assertRaisesRegex(RuntimeError, message),
            ):
                self.check(tar_bytes(entries))

    def test_refuses_incomplete_frame_and_archive_alias(self):
        raw = tar_bytes([(JOURNAL, RECORD)])
        with self.assertRaisesRegex(RuntimeError, "Invalid witness tar size"):
            self.check(raw[:-1])
        with self.assertRaisesRegex(RuntimeError, "missing its end markers"):
            self.check(raw[:-1] + b"x")
        link = self.root / "alias.tar"
        link.symlink_to(self.archive)
        with self.assertRaisesRegex(RuntimeError, "physical regular file"):
            self.evidence.check(
                "witness-archive", archive=str(link), required_journals=[]
            )

    def test_active_teardown_uses_readback_and_keeps_invalid_tar(self):
        results = self.root / "results"
        case = results / "cases" / RUN / "case.json"
        case.parent.mkdir(parents=True)
        fixture = {"id": FIXTURE}
        (results / "fixture.json").write_text(json.dumps(fixture))
        case.write_text(json.dumps({"fixture": fixture["id"], "run_id": RUN}))
        commands = []

        def compose(*args, **kwargs):
            commands.append(args)
            return SimpleNamespace(stdout="")

        def run(*args, stdout, **kwargs):
            stdout.write(raw)

        with (
            patch.object(teardown.lab, "ROOT", self.root),
            patch.object(teardown.lab, "command", compose),
            patch.object(teardown, "subprocess", SimpleNamespace(run=run)),
            patch.object(teardown.sys, "argv", ["teardown.py", "infrastructure"]),
        ):
            raw = tar_bytes([("./wrong/phase", b"lost")])
            with self.assertRaisesRegex(RuntimeError, "known case witness is missing"):
                teardown.main()
            self.assertFalse(any("down" in args for args in commands))
            (rejected,) = results.glob("teardown-*")
            self.assertEqual((rejected / "witness.tar").read_bytes(), raw)
            self.assertFalse((rejected / "receipt.json").exists())
            raw = tar_bytes([(JOURNAL, RECORD)])
            with patch("builtins.print"):
                teardown.main()
        self.assertEqual(sum("down" in args for args in commands), 1)
        (completed,) = results.glob("teardown-*/completed.json")
        receipt = json.loads(completed.read_text())
        self.assertEqual(receipt["fixture"], fixture)
        self.assertEqual(receipt["archive_sha256"], hashlib.sha256(raw).hexdigest())

    def test_refuses_a_case_bound_to_a_different_run(self):
        results = self.root / "results"
        case = results / "cases" / RUN / "case.json"
        case.parent.mkdir(parents=True)
        case.write_text(json.dumps({"fixture": FIXTURE, "run_id": "2" * 32}))
        with self.assertRaisesRegex(ValueError, "Wrong witness case identity"):
            teardown.required_journals(results, {"id": FIXTURE}, self.evidence)

    def test_nonempty_case_without_identity_blocks_export(self):
        results = self.root / "results"
        directory = results / "cases" / RUN
        directory.mkdir(parents=True)
        fixture = {"id": FIXTURE}
        (results / "fixture.json").write_text(json.dumps(fixture))
        self.assertEqual(
            teardown.required_journals(results, fixture, self.evidence), []
        )
        (directory / "failure.json").write_text("{}")
        with (
            patch.object(teardown.lab, "ROOT", self.root),
            patch.object(teardown.lab, "command") as compose,
            self.assertRaisesRegex(ValueError, "has no identity"),
        ):
            teardown.archive(self.evidence)
        compose.assert_not_called()

    def test_missing_index_requires_exact_completed_archive_for_known_cases(self):
        results = self.root / "results"
        case = results / "cases" / RUN / "case.json"
        case.parent.mkdir(parents=True)
        case.write_text(json.dumps({"fixture": FIXTURE, "run_id": RUN}))
        with self.assertRaisesRegex(ValueError, "Fixture index missing"):
            teardown.required_journals(results, None, self.evidence)
        archive = results / "teardown-1"
        archive.mkdir()
        raw = tar_bytes([(JOURNAL, RECORD)])
        (archive / "witness.tar").write_bytes(raw)
        completed = archive / "completed.json"
        value = {
            **self.check(raw),
            "fixture": {"id": FIXTURE},
            "infrastructure_removed": True,
        }
        completed.write_text(json.dumps(value))
        self.assertEqual(teardown.required_journals(results, None, self.evidence), [])
        value["archive_sha256"] = "0" * 64
        completed.write_text(json.dumps(value))
        with self.assertRaisesRegex(ValueError, "archive differs"):
            teardown.required_journals(results, None, self.evidence)


if __name__ == "__main__":
    unittest.main()
