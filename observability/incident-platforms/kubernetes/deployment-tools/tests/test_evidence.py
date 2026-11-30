"""The normal platform build must be source-bound before any evidence Job starts."""

import importlib.util
import os
from pathlib import Path
import shutil
import sys
import tempfile
from types import ModuleType
import unittest
from unittest.mock import patch

ROOT = Path(__file__).absolute().parents[1]
sys.path.insert(0, str(ROOT / "scripts"))
import evidence_check


class NativeEvidence(unittest.TestCase):
    def setUp(self):
        self.temporary = tempfile.TemporaryDirectory(dir=ROOT / ".build")
        self.addCleanup(self.temporary.cleanup)
        self.base = Path(self.temporary.name).resolve()
        self.root = self.base / "platform"
        self.root.mkdir()
        self.source = self.base / "deployment-tools/case-report"
        self.source.mkdir(parents=True)
        for name in evidence_check.SOURCES:
            dest = self.source / name
            dest.parent.mkdir(exist_ok=True)
            shutil.copyfile(ROOT / "report-tool" / name, dest)
        (self.root / "report-tool").symlink_to("../deployment-tools/case-report")
        binary = self.root / ".build/case-report/debug/incident-kubernetes-case-report"
        binary.parent.mkdir(parents=True)
        shutil.copyfile(ROOT / ".build/case-report/debug" / binary.name, binary)
        binary.chmod(0o700)

    def test_normal_source_and_claim_request(self):
        evidence_check.preflight(self.root)
        self.assertEqual(
            evidence_check.check(self.root, "claims", pvc={"items": []}), {}
        )

    def test_same_mtime_source_change_blocks_before_manifest_job(self):
        source = self.source / "src/evidence.rs"
        before = source.stat()
        source.write_bytes(source.read_bytes() + b"\n// different source\n")
        os.utime(source, ns=(before.st_atime_ns, before.st_mtime_ns))
        fake = ModuleType("lab")
        fake.CONFIG = {}
        fake.CLUSTER = "owned"
        fake.ROOT = self.root
        fake.RESULTS = self.root / "results"
        for name in ("kubectl", "node", "save"):
            setattr(
                fake, name, lambda *args, **kwargs: self.fail("unexpected live action")
            )
        jobs = ModuleType("jobs")
        jobs.workload_job = lambda *args, **kwargs: self.fail(
            "Job started with stale checker"
        )
        jobs.finish_job = jobs.workload_job
        spec = importlib.util.spec_from_file_location(
            "isolated_evidence", ROOT / "scripts/evidence.py"
        )
        module = importlib.util.module_from_spec(spec)
        with patch.dict(sys.modules, {"lab": fake, "jobs": jobs}):
            spec.loader.exec_module(module)
            with self.assertRaisesRegex(RuntimeError, "stale"):
                module.source_proof(self.root / "results/cases/" / ("a" * 32))

    def test_linked_build_or_changed_binary_rejected(self):
        binary, _, _ = evidence_check.identity(self.root)
        binary.rename(binary.with_suffix(".original"))
        binary.symlink_to(binary.with_suffix(".original"))
        with self.assertRaisesRegex(RuntimeError, "unlinked"):
            evidence_check.preflight(self.root)

    def test_different_compiled_identity_or_midflight_change_rejected(self):
        with patch.object(
            evidence_check.subprocess, "check_output", return_value="0" * 64
        ):
            with self.assertRaisesRegex(RuntimeError, "stale"):
                evidence_check.preflight(self.root)
        before = evidence_check.identity(self.root)
        with patch.object(
            evidence_check,
            "identity",
            side_effect=[before, before, (*before[:2], "different")],
        ):
            with self.assertRaisesRegex(RuntimeError, "changed during"):
                evidence_check.check(self.root, "claims", pvc={"items": []})

    def case(self):
        case = self.root / "results/cases" / ("b" * 32)
        case.mkdir(parents=True)
        return case

    def test_original_failed_or_untyped_verdict_cannot_authorize_cleanup(self):
        import json

        case = self.case()
        for value in (False, "true", 1, None):
            (case / "status.json").write_text(
                json.dumps({"common_projection_passed": value})
            )
            with self.subTest(value=value), self.assertRaisesRegex(
                RuntimeError, "Failed/incomplete"
            ):
                evidence_check.check(self.root, "original-verdict", case=str(case))
        (case / "status.json").write_text(
            '{"common_projection_passed":false,"common_projection_passed":true}'
        )
        with self.assertRaisesRegex(RuntimeError, "duplicate field"):
            evidence_check.check(self.root, "original-verdict", case=str(case))
        (case / "status.json").write_text('{"common_projection_passed":true}')
        self.assertIsNone(
            evidence_check.check(self.root, "original-verdict", case=str(case))
        )

    def test_live_missing_and_partial_journal_and_linked_source(self):
        import json

        case = self.case()
        self.assertFalse(evidence_check.check(self.root, "live-ready", case=str(case)))
        path = case / "data/reader/reads.jsonl"
        path.parent.mkdir(parents=True)
        rows = "\n".join(
            json.dumps(
                {"signal": s, "kind": "recent", "result": "visible", "run": case.name}
            )
            for s in ("metrics", "logs", "traces")
        )
        path.write_text(rows)
        self.assertFalse(evidence_check.check(self.root, "live-ready", case=str(case)))
        path.write_text(rows.replace(case.name, "previous-run") + "\n")
        with self.assertRaisesRegex(RuntimeError, "belongs to another case"):
            evidence_check.check(self.root, "live-ready", case=str(case))
        path.write_text(rows + '\n{"partial":')
        self.assertTrue(evidence_check.check(self.root, "live-ready", case=str(case)))
        path.rename(path.with_suffix(".real"))
        path.symlink_to(path.with_suffix(".real"))
        with self.assertRaisesRegex(RuntimeError, "Linked"):
            evidence_check.check(self.root, "live-ready", case=str(case))

    def test_publication_malformed_and_truncated_capture_cannot_pass(self):
        import json

        case = self.case()
        fixture = case / "fixture.json"
        fixture.write_text(
            json.dumps(
                {
                    "run": case.name,
                    "requests": 100,
                    "logs_per_request": 2,
                    "metric_points": 3,
                }
            )
        )
        rows = [
            {
                "signal": s,
                "completed": True,
                "emitted_items": count,
                "planned_items": count,
                "unacknowledged_requests": 0,
            }
            for s, count in (("metrics", 300), ("logs", 200), ("traces", 100))
        ]
        path = case / "publisher.log"
        complete = "\n".join(map(json.dumps, rows))
        path.write_text(complete)
        self.assertIsNone(
            evidence_check.check(
                self.root, "publication", case=str(case), kind="control"
            )
        )
        for raw in (
            '{"truncated":',
            json.dumps(rows[0]),
            complete.replace('"completed": true', '"completed": false, "completed": true'),
            complete.replace(": 300", ": 0"),
            complete.replace(": 300", ": 299"),
        ):
            path.write_text(raw)
            with self.assertRaises(RuntimeError):
                evidence_check.check(
                    self.root, "publication", case=str(case), kind="control"
                )
        fixture.write_text(fixture.read_text().replace(case.name, "previous-run"))
        path.write_text(complete)
        with self.assertRaisesRegex(RuntimeError, "Invalid publication fixture"):
            evidence_check.check(
                self.root, "publication", case=str(case), kind="control"
            )
