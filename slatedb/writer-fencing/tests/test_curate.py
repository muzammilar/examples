"""Independent counter invocations must survive offline report generation."""

import contextlib
import importlib.util
import io
import json
from pathlib import Path
import tempfile
import unittest
from unittest.mock import patch

SPEC = importlib.util.spec_from_file_location(
    "slatedb_compose_curate", Path(__file__).resolve().parents[1] / "scripts/curate.py"
)
curate = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(curate)


class CounterInvocations(unittest.TestCase):
    def test_legacy_and_repeated_verification_captures_remain_distinct(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            case = root / "results/retired/1/cases/run-1"
            case.mkdir(parents=True)
            (root / "results/builds").mkdir()
            (root / "reports").mkdir()
            (root / ".build").mkdir()
            (case / "fixture.json").write_text('{"run":"run-1"}\n')
            for name, cpu in (
                ("cgroup-verify.json", 1),
                ("cgroup-verify-100.json", 2),
                ("cgroup-verify-200.json", 3),
            ):
                (case / name).write_text(
                    json.dumps({"cpu.stat": f"usage_usec {cpu}\n"})
                )
            for name in ("backend-version.log", "environment-storage.log"):
                (root / "results/builds" / name).write_text("fixture\n")
            (root / "results/effective-filer-rules.log").write_text("{}\n")
            (root / ".build/image-source.sha256").write_text("fixture\n")
            with patch.object(curate, "ROOT", root), contextlib.redirect_stdout(
                io.StringIO()
            ):
                curate.main()
            report = json.loads((root / "reports/QUALIFICATION.json").read_text())
            captures = report["cases"][0]["final_cgroup_counters"]
            self.assertEqual(
                set(captures),
                {"cgroup-verify", "cgroup-verify-100", "cgroup-verify-200"},
            )
            self.assertEqual(
                [captures[name]["cpu.stat"] for name in sorted(captures)],
                ["usage_usec 1\n", "usage_usec 2\n", "usage_usec 3\n"],
            )


class SourceProvenance(unittest.TestCase):
    def setUp(self):
        temporary = tempfile.TemporaryDirectory()
        self.addCleanup(temporary.cleanup)
        self.root = Path(temporary.name)
        for name in ("results/builds", "reports", ".build"):
            (self.root / name).mkdir(parents=True)
        for name in ("backend-version.log", "environment-storage.log"):
            (self.root / "results/builds" / name).write_text("fixture\n")
        (self.root / "results/effective-filer-rules.log").write_text("{}\n")

    def manifest(self, character):
        return character * 64 + "  src/main.rs\n"

    def case(self, path):
        directory = self.root / "results" / path
        directory.mkdir(parents=True)
        (directory / "fixture.json").write_text(json.dumps({"run": directory.name}))
        return directory

    def report(self):
        with patch.object(curate, "ROOT", self.root), contextlib.redirect_stdout(
            io.StringIO()
        ):
            curate.main()
        return json.loads((self.root / "reports/QUALIFICATION.json").read_text())

    def test_missing_historical_and_case_provenance_stays_unavailable(self):
        self.case("retired/1/cases/run-old")
        (self.root / ".build/image-source.sha256").write_text(self.manifest("b"))
        report = self.report()
        self.assertFalse(report["historical_source_artifact"]["available"])
        self.assertFalse(report["cases"][0]["source_provenance"]["available"])
        self.assertTrue(report["latest_build_check_source"]["available"])
        self.assertNotIn("image_source_sha256", report)

    def test_historical_aggregate_never_creates_per_case_binding(self):
        self.case("retired/1/cases/run-old")
        (self.root / "reports/HISTORICAL_SOURCE.sha256").write_text(self.manifest("a"))
        (self.root / ".build/image-source.sha256").write_text(self.manifest("b"))
        report = self.report()
        self.assertEqual(
            report["historical_source_artifact"]["manifest"], self.manifest("a")
        )
        self.assertEqual(
            report["latest_build_check_source"]["manifest"], self.manifest("b")
        )
        self.assertFalse(report["cases"][0]["source_provenance"]["available"])

    def test_per_case_native_captures_survive_archive_and_later_rebuild(self):
        for path, character, image in (
            ("cases/run-active", "a", "image-active"),
            ("retired/1/cases/run-retired", "c", "image-retired"),
        ):
            case = self.case(path)
            (case / "image-source.sha256").write_text(self.manifest(character))
            (case / "source-image.json").write_text(
                json.dumps({"container_id": case.name + "-source", "image_id": image})
            )
        (self.root / ".build/image-source.sha256").write_text(self.manifest("b"))
        report = self.report()
        cases = {row["run"]: row["source_provenance"] for row in report["cases"]}
        self.assertEqual(cases["run-active"]["manifest"], self.manifest("a"))
        self.assertEqual(cases["run-retired"]["manifest"], self.manifest("c"))
        self.assertEqual(
            cases["run-active"]["source_container"]["image_id"], "image-active"
        )
        self.assertEqual(
            cases["run-retired"]["source_container"]["image_id"], "image-retired"
        )

    def test_partial_capture_never_falls_back_to_a_build_or_historical_artifact(self):
        case = self.case("cases/run-interrupted")
        (case / "image-source.sha256").write_text(self.manifest("a").rstrip("\n"))
        (self.root / "reports/HISTORICAL_SOURCE.sha256").write_text(self.manifest("a"))
        report = self.report()
        self.assertFalse(report["cases"][0]["source_provenance"]["available"])
        self.assertFalse(report["latest_build_check_source"]["available"])
