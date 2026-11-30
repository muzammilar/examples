"""Disposable-copy controls for the native file-restore publisher."""

import hashlib
import importlib.util
import json
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest
from unittest.mock import patch

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT / "scripts"))
spec = importlib.util.spec_from_file_location(
    "file_restore_report", ROOT / "scripts/backup_report.py"
)
report = importlib.util.module_from_spec(spec)
spec.loader.exec_module(report)


class NativeRestoreReport(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.binary = ROOT / ".build/backup-report/cephfs-backup-report"
        if not cls.binary.is_file():
            raise unittest.SkipTest(
                "Build the native backup report to run publisher controls"
            )

    def setUp(self):
        self.temporary = tempfile.TemporaryDirectory()
        self.addCleanup(self.temporary.cleanup)
        self.root = Path(self.temporary.name).resolve()
        self.results = self.root / "results"
        self.create = self.results / "backup-create-100000000000"
        self.restore = self.results / "backup-restore-200000000000"
        self.manifest = self.results / "backups" / ("a" * 32) / "manifest.json"
        self.archive = self.manifest.parent / "run.tar"
        self.write(self.archive, b"actual archive bytes", raw=True)
        self.write(self.root / "files-workload/main.cpp", b"source", raw=True)
        self.metadata = {
            "backup": "a" * 32,
            "source_fixture": {"id": "b" * 32, "fsid": "source"},
            "quiescent_cut": True,
            "file_level_only": True,
            "total_acks": 1,
            "total_bytes": 2,
            "entries": [
                {
                    "path": str(self.archive.relative_to(self.results)),
                    "sha256": hashlib.sha256(self.archive.read_bytes()).hexdigest(),
                    "archive_bytes": self.archive.stat().st_size,
                    "acks": 1,
                    "bytes": 2,
                }
            ],
        }
        self.write(self.manifest, self.metadata)
        self.write(
            self.create / "status.json",
            {"passed": True, "manifest": str(self.manifest.relative_to(self.root))},
        )
        self.restored = {
            "passed": True,
            "source_fsid": "source",
            "destination_fsid": "destination",
            "total_acks": 1,
            "acknowledged_bytes": 2,
            "acknowledged_loss": 0,
            "regenerated": False,
        }
        self.write(self.restore / "status.json", self.restored)
        self.write(
            self.results / "retired-fixture-destination.json",
            {"id": "c" * 32, "fsid": "destination", "restored_from": "a" * 32},
        )
        for fixture in ("b" * 32, "c" * 32):
            self.write(
                self.results / ("destroyed-" + fixture + ".json"),
                {"fixture": fixture, "containers_absent": True, "volume_absent": True},
            )
        for folder, command, stamp in (
            (self.create, "backup", 99000000000),
            (self.restore, "restore", 199000000000),
        ):
            self.write(
                self.results / f"resources-{stamp}.jsonl",
                json.dumps({"command": [command]}) + "\n",
                raw=True,
            )
            for phase in ("before", "after"):
                self.write(
                    folder / f"resources-{phase}.json",
                    {
                        "guests": {},
                        "df": {},
                        "osd_perf": {},
                        "data_pool_config": {},
                        "metadata_pool_config": {},
                        "virtual_disks": [],
                    },
                )
            self.write(folder / "duration.json", {"elapsed_s": 1})
        self.selected = json.loads(self.native("--inputs").stdout)
        for value in self.selected.values():
            value["summary"] = {"evidence": value["path"]}

    def write(self, path, value, raw=False):
        path.parent.mkdir(parents=True, exist_ok=True)
        if raw:
            path.write_bytes(value if isinstance(value, bytes) else value.encode())
        else:
            path.write_text(json.dumps(value))

    def native(self, mode="--report", check=True):
        return subprocess.run(
            [
                str(self.binary),
                mode,
                str(self.root),
                str(self.manifest),
                str(self.create),
                str(self.restore),
            ],
            input=json.dumps(getattr(self, "selected", {})),
            text=True,
            capture_output=True,
            timeout=15,
            check=check,
        )

    def test_complete_restore_and_raw_preservation(self):
        before = {p: p.read_bytes() for p in self.results.rglob("*") if p.is_file()}
        result = json.loads(self.native().stdout)
        self.assertEqual(result["manifest"], self.metadata)
        self.assertEqual(result["restore"], self.restored)
        self.assertEqual(result["archive_total_bytes"], self.archive.stat().st_size)
        self.assertEqual(before, {p: p.read_bytes() for p in before})

    def test_wrong_manifest_or_restore_identity_fails(self):
        for changes in (
            {"source_fsid": "foreign"},
            {"destination_fsid": "source"},
            {"passed": False},
            {"acknowledged_loss": 1},
            {"regenerated": True},
            {"total_acks": 2},
        ):
            with self.subTest(changes=changes):
                self.write(self.restore / "status.json", self.restored | changes)
                self.assertNotEqual(self.native(check=False).returncode, 0)

    def test_archive_corruption_and_duplicate_entries_fail(self):
        self.write(self.archive, b"wrong", raw=True)
        self.assertNotEqual(self.native(check=False).returncode, 0)
        self.write(self.archive, b"actual archive bytes", raw=True)
        self.write(
            self.manifest, self.metadata | {"entries": self.metadata["entries"] * 2}
        )
        self.assertNotEqual(self.native(check=False).returncode, 0)

    def test_resource_rebinding_and_cleanup_failure_fail(self):
        self.selected["backup"]["sha256"] = "changed"
        self.assertNotEqual(self.native(check=False).returncode, 0)
        self.selected["backup"]["sha256"] = hashlib.sha256(
            Path(self.selected["backup"]["path"]).read_bytes()
        ).hexdigest()
        fixture = "b" * 32
        self.write(
            self.results / ("destroyed-" + fixture + ".json"),
            {"fixture": fixture, "containers_absent": True, "volume_absent": False},
        )
        self.assertNotEqual(self.native(check=False).returncode, 0)


class ReportPublication(unittest.TestCase):
    def test_different_existing_report_is_preserved(self):
        with tempfile.TemporaryDirectory() as temporary:
            output = Path(temporary).resolve() / "output.json"
            output.write_text('{"old":true}\n')
            with self.assertRaisesRegex(RuntimeError, "Existing report differs"):
                report.publish(output, {"new": True})
            self.assertEqual(output.read_text(), '{"old":true}\n')

    def test_equal_report_is_not_rewritten(self):
        with tempfile.TemporaryDirectory() as temporary:
            output = Path(temporary).resolve() / "output.json"
            output.write_text('{"old":true}\n')
            before = output.stat()
            report.publish(output, {"old": True})
            self.assertEqual(output.read_text(), '{"old":true}\n')
            self.assertEqual(output.stat().st_mtime_ns, before.st_mtime_ns)

    def test_fresh_report_and_linked_ancestry(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary).resolve()
            output = root / "output.json"
            report.publish(output, {"new": True})
            self.assertEqual(json.loads(output.read_text()), {"new": True})
            (root / "linked").symlink_to(root, target_is_directory=True)
            with self.assertRaisesRegex(RuntimeError, "linked"):
                report.publish(root / "linked/other.json", {"new": True})
            self.assertFalse((root / "other.json").exists())

    def test_interrupted_write_leaves_no_partial_final_report(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary).resolve()
            output = root / "output.json"
            # The second fsync is the cleanup directory boundary.
            with patch.object(
                report.os, "fsync", side_effect=[OSError("disk error"), None]
            ):
                with self.assertRaisesRegex(OSError, "disk error"):
                    report.publish(output, {"new": True})
            self.assertFalse(output.exists())
            self.assertEqual(list(root.iterdir()), [])
            report.publish(output, {"new": True})
            self.assertEqual(json.loads(output.read_text()), {"new": True})

    def test_concurrent_occupied_destination_is_not_replaced(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary).resolve()
            output = root / "output.json"

            def occupied(source, target):
                target.write_text('{"concurrent":true}\n')
                raise FileExistsError(target)

            with patch.object(report.os, "link", side_effect=occupied):
                with self.assertRaisesRegex(RuntimeError, "Existing report differs"):
                    report.publish(output, {"new": True})
            self.assertEqual(output.read_text(), '{"concurrent":true}\n')
            self.assertEqual(list(root.iterdir()), [output])


if __name__ == "__main__":
    unittest.main()
