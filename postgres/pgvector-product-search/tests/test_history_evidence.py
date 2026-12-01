"""Native journal/progress controls using private regular files only."""

import ast
import contextlib
import io
import json
import os
from pathlib import Path
import subprocess
import tempfile
from types import SimpleNamespace
import unittest
from unittest.mock import patch

import control
import history_evidence as native


class HistoryTests(unittest.TestCase):
    def setUp(self):
        temporary = self.enterContext(tempfile.TemporaryDirectory())
        self.root = Path(temporary).resolve()
        self.case = self.root / "results/cases/one"
        self.case.mkdir(parents=True)
        self.checker = native.HistoryEvidence(self.root)

    def write(self, role, rows):
        (self.case / (role + ".jsonl")).write_text(
            "".join(json.dumps(row) + "\n" for row in rows)
        )

    def check(self, mode, **request):
        return self.checker.check(mode, case=str(self.case), **request)

    def events(self, stage):
        return [
            dict(stage=stage, time=12.0 + i, seconds=1.0, rows=[{"id": i}])
            for i in range(3)
        ]

    def test_progress_counts_acks_and_both_reader_kinds_started_after_barrier(self):
        self.write("writer", self.events("ack"))
        self.write("reader", self.events("get") + self.events("search"))
        self.assertTrue(self.check("progress", since=11.0, successes=3))
        self.assertFalse(self.check("progress", since=11.000001, successes=3))
        self.write("writer", self.events("attempt"))
        self.assertFalse(self.check("progress", since=0.0, successes=3))
        self.write("writer", [row | {"rows": []} for row in self.events("ack")])
        self.assertFalse(self.check("progress", since=0.0, successes=3))
        self.assertTrue(self.check("reader-progress", since=11.0))
        with self.assertRaisesRegex(RuntimeError, "positive"):
            self.check("progress", since=0.0, successes=0)

    def test_wrong_read_anywhere_refuses_even_outside_progress_window(self):
        self.write("writer", self.events("ack"))
        self.write(
            "reader",
            [{"stage": "wrong", "time": 0}]
            + self.events("get")
            + self.events("search"),
        )
        with self.assertRaisesRegex(RuntimeError, "wrong data"):
            self.check("progress", since=11.0, successes=3)

    def test_negative_durations_cannot_manufacture_post_barrier_progress(self):
        self.write("writer", [row | {"seconds": -10.0} for row in self.events("ack")])
        self.write("reader", self.events("get") + self.events("search"))
        with self.assertRaisesRegex(RuntimeError, "Negative"):
            self.check("progress", since=20.0, successes=3)

    def test_windows_keep_half_open_boundary_row_counts_and_integer_zero_latency(self):
        rows = [dict(stage="ack", time=t, seconds=0, rows=[{}]) for t in (1, 2, 3)]
        result = self.checker.check("window", events=rows, start=1, end=3)["ack"]
        self.assertEqual(
            (result["requests"], result["rows"], result["latency_samples"]), (2, 2, 2)
        )
        self.assertEqual(result["requests_per_second"], 1.0)
        self.assertIs(type(result["p50_ms"]), int)
        self.assertEqual(self.checker.check("window", events=rows, start=3, end=3), {})

    def test_intervals_and_invocation_subtraction_must_stay_finite(self):
        largest = float.fromhex("0x1.fffffffffffffp+1023")
        for start, end in ((2, 1), (-largest, largest)):
            with self.subTest(start=start), self.assertRaisesRegex(
                RuntimeError, "finite nonnegative"
            ):
                self.checker.check("window", events=[], start=start, end=end)
        self.write("writer", [])
        self.write("reader", [])
        with self.assertRaisesRegex(RuntimeError, "finite nonnegative"):
            self.check("summary", markers={"first": 2, "last": 1}, ended=3)
        self.write(
            "writer", [dict(stage="ack", time=-largest, seconds=largest, rows=[{}])]
        )
        for mode in ("progress", "summary"):
            with self.subTest(mode=mode), self.assertRaisesRegex(
                RuntimeError, "Nonfinite history interval"
            ):
                self.check(mode, since=0, successes=1, markers={"fenced": 0}, ended=1)
        self.write("reader", [dict(stage="get", time=-largest, seconds=largest)])
        with self.assertRaisesRegex(RuntimeError, "Nonfinite history interval"):
            self.check("reader-progress", since=0)

    def test_first_success_keeps_journal_order_and_gaps_use_sorted_times(self):
        self.write(
            "writer",
            [dict(stage="ack", time=t, seconds=0, rows=[{}]) for t in (9, 5, 7)],
        )
        self.write("reader", [])
        result = self.check("summary", markers={"before": 0, "fenced": 5}, ended=10)
        ack = result["observed_completion_gaps"]["ack"]
        self.assertEqual(
            ack,
            dict(
                successful_requests=3,
                longest_gap_seconds=2,
                first_success_after_fencing_seconds=4,
            ),
        )
        self.assertIs(type(ack["longest_gap_seconds"]), int)
        self.assertIs(type(result["windows"]["fenced"]["seconds"]), int)

    def test_complete_records_only_and_python_universal_newlines(self):
        path = self.case / "writer.jsonl"
        for newline in ("\n", "\r", "\r\n"):
            path.write_bytes(
                (
                    json.dumps({"stage": "ack", "id": 2**60 + 17})
                    + newline
                    + '{"stage":'
                ).encode()
            )
            self.assertEqual(
                self.checker.check("records", path=str(path)),
                [{"stage": "ack", "id": 2**60 + 17}],
            )
        path.write_text('{"stage":\n')
        with self.assertRaises(RuntimeError):
            self.checker.check("records", path=str(path))

    def test_duplicate_nonfinite_or_overflowing_metadata_refuses(self):
        path = self.case / "writer.jsonl"
        for raw in (
            '{"stage":"ack","stage":"attempt"}\n',
            '{"time":1e400}\n',
            '{"id":18446744073709551616}\n',
        ):
            path.write_text(raw)
            with self.subTest(raw=raw), self.assertRaises(RuntimeError):
                self.checker.check("records", path=str(path))

    def test_invalid_utf8_tail_is_not_a_valid_incomplete_record(self):
        path = self.case / "writer.jsonl"
        for tail in (b"\xff", b"\xc3", b"\xc3\n"):
            path.write_bytes(b'{"stage":"ack"}\n' + tail)
            with self.subTest(tail=tail), self.assertRaises(RuntimeError):
                self.checker.check("records", path=str(path))

    def test_linked_escaping_fifo_and_nonnormal_paths_refuse_without_reading(self):
        outside = self.root / "foreign"
        outside.write_text("{}\n")
        link = self.case / "reader.jsonl"
        link.symlink_to(outside)
        with self.assertRaisesRegex(RuntimeError, "Linked"):
            self.checker.check("records", path=str(link))
        link.unlink()
        os.mkfifo(link)
        with self.assertRaisesRegex(RuntimeError, "regular"):
            self.checker.check("records", path=str(link))
        for path in (outside, self.case / "../one/writer.jsonl"):
            with self.assertRaises(RuntimeError):
                self.checker.check("records", path=str(path))

    def test_dead_actor_gate_precedes_native_progress(self):
        with patch.object(native, "check") as invoke:
            with self.assertRaisesRegex(RuntimeError, "exited"):
                control.prove_progress(
                    self.case, 0, {"writer": SimpleNamespace(poll=lambda: 1)}
                )
            invoke.assert_not_called()

    def test_summary_failure_preserves_report_and_original_exception(self):
        # Exercise the actual final publication block without starting actors.
        tree = ast.parse(Path(control.__file__).read_text())
        experiment = next(
            n
            for n in tree.body
            if isinstance(n, ast.FunctionDef) and n.name == "experiment"
        )
        final = next(
            n.finalbody
            for n in experiment.body
            if isinstance(n, ast.Try) and n.finalbody
        )
        begin = next(
            i
            for i, n in enumerate(final)
            if isinstance(n, ast.Assign)
            and isinstance(n.targets[0], ast.Name)
            and n.targets[0].id == "ended"
        )
        code = compile(
            ast.fix_missing_locations(ast.Module(body=final[begin:], type_ignores=[])),
            "actual-history-finalization",
            "exec",
        )
        for original in (None, RuntimeError("original fault")):
            for save_fails in (False, True):
                report = {"passed": True, "case": "private"}
                observed = []

                def save(path, value):
                    observed.append(dict(value))
                    if save_fails:
                        raise OSError("evidence disk unavailable")

                scope = dict(
                    vars(control), case=self.case, markers={}, report=report, save=save
                )
                history_error = RuntimeError("broken journal")
                with patch.object(
                    native, "check", side_effect=history_error
                ), contextlib.redirect_stdout(io.StringIO()):
                    try:
                        try:
                            if original is not None:
                                raise original
                        finally:
                            exec(code, scope)
                    except RuntimeError as error:
                        self.assertIs(
                            error, original if original is not None else history_error
                        )
                    else:
                        self.fail("history failure was suppressed")
                self.assertFalse(observed[0]["passed"])
                self.assertEqual(
                    observed[0]["history_evidence_error"], "broken journal"
                )
                self.assertEqual(observed[0]["windows"], {})

    def test_source_mismatch_and_native_noncanonical_root_have_no_success(self):
        with patch.object(native, "identity", return_value=("stale", "binary")):
            with self.assertRaisesRegex(RuntimeError, "Stale"):
                native.HistoryEvidence(self.root)
        result = subprocess.run(
            [native.BINARY, "records", str(self.root / "results/..")],
            input="{}",
            text=True,
            capture_output=True,
            env={},
            timeout=5,
        )
        self.assertEqual(result.returncode, 2)
        self.assertEqual(result.stdout, "")


if __name__ == "__main__":
    unittest.main()
