import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest
from unittest.mock import patch

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "scripts"))
import curate


def save(path, data):
    path.write_text(json.dumps(data), encoding="utf-8")


@unittest.skipUnless(
    os.environ.get("CDC_CHECK_REPORT_EVIDENCE") == "1",
    "run make check-report-evidence for the native reporter",
)
class CaseReportTest(unittest.TestCase):
    def setUp(self):
        temporary = tempfile.TemporaryDirectory()
        self.addCleanup(temporary.cleanup)
        self.root = Path(temporary.name).resolve()
        self.run_id = "run-one"
        self.case = self.root / "results/cases" / self.run_id
        self.case.mkdir(parents=True)
        self.status = {
            "run": self.run_id,
            "fixture": "fixture",
            "kind": "worker-recovery",
            "passed": True,
            "actor_exit_codes": {"reader": 0, "writer": 0},
            "cleanup_errors": [],
        }
        save(self.case / "status.json", self.status)
        save(self.case / "case.json", self.status)
        for name in (
            "source-manifest",
            "reconciled",
            "durability",
            "compression",
            "replicas",
            "disk-settled",
            "reconciliation-dag",
        ):
            save(
                self.case / f"{name}.json",
                {
                    "volumes": {},
                    "allocated_data_bytes": 0,
                    "external_journal_logical_bytes": 0,
                },
            )
        writer = [
            json.dumps(
                {
                    "event": "ack",
                    "receipt": f"{self.run_id}:{seq}",
                    "phase": "healthy",
                    "duration_ms": duration,
                }
            )
            for seq, duration in enumerate([1, 2, 3, 4, 10], start=1)
        ]
        (self.case / "writer.jsonl").write_text("\n".join(writer) + "\n")
        (self.case / "reader.jsonl").write_text(
            '{"event":"read","result":"ok","phase":"healthy","duration_ms":1}\n'
        )

    def native(self, directory=None):
        directory = self.case if directory is None else directory
        return subprocess.run(
            [curate.BINARY, self.root],
            input=json.dumps(
                {
                    "evidence": directory.relative_to(self.root).as_posix(),
                    "status": self.status,
                }
            ),
            text=True,
            capture_output=True,
            timeout=10,
        )

    def test_measured_case(self):
        result = self.native()
        self.assertEqual(result.returncode, 0, result.stderr)
        observed = json.loads(result.stdout)["operations"]["ack:healthy"]
        self.assertEqual(observed["results"], {"ack": 5})
        self.assertEqual(observed["operation_latency"]["p50"], 3)
        self.assertEqual(observed["operation_latency"]["p999"], 10)

    def test_foreign_manifest(self):
        save(self.case / "case.json", {**self.status, "fixture": "another"})
        self.assertIn("case manifest does not match", self.native().stderr)

    def test_wrong_directory_and_external_link(self):
        renamed = self.case.with_name("renamed")
        self.case.rename(renamed)
        self.assertIn("case path does not match", self.native(renamed).stderr)
        self.case.symlink_to(renamed, target_is_directory=True)
        self.assertIn("linked case evidence", self.native().stderr)

    def test_missing_or_unrelated_actor_proof(self):
        reader = self.case / "reader.jsonl"
        reader.unlink()
        self.assertIn("missing or non-regular", self.native().stderr)
        reader.write_text('{"event":"read","result":"ok"}\n')
        writer = self.case / "writer.jsonl"
        writer.write_text(writer.read_text().replace(self.run_id, "other-run"))
        self.assertIn("acknowledgement belongs to another", self.native().stderr)

    def test_backfill_refuses_different_signal_directory(self):
        self.status["kind"] = "backfill-recovery"
        save(self.case / "status.json", self.status)
        save(self.case / "case.json", self.status)
        save(
            self.case / "backfill.json",
            {
                "signal": "correct-run",
                "evidence": "results/cases/wrong-run",
                "request_rows_after_retry": 1,
            },
        )
        self.assertIn("case path does not match", self.native().stderr)

    def test_abandoned_latest_case_blocks_selection(self):
        for kind in curate.KINDS:
            case = self.case.with_name(kind)
            case.mkdir()
            status = {**self.status, "kind": kind, "run": kind}
            save(case / "case.json", status)
            save(case / "status.json", status)
        candidate = self.case.with_name("abandoned")
        candidate.mkdir()
        save(candidate / "case.json", {**self.status, "run": "abandoned"})
        with patch.object(curate, "ROOT", self.root):
            with self.assertRaisesRegex(RuntimeError, "no terminal status"):
                curate.select_cases()

    def test_publish_rejects_links_and_preserves_old_report_on_failure(self):
        published = self.root / "QUALIFICATION.json"
        original = self.root / "original.json"
        save(original, {"previous": True})
        published.symlink_to(original)
        with self.assertRaisesRegex(RuntimeError, "linked qualification"):
            curate.publish(published, {})
        self.assertEqual(json.loads(original.read_text()), {"previous": True})
        published.unlink()
        original.rename(published)
        with self.assertRaises(ValueError):
            curate.publish(published, {"invalid": float("nan")})
        self.assertEqual(json.loads(published.read_text()), {"previous": True})
        self.assertFalse(list(self.root.glob(".qualification-*")))
        curate.publish(published, {"updated": True})
        self.assertEqual(json.loads(published.read_text()), {"updated": True})


if __name__ == "__main__":
    unittest.main()
