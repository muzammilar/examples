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
