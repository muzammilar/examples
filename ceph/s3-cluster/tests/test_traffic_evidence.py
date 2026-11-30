"""Check the host traffic and failure receipt path without Docker."""

import json
from pathlib import Path
import subprocess
import tempfile
import unittest
from unittest.mock import Mock, patch

import control
import native_state


def owned_actor(name, identifier, *, running=True):
    return json.dumps(
        [
            {
                "Id": identifier,
                "Name": "/" + name,
                "Config": {
                    "Labels": {
                        "com.docker.compose.project": control.PROJECT,
                        "com.docker.compose.service": "tools",
                        "com.docker.compose.oneoff": "True",
                        "com.docker.compose.project.working_dir": str(control.ROOT),
                    }
                },
                "State": {
                    "Status": "running" if running else "exited",
                    "Running": running,
                    "Pid": 61 if running else 0,
                },
            }
        ]
    )


class TrafficEvidence(unittest.TestCase):
    def setUp(self):
        temporary = tempfile.TemporaryDirectory()
        self.addCleanup(temporary.cleanup)
        self.root = Path(temporary.name).resolve()
        self.case = self.root / "fault-guest-fixture"
        self.case.mkdir()
        self.enterContext(patch.object(control, "BASE", self.root))

    def journal(self, name, *values):
        (self.case / name).write_text("".join(json.dumps(row) + "\n" for row in values))

    def test_live_repair_prefix_seals_only_complete_records(self):
        values = []
        for index in range(5):
            key = f"written-{index}"
            values.extend(
                (
                    {"stage": "attempt", "object": {"key": key}},
                    {"stage": "ack", "key": key},
                )
            )
        self.journal("churn.jsonl", *values)
        journal = self.case / "churn.jsonl"
        complete = journal.read_bytes()
        partial = b'{"stage":"attempt"'
        with journal.open("ab") as stream:
            stream.write(partial)
        prefix = control.live_prefix(self.case, {})
        self.assertEqual((prefix / "churn.jsonl").read_bytes(), complete)
        self.assertEqual(
            json.loads((prefix / "prefix.json").read_bytes())["ack_objects"], 5
        )
        self.assertEqual(journal.read_bytes(), complete + partial)

    def test_history_and_report_match_the_active_output_shape(self):
        self.journal(
            "phases.jsonl",
            {"phase": "baseline", "time": 5},
            {"phase": "final", "time": 10},
        )
        body = {"key": "written"}
        self.journal(
            "churn.jsonl",
            {"stage": "attempt", "object": body},
            {"stage": "ack", "time": 6, "seconds": 0.010, "key": body["key"]},
        )
        self.journal(
            "reader.jsonl",
            {"stage": "get", "time": 8, "seconds": 0.005},
        )
        report = control.report(self.case)
        self.assertEqual(report["cumulative_ack_objects"], 1)
        self.assertEqual(report["phases"]["baseline"]["ack"]["p99_ms"], 10)
        self.assertEqual(report["phases"]["baseline"]["get"]["ops_per_second"], 0.2)
        expected = [{"object": body, "acked": True}]
        self.assertEqual(
            json.loads((self.root / "fault-history.json").read_bytes()), expected
        )
        self.assertEqual(control.history(), expected)

    def test_torn_writer_preserves_fault_error_and_terminal_receipt(self):
        raw = b'{"stage":"attempt","object":{"key":"unfinished"}}'
        journal = self.case / "churn.jsonl"
        journal.write_bytes(raw)
        old = self.root / "fault-history.json"
        old.write_bytes(b"prior evidence\n")
        failure = RuntimeError("primary fault")
        control.finish_fault(self.case, passed=False, errors=[], primary_error=failure)
        status = json.loads((self.case / "status.json").read_bytes())
        self.assertIs(status["passed"], False)
        self.assertIn("Incomplete durable journal", status["cleanup_errors"][0])
        self.assertIn("writer history reconciliation failed", failure.__notes__[0])
        self.assertEqual(old.read_bytes(), b"prior evidence\n")
        self.assertEqual(journal.read_bytes(), raw)

    def test_actor_stop_errors_preserve_the_fault_and_continue_cleanup(self):
        (self.root / "fixture.json").write_text("{}")
        old = self.root / "fault-history.json"
        old.write_bytes(b"prior evidence\n")
        failure = RuntimeError("primary fault")
        writer, reader = Mock(), Mock()
        writer.poll.return_value = reader.poll.return_value = None
        writer.wait.side_effect = subprocess.TimeoutExpired("writer", 30)
        reader.wait.return_value = 0
        touch = Path.touch
        identifier = "a" * 64
        listed = None
        native_popen = subprocess.Popen
        actors = iter([writer, reader])

        def spawn(argv, *args, **kwargs):
            if argv[0] == control.REPORTER:
                return native_popen(argv, *args, **kwargs)
            return next(actors)

        def write_stop_marker(path):
            if path.name == "stop-churn":
                raise OSError("stop marker unavailable")
            touch(path)

        def docker(argv, *, timeout):
            nonlocal listed
            if argv[:2] == ["docker", "ps"]:
                self.assertEqual(timeout, 15)
                listed = argv[argv.index("--filter") + 1].removeprefix("name=")
                self.assertTrue(listed.startswith(control.PROJECT + "-writer-"))
                return f"{identifier} {listed}\n"
            if argv == ["docker", "container", "inspect", identifier]:
                self.assertEqual(timeout, 15)
                return owned_actor(listed, identifier)
            self.assertEqual(timeout, 30)
            self.assertEqual(
                argv, ["docker", "stop", "--timeout", "5", identifier]
            )
            raise OSError("engine unavailable")

        with (
            patch.object(control, "fixture_check", return_value={}),
            patch.object(control, "verify", return_value={}),
            patch.object(control, "history") as history,
            patch.object(control, "diagnostics"),
            patch.object(control, "progress", side_effect=failure),
            patch.object(control.subprocess, "Popen", side_effect=spawn),
            patch.object(control, "run", side_effect=docker) as calls,
            patch.object(Path, "touch", write_stop_marker),
            self.assertRaises(RuntimeError) as raised,
        ):
            control.fault("guest")
        self.assertIs(raised.exception, failure)
        self.assertEqual(calls.call_count, 3)
        writer.wait.assert_called_once_with(timeout=30)
        reader.wait.assert_called_once_with(timeout=30)
        history.assert_called_once_with()
        (case,) = self.root.glob("fault-guest-20*")
        self.assertTrue((case / "stop-reader").is_file())
        status = json.loads((case / "status.json").read_text())
        self.assertIs(status["passed"], False)
        self.assertNotIn("reason", status)
        for detail in (
            "stop marker unavailable", "engine unavailable", "final wait failed",
            "retained the previous history",
        ):
            self.assertIn(detail, " ".join(status["cleanup_errors"]))
            self.assertIn(detail, " ".join(failure.__notes__))
        self.assertEqual(old.read_bytes(), b"prior evidence\n")

    def test_nonzero_attached_cli_requires_native_shutdown_evidence(self):
        name = control.PROJECT + "-writer-owned"
        identifier, nearby = "a" * 64, "b" * 64
        other = f"{nearby} {name}-other\n"
        exact = f"{identifier} {name}\n"
        with_alias = f"{identifier} {name},legacy/alias\n"
        ls = [
            "docker", "ps", "--all", "--no-trunc", "--filter", "name=" + name,
            "--format", "{{.ID}} {{.Names}}",
        ]
        inspect = ["docker", "container", "inspect", identifier]
        stop = ["docker", "stop", "--timeout", "5", identifier]
        process = Mock()
        process.poll.return_value = 1
        active = owned_actor(name, identifier)
        inactive = owned_actor(name, identifier, running=False)
        foreign = json.loads(active)
        foreign[0]["Config"]["Labels"]["com.docker.compose.project"] = "other-project"
        foreign = json.dumps(foreign)
        for label, outputs, expected, commands in (
            ("stopped", [other + with_alias, inactive], True, [ls, inspect]),
            ("removed", [other + exact, active, "", other], True, [ls, inspect, stop, ls]),
            ("still running", [exact, active, "", exact, active], False,
             [ls, inspect, stop, ls, inspect]),
            ("daemon unavailable", [OSError("unreachable"), OSError("unreachable")],
             False, [ls, ls]),
            ("foreign actor", [exact, foreign, exact, foreign], False,
             [ls, inspect, ls, inspect]),
        ):
            errors = []
            with (
                self.subTest(label=label),
                patch.object(control, "run", side_effect=outputs) as run,
            ):
                stopped = control.stop_fault_actor(self.case, "writer", process, name, errors)
                self.assertIs(stopped, expected)
                self.assertEqual([call.args[0] for call in run.call_args_list], commands)
                self.assertEqual(bool(errors), not expected)
        process.wait.assert_not_called()
        self.assertFalse((self.case / "stop-churn").exists())

    def test_stale_reporter_has_no_publication_side_effect(self):
        with (
            patch.object(native_state, "identity", return_value=("stale", "binary")),
            self.assertRaisesRegex(RuntimeError, "stale"),
        ):
            control.history()
        self.assertFalse((self.root / "fault-history.json").exists())
