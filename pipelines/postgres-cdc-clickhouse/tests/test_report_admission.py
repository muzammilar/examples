"""Offline CDC report admission and publication controls; no service transport."""

import copy
import json
import os
from pathlib import Path
import sys
import tempfile
import unittest
from unittest.mock import patch

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "scripts"))
import curate
from correctness_evidence import CorrectnessEvidence
from test_offset_evidence import ENDS, GROUPS, POSITIONS


@unittest.skipUnless(
    os.getenv("CDC_CHECK_REPORT_ADMISSION") == "1", "build CDC verifier"
)
class ReportAdmission(unittest.TestCase):
    def setUp(self):
        temporary = tempfile.TemporaryDirectory()
        self.addCleanup(temporary.cleanup)
        self.root = Path(temporary.name).resolve()
        self.case = self.root / "results/test-002"
        self.observed = self.root / "results/down-003"
        self.case.mkdir(parents=True)
        self.observed.mkdir()
        self.oracle = CorrectnessEvidence()
        self.fixture, self.run = "a" * 32, "b" * 32
        self.save(
            self.case / "status.json",
            {"passed": True, "fixture": self.fixture, "run": self.run},
        )
        failed = self.root / "results/test-001"
        failed.mkdir()
        self.save(
            failed / "status.json",
            {"passed": False, "error": "setup failed before fixture"},
        )
        reconciled = {
            "replicas": [
                {"event": "verified", "host": host, "rows": 42, "body_sha256": "c" * 64}
                for host in ("ch1", "ch2", "ch3")
            ],
            "wrong_or_missing": 0,
        }
        self.target = {
            host: {
                "durability": [{"name": "insert_quorum", "value": "2"}],
                "table_durability": [
                    {
                        "name": name,
                        "fsync_after_insert": "1",
                        "fsync_part_directory": "1",
                    }
                    for name in ("cdc_history", "customers_state", "orders_state")
                ],
            }
            for host in ("ch1", "ch2", "ch3")
        }
        self.save(
            self.observed / "source-settings.json",
            {
                name: "on"
                for name in ("synchronous_commit", "fsync", "full_page_writes")
            },
        )
        self.save(self.observed / "clickhouse-settings.json", self.target)
        for directory in (self.case, self.observed):
            self.save(directory / "reconciled.json", reconciled)
            self.save(directory / "input-fence.json", {"positions": POSITIONS})
            for name, text in ENDS.items():
                (directory / (name + "-ends.txt")).write_text(text)
            for name, text in GROUPS.items():
                (directory / (name + ".txt")).write_text(text)
        for name in ("native-cgroup", "compression", "disk-space", "replicas"):
            self.save(self.observed / (name + ".json"), {"saved": name})
        for name in (
            "snapshot-overlap-start",
            "snapshot-live-progress",
            "held",
            "recovery-timing",
            "snapshot-counts-after",
            "source-offsets-before",
            "source-offsets-after",
        ):
            self.save(self.case / (name + ".json"), {"saved": name})
        self.save(
            self.root / "results" / ("down-" + self.fixture + ".json"),
            {"verified": True, "evidence": "results/down-003"},
        )
        infrastructure = self.root / "results/docker-down-004"
        infrastructure.mkdir()
        self.save(
            infrastructure / "status.json", {"fixture": self.fixture, "passed": True}
        )
        self.header = {
            "type": "environment",
            "fixture": self.fixture,
            "command": ["make", "snapshot-recovery"],
        }
        self.stream = self.root / "results/resources-005.jsonl"
        self.stream.write_text(json.dumps(self.header) + "\n")
        (self.case / "writer.jsonl").write_text(
            "diagnostic prefix\n"
            + "\n".join(
                json.dumps(
                    {
                        "event": "ack",
                        "phase": "raw-unknown-phase",
                        "duration_ms": value,
                    }
                )
                for value in (0.1, 0.2)
            )
            + "\n"
        )
        (self.case / "reader.jsonl").write_text(
            json.dumps(
                {
                    "event": "read",
                    "phase": "recovering",
                    "result": "ok",
                    "duration_ms": 2.5,
                }
            )
        )

    @staticmethod
    def save(path, value):
        path.write_text(json.dumps(value))

    def admit(self):
        return self.oracle.check("report-admission", root=str(self.root))

    def test_actual_controller_keeps_python_arithmetic_raw_phases_and_failed_setup(
        self,
    ):
        resources = {"environment": self.header, "diagnostic": {"cpu_seconds": 1.25}}
        actual_output = curate.subprocess.check_output

        def resource_output(arguments, **options):
            if len(arguments) > 1 and str(arguments[1]).endswith(
                "/scripts/resource_report.py"
            ):
                return json.dumps(resources)
            return actual_output(arguments, **options)

        with patch.object(curate, "ROOT", self.root), patch.object(
            curate.subprocess, "check_output", side_effect=resource_output
        ):
            report = curate.collect_report()
        self.assertEqual(report["resources"], resources)
        self.assertEqual(
            report["operation_timings"]["writer"]["raw-unknown-phase"],
            {
                "timing": curate.timings([0.1, 0.2]),
                "results": {"ack": 2},
            },
        )
        self.assertEqual(
            report["failed_cases"][0]["error"], "setup failed before fixture"
        )

    def test_empty_missing_repeated_or_wrong_host_table_settings_refuse(self):
        candidates = [{}, {k: v for k, v in self.target.items() if k != "ch3"}]
        duplicate = copy.deepcopy(self.target)
        duplicate["ch1"]["table_durability"] = [
            duplicate["ch1"]["table_durability"][0]
        ] * 3
        candidates.append(duplicate)
        missing = copy.deepcopy(self.target)
        missing["ch1"]["table_durability"][0]["name"] = "unrelated"
        candidates.append(missing)
        duplicate = copy.deepcopy(self.target)
        duplicate["ch1"]["durability"] *= 2
        candidates.append(duplicate)
        for candidate in candidates:
            with self.subTest(settings=candidate):
                self.save(self.observed / "clickhouse-settings.json", candidate)
                with self.assertRaises(ValueError):
                    self.admit()
        text = json.dumps(self.target).replace('"ch2":', '"ch1":')
        (self.observed / "clickhouse-settings.json").write_text(text)
        with self.assertRaisesRegex(ValueError, "Duplicate report evidence key"):
            self.admit()

    def test_json_bom_is_not_accepted_as_a_different_decoder_contract(self):
        target = self.observed / "clickhouse-settings.json"
        target.write_bytes(b"\xef\xbb\xbf" + target.read_bytes())
        with self.assertRaisesRegex(ValueError, "BOM"):
            self.admit()

    def test_all_native_replicas_and_saved_group_cut_must_agree(self):
        reconciled = json.loads((self.observed / "reconciled.json").read_text())
        reconciled["replicas"][2]["host"] = "ch2"
        self.save(self.observed / "reconciled.json", reconciled)
        with self.assertRaises(ValueError):
            self.admit()
        reconciled["replicas"][2]["host"] = "ch3"
        self.save(self.observed / "reconciled.json", reconciled)
        self.save(self.case / "input-fence.json", {"positions": POSITIONS[:-1]})
        with self.assertRaisesRegex(ValueError, "offset fence differs"):
            self.admit()

    def test_artifact_or_selection_change_after_admission_refuses_final_binding(self):
        admitted = self.admit()
        (self.case / "writer.jsonl").write_text("changed evidence\n")
        with self.assertRaisesRegex(ValueError, "changed after admission"):
            self.oracle.check(
                "report-bindings",
                root=str(self.root),
                bindings=admitted["bindings"],
                roster=admitted["roster"],
            )
        newer = self.root / "results/test-999"
        newer.mkdir()
        self.save(newer / "status.json", {"passed": False})
        with self.assertRaisesRegex(ValueError, "selection changed"):
            self.oracle.check(
                "report-bindings",
                root=str(self.root),
                bindings=admitted["bindings"],
                roster=admitted["roster"],
            )

    def test_newly_completed_observation_cannot_change_the_selected_bundle(self):
        pending = self.root / "results/verify-999"
        pending.mkdir()
        self.save(pending / "native-cgroup.json", {})
        admitted = self.admit()
        (pending / "reconciled.json").write_bytes(
            (self.observed / "reconciled.json").read_bytes()
        )
        with self.assertRaisesRegex(ValueError, "selection changed"):
            self.oracle.check(
                "report-bindings",
                root=str(self.root),
                bindings=admitted["bindings"],
                roster=admitted["roster"],
            )

    def test_status_duration_and_linked_or_noncanonical_paths_refuse(self):
        status_path = self.case / "status.json"
        original = status_path.read_bytes()
        self.save(status_path, {"passed": 1, "fixture": self.fixture, "run": self.run})
        with self.assertRaisesRegex(ValueError, "case status"):
            self.admit()
        status_path.write_bytes(original)
        (self.case / "writer.jsonl").write_text(
            json.dumps({"event": "ack", "phase": "fault", "duration_ms": -1}) + "\n"
        )
        with self.assertRaisesRegex(ValueError, "operation duration"):
            self.admit()
        with self.assertRaisesRegex(ValueError, "canonical"):
            self.oracle.check("report-admission", root=str(self.root) + "/link/..")
        link = self.root / "results/resources-999.jsonl"
        link.symlink_to(self.stream)
        with self.assertRaisesRegex(ValueError, "Linked report evidence"):
            self.admit()


class ReportPublication(unittest.TestCase):
    def test_clean_output_is_atomic_and_tracked_report_stays_untouched(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory).resolve()
            (root / "reports").mkdir()
            historical = root / "reports/QUALIFICATION.json"
            historical.write_bytes(b"historical")
            with patch.object(curate, "ROOT", root):
                output = curate.publish({"saved": [1, 2, 3]})
                self.assertEqual(output, root / ".build/qualification.json")
                self.assertEqual(json.loads(output.read_text()), {"saved": [1, 2, 3]})
                self.assertEqual(historical.read_bytes(), b"historical")
                self.assertEqual(list((root / ".build").iterdir()), [output])

    def test_linked_output_ancestry_or_destination_is_refused(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory).resolve()
            outside = root / "outside"
            outside.mkdir()
            (root / ".build").symlink_to(outside, target_is_directory=True)
            with patch.object(curate, "ROOT", root), self.assertRaisesRegex(
                RuntimeError, "ancestry"
            ):
                curate.publish({})
            (root / ".build").unlink()
            (root / ".build").mkdir()
            target = outside / "report.json"
            target.write_bytes(b"preserve")
            (root / ".build/qualification.json").symlink_to(target)
            with patch.object(curate, "ROOT", root), self.assertRaisesRegex(
                RuntimeError, "regular report output"
            ):
                curate.publish({})
            self.assertEqual(target.read_bytes(), b"preserve")

    def test_failed_replace_preserves_old_report_and_original_error(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory).resolve()
            (root / ".build").mkdir()
            output = root / ".build/qualification.json"
            output.write_bytes(b"older generated report")
            with patch.object(curate, "ROOT", root), patch.object(
                curate.os, "replace", side_effect=OSError("replace failure")
            ):
                with self.assertRaisesRegex(OSError, "replace failure"):
                    curate.publish({"new": True})
            self.assertEqual(output.read_bytes(), b"older generated report")
            self.assertEqual(list((root / ".build").iterdir()), [output])


if __name__ == "__main__":
    unittest.main()
