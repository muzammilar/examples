"""Synthetic complete-cell controls for the real offline report executable."""

from copy import deepcopy
import hashlib
import json
from pathlib import Path
import subprocess
import tempfile
import unittest

from test_teardown import witness_gate, write

RUN = "a" * 32


class ComparisonAdmission(unittest.TestCase):
    def setUp(self):
        temporary = tempfile.TemporaryDirectory()
        self.addCleanup(temporary.cleanup)
        self.root = Path(temporary.name).resolve()
        self.case = self.root / "results/cases" / RUN
        self.fixture = {"run": RUN, "series": 1, "points": 10, "logs": 10}
        write(self.case / "case.json", {"kind": "measured-baseline", "run": RUN})
        write(self.case / "fixture.json", self.fixture)
        write(self.case / "status.json", {"passed": True})
        write(self.case / "source-manifest.json", {"main.go": "a" * 64})
        for backend in ("greptime", "victoria"):
            for signal in ("metrics", "logs"):
                actor = self.case / backend / signal
                config = dict(
                    fixture=self.fixture, backend=backend, signal=signal,
                    started_at="2026-11-21T00:00:00Z",
                    benchmark_warmup_s=0, benchmark_measurement_s=1,
                )
                write(actor / "configuration.json", config)
                intent = dict(event="intent", signal=signal, first=0,
                              last_exclusive=10, body_sha256="a" * 64)
                response = intent | dict(
                    event="response", outcome="accepted", http_ms=1,
                    encoding_ms=0.1, raw_bytes=100, wire_bytes=50,
                    started_at="2026-11-21T00:00:00.1Z",
                    ended_at="2026-11-21T00:00:00.2Z",
                )
                history = "\n".join(map(json.dumps, [intent, response])) + "\n"
                (actor / "requests.jsonl").write_text(history)
                write(actor / "actor.log", dict(
                    event="live-completed", requests=1,
                    accepted_requests=1, unacknowledged_requests=0,
                ))
                write(actor / "reconciliation-before.json", dict(
                    fixture=self.fixture, backend=backend, signal=signal,
                    mode="verify-history", protocol="otlp", complete=True,
                    history_sha256=hashlib.sha256(history.encode()).hexdigest(),
                    result=dict(
                        acknowledged_records=10, acknowledged_present=10,
                        missing_acknowledged_ids=[], unexpected_ids=[],
                        ambiguous_records=0, ambiguous_present=0,
                        ambiguous_absent_at_cut=0,
                    ),
                ))

    def report(self):
        return subprocess.run(
            [witness_gate.BINARY, "comparison"], cwd=self.root,
            text=True, capture_output=True, timeout=10,
        )

    def test_complete_pass_and_failed_incomplete_cell_are_distinct(self):
        result = self.report()
        self.assertEqual(result.returncode, 0, result.stderr)
        (self.case / "greptime/metrics/requests.jsonl").unlink()
        self.assertNotEqual(self.report().returncode, 0)
        write(self.case / "status.json", {"passed": False, "reason": "interrupted"})
        result = self.report()
        self.assertEqual(result.returncode, 0, result.stderr)
        published = json.loads((self.root / "results/reports/COMPARISON.json").read_text())
        self.assertFalse(published["measured_cells"][0]["status"]["passed"])

    def test_bad_completion_readback_and_negative_latency_preserve_report(self):
        published = self.root / "results/reports/COMPARISON.json"
        write(published, {"preserve": "previous report"})
        original = published.read_bytes()
        actor = self.case / "greptime/metrics"
        paths = ["actor.log", "reconciliation-before.json", "requests.jsonl"]
        saved = {name: (actor / name).read_bytes() for name in paths}
        mutations = [
            ("actor.log", dict(event="live-completed", requests=2,
                               accepted_requests=2, unacknowledged_requests=0)),
            ("reconciliation-before.json", {"complete": False}),
        ]
        for name, value in mutations:
            with self.subTest(name=name):
                write(actor / name, value)
                self.assertNotEqual(self.report().returncode, 0)
                self.assertEqual(published.read_bytes(), original)
                (actor / name).write_bytes(saved[name])
        rows = [json.loads(row) for row in saved["requests.jsonl"].splitlines()]
        rows[1]["http_ms"] = -1
        (actor / "requests.jsonl").write_text("\n".join(map(json.dumps, rows)) + "\n")
        self.assertNotEqual(self.report().returncode, 0)
        self.assertEqual(published.read_bytes(), original)

    def test_passed_query_suite_requires_every_declared_correct_trial(self):
        query = self.root / "results/queries" / ("b" * 32)
        write(query / "status.json", dict(passed=True, trials=3, first_plus_warm_queries=31))
        for trial in range(3):
            for backend in ("greptime", "victoria"):
                for name in ("metric-count", "metric-sum", "log-count"):
                    write(query / str(trial) / backend / name / "queries.json", dict(
                        backend=backend, query=name,
                        samples=[dict(correct=True, request_decode_ms=1)] * 31,
                    ))
        self.assertEqual(self.report().returncode, 0)
        path = query / "2/victoria/log-count/queries.json"
        saved = json.loads(path.read_text())
        negative = deepcopy(saved)
        negative["samples"][0]["request_decode_ms"] = -5
        write(path, negative)
        self.assertNotEqual(self.report().returncode, 0)
        path.unlink()
        self.assertNotEqual(self.report().returncode, 0)
        wrong = deepcopy(saved)
        wrong["samples"][0]["correct"] = False
        write(path, wrong)
        self.assertNotEqual(self.report().returncode, 0)
        write(query / "status.json", dict(passed=False, reason="wrong answer"))
        self.assertEqual(self.report().returncode, 0)

    def test_passed_matrix_cannot_hide_a_missing_whole_trial(self):
        matrix = self.root / "results/benchmarks" / ("c" * 32)
        write(matrix / "matrix.json", {"trials": 1})
        write(matrix / "status.json", {"passed": True})
        metadata = json.loads((self.case / "case.json").read_text())
        metadata.update(matrix=str(matrix.relative_to(self.root)), trial=0)
        write(self.case / "case.json", metadata)
        self.assertEqual(self.report().returncode, 0)
        (self.case / "case.json").unlink()
        self.assertNotEqual(self.report().returncode, 0)

    def test_passed_batch_requires_exact_readback_for_each_actor(self):
        write(self.case / "case.json", {"kind": "batch-screen", "run": RUN})
        for backend in ("greptime", "victoria"):
            for signal in ("metrics", "logs"):
                actor = self.case / backend / signal
                write(actor / "push.log", {"event": "admission-complete"})
                write(actor / "verify-0.log", dict(
                    event="exact-readback", backend=backend, signal=signal,
                    expected_records=10, missing=0, wrong=0, duplicates=0,
                ))
        self.assertEqual(self.report().returncode, 0)
        (self.case / "victoria/logs/verify-0.log").unlink()
        self.assertNotEqual(self.report().returncode, 0)
