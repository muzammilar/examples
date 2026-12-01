"""Pure report admission/publication controls; no daemon or SQL transport."""
import json
import hashlib
from pathlib import Path
import tempfile
import subprocess
import unittest
from unittest.mock import patch

import project_report as native


class ProjectReportTests(unittest.TestCase):
    def setUp(self):
        temporary = self.enterContext(tempfile.TemporaryDirectory())
        self.root = Path(temporary).resolve()
        (self.root / "results").mkdir()
        for project in ("clickhouse-control", "historical-replay"):
            (self.root / "projects" / project / "results").mkdir(parents=True)
        self.checker = native.ReportEvidence(self.root)
        self.project = self.root / "projects/clickhouse-control"
        self.case = self.project / "results/case-one"
        self.case.mkdir()
        self.write(self.case / "status.json", {"passed": False})

    def write(self, path, value):
        path.write_text(json.dumps(value))

    def collect(self, mode="clickhouse-control"):
        return self.checker.check(mode)

    def test_failed_case_and_malformed_diagnostic_lines_are_retained(self):
        (self.case / "writer.log").write_text(
            'not JSON\n[]\n{"event":"ack","duration_ms":1}\n'
            '{"event":"ambiguous","duration_ms":2}'
        )
        answer = self.collect()
        phase = answer["value"]["phases"][0]
        self.assertIs(phase["passed"], False)
        self.assertEqual(native.finish_timings(phase["witness_ack_latency"])["p50_ms"], 1)
        self.assertIs(type(native.finish_timings({"_orders_timing_values": [1], "historical": False})["p50_ms"]), int)
        self.assertEqual(len(phase["witness_ambiguous"]), 1)

    def test_group_identity_warmup_and_live_queries_stay_separate(self):
        events = [
            {"event": "source", "manifest": "exact source"},
            {"event": "configuration", "backend": "doris"},
            *[{"event": "query", "query": "point", "cache": "warm", "trial": 1, "duration_ms": n} for n in (1, 3)],
            {"event": "query", "query": "point", "cache": "warm", "trial": 1, "duration_ms": 1000, "warmup": True},
        ]
        (self.case / "query.log").write_text("\n".join(map(json.dumps, events)))
        (self.case / "live-query-checks.log").write_text('{"event":"query","duration_ms":99}\n{"event":"fatal","message":"original failure"}')
        phase = self.collect()["value"]["phases"][0]
        self.assertEqual(len(phase["query_trials"]), 1)
        trial = native.finish_timings(phase["query_trials"][0])
        self.assertEqual((trial["n"], trial["p50_ms"], trial["max_ms"]), (2, 2.0, 3))
        self.assertIs(type(trial["p50_ms"]), float)
        self.assertEqual(trial["reader_source_manifest_sha256"], hashlib.sha256(b"exact source").hexdigest())
        self.assertEqual(phase["live_query_results"]["successful_verified"], 1)
        self.assertEqual(len(phase["live_query_results"]["errors"]), 1)

    def test_parent_lifecycle_requires_actual_project_fixture(self):
        self.write(self.case / "fixture.json", {"id": "owned"})
        for identity in ("owned", "foreign"):
            folder = self.root / "results" / ("docker-down-" + identity)
            folder.mkdir()
            self.write(folder / "fixture.json", {"id": identity})
            self.write(folder / "status.json", {"passed": False})
        rows = self.collect()["value"]["lifecycle"]
        self.assertEqual(len(rows), 1)
        self.assertEqual(rows[0]["path"], "results/docker-down-owned")
        self.assertIs(rows[0]["passed"], False)
        self.assertIsNone(rows[0]["cleanup"])

    def test_volume_reference_refuses_escape_and_symlink(self):
        outside = self.root / "outside"
        outside.mkdir()
        (outside / "volumes.jsonl").write_text('{}\n')
        reference = self.case / "volume-inventory-path.txt"
        reference.write_text(str(self.root / "results/../outside"))
        with self.assertRaisesRegex(RuntimeError, "reference leaves"):
            self.collect()
        (self.root / "results/linked").symlink_to(outside, target_is_directory=True)
        reference.write_text(str(self.root / "results/linked"))
        with self.assertRaisesRegex(RuntimeError, "Linked"):
            self.collect()

    def test_historical_prepared_receipts_and_failed_recovery_remain_visible(self):
        project = self.root / "projects/historical-replay"
        folder = project / "results/replay-one"
        folder.mkdir()
        self.write(folder / "status.json", {"passed": False})
        self.write(folder / "identity.json", {"fixture": {"id": "owned"}, "data": "results/historical/one"})
        data = self.root / "results/historical/one"
        data.mkdir(parents=True)
        self.write(data / "prepare-b.json", {"label": "second", "state": "PRECOMMITTED"})
        self.write(data / "prepare-a.json", {"label": "first", "state": "PRECOMMITTED"})
        (project / "results/replay-diagnostic.log").write_text("unchanged failure")
        (project / "results/recovery-original.log").write_text('{"event":"fatal","message":"preserve"}')
        report = self.collect("historical-replay")["value"]
        phase = report["phases"][0]
        self.assertIs(phase["passed"], False)
        self.assertEqual([r["label"] for r in phase["prepared_batches"]], ["first", "second"])
        self.assertEqual(report["independent_original_case_recovery"]["recovery-original.log"][0]["event"], "fatal")

    def test_changed_evidence_and_new_case_refuse_before_publication(self):
        for mutate in (
            lambda: self.write(self.case / "status.json", {"passed": True}),
            lambda: (self.project / "results/new-case").mkdir(),
        ):
            answer = self.collect()
            mutate()
            with self.assertRaisesRegex(RuntimeError, "changed"):
                native.publish(self.project, answer["value"], answer["inputs"], self.checker)
            self.assertFalse((self.project / ".build/qualification.json").exists())

    def test_atomic_publication_preserves_tracked_report_and_refuses_link(self):
        historical = self.project / "reports/QUALIFICATION.json"
        historical.parent.mkdir()
        historical.write_text("original failed evidence")
        answer = self.collect()
        destination = native.publish(self.project, answer["value"], answer["inputs"], self.checker)
        self.assertEqual(json.loads(destination.read_text())["phases"][0]["passed"], False)
        self.assertEqual(historical.read_text(), "original failed evidence")
        destination.unlink()
        destination.symlink_to(historical)
        with self.assertRaisesRegex(RuntimeError, "linked"):
            native.publish(self.project, answer["value"], answer["inputs"], self.checker)

    def test_native_noncanonical_root_and_stale_build_refuse(self):
        with patch.object(native, "identity", return_value=("stale", "binary")):
            with self.assertRaisesRegex(RuntimeError, "Stale"):
                native.ReportEvidence(self.root)
        result = subprocess.run([native.BINARY, "clickhouse-control", str(self.root / "results/..")], capture_output=True, env={})
        self.assertEqual(result.returncode, 2)
        self.assertEqual(result.stdout, b"")

    def test_duplicate_metadata_and_integer_rounding_refuse(self):
        for raw, message in (
            ('{"passed":true,"passed":false}', "Duplicate"),
            ('{"passed":false,"rows":18446744073709551616}', "64 bits"),
        ):
            (self.case / "status.json").write_text(raw)
            with self.subTest(raw=raw):
                with self.assertRaisesRegex(RuntimeError, message):
                    self.collect()

    def test_python_line_separators_and_partial_final_record_keep_old_policy(self):
        for separator in ("\r", "\r\n", "\v", "\f", "\x1c", "\x85", "\u2028", "\u2029"):
            records = [dict(event="ack", duration_ms=n) for n in (1, 2)]
            (self.case / "writer.log").write_text(separator.join(map(json.dumps, records)) + separator + '{"event":')
            with self.subTest(separator=repr(separator)):
                phase = self.collect()["value"]["phases"][0]
                self.assertEqual(native.finish_timings(phase["witness_ack_latency"])["n"], 2)

    def test_resource_dependency_change_refuses_publication(self):
        answer = self.collect()
        with patch.object(native, "resource_identity", return_value={}):
            with self.assertRaisesRegex(RuntimeError, "resource reducer changed"):
                native.publish(self.project, answer["value"], answer["inputs"], self.checker)
        self.assertFalse((self.project / ".build/qualification.json").exists())

    def test_record_cannot_replace_its_actual_log_identity(self):
        (self.case / "verify.log").write_text('{"event":"verified","log":"another-file.log"}')
        with self.assertRaisesRegex(RuntimeError, "overrides its actual"):
            self.collect()


if __name__ == "__main__":
    unittest.main()
