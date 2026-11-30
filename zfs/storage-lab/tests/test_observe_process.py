"""Exercise the actual independent reader process with a deliberate body edit."""

import hashlib
import json
from pathlib import Path
import subprocess
import queue
import threading
import tempfile
import unittest

ROOT = Path(__file__).resolve().parents[1]
OBSERVER = ROOT / ".build/zfs-observe/debug/zfs-observe"


class ReaderProcess(unittest.TestCase):
    def test_reader_reports_body_corruption_and_stops_cleanly(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            body = root / "immutable.bin"
            body.write_bytes(b"known bytes" * 100)
            expected = {
                "bytes": body.stat().st_size,
                "sha256": hashlib.sha256(body.read_bytes()).hexdigest(),
            }
            control = root / "reader"
            control.with_suffix(".phase").write_text("baseline")
            process = subprocess.Popen(
                [
                    OBSERVER,
                    "read",
                    str(body),
                    json.dumps(expected),
                    str(control),
                ],
                stdout=subprocess.PIPE,
                stderr=subprocess.PIPE,
                text=True,
            )
            lines = queue.Queue()
            records = []

            def receive():
                for line in process.stdout:
                    value = json.loads(line)
                    records.append(value)
                    lines.put(value)

            collector = threading.Thread(target=receive, daemon=True)
            collector.start()
            try:
                first = lines.get(timeout=5)
                self.assertEqual(first["result"], "ok")
                self.assertEqual(first["actual"], expected)
                self.assertGreaterEqual(
                    first["ended_monotonic_ns"], first["started_monotonic_ns"]
                )
                self.assertEqual(
                    first["elapsed_ns"],
                    first["ended_monotonic_ns"] - first["started_monotonic_ns"],
                )
                self.assertGreater(first["cpu_ns"], 0)
                self.assertGreater(first["peak_rss_bytes"], 0)
                body.write_bytes(b"wrong bytes" * 100)
                second = lines.get(timeout=5)
                self.assertEqual(second["result"], "mismatch")
            finally:
                control.with_suffix(".stop").touch()
                process.wait(timeout=5)
                collector.join(5)
            self.assertFalse(collector.is_alive())
            self.assertEqual(process.returncode, 0, process.stderr.read())
            self.assertEqual(records[-1]["kind"], "reader-stopped")
            process.stdout.close()
            process.stderr.close()

    def test_action_preserves_native_status_output_and_shared_clock(self):
        args = ["/bin/sh", "-c", "printf 'out\r\nnext\r'; printf 'err\r\n' >&2; exit 7"]
        outcome = subprocess.check_output([OBSERVER, "action", *args], timeout=5)
        report = json.loads(outcome)
        self.assertEqual(report["command"], args)
        self.assertEqual(report["exit_code"], 7)
        self.assertEqual(report["stdout"], "out\nnext\n")
        self.assertEqual(report["stderr"], "err\n")
        self.assertLessEqual(
            report["started_monotonic_ns"], report["ended_monotonic_ns"]
        )

    def test_reader_refuses_a_linked_body_and_terminates(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            body = root / "source.bin"
            body.write_bytes(b"body")
            linked = root / "linked.bin"
            linked.symlink_to(body)
            expected = {"bytes": 4, "sha256": hashlib.sha256(b"body").hexdigest()}
            control = root / "control"
            control.with_suffix(".phase").write_text("baseline")
            with subprocess.Popen(
                [OBSERVER, "read", linked, json.dumps(expected), control],
                stdout=subprocess.PIPE,
                stderr=subprocess.PIPE,
                text=True,
            ) as process:
                try:
                    record = json.loads(process.stdout.readline())
                    self.assertEqual(record["result"], "fail")
                    self.assertIsNone(record["actual"])
                finally:
                    control.with_suffix(".stop").touch()
                    output, stderr = process.communicate(timeout=5)
                self.assertEqual(process.returncode, 0, stderr)
                self.assertEqual(
                    json.loads(output.splitlines()[-1])["kind"], "reader-stopped"
                )

    def test_action_inherits_standard_input(self):
        outcome = subprocess.check_output(
            [OBSERVER, "action", "/bin/cat"], input=b"from caller\n", timeout=5
        )
        self.assertEqual(json.loads(outcome)["stdout"], "from caller\n")

    def test_action_fails_when_journal_descriptor_cannot_be_written(self):
        with tempfile.TemporaryDirectory() as directory:
            output = Path(directory) / "output"
            output.touch()
            with output.open("rb") as readonly:
                result = subprocess.run(
                    [OBSERVER, "action", "/usr/bin/true"],
                    stdout=readonly,
                    stderr=subprocess.PIPE,
                    timeout=5,
                )
            self.assertNotEqual(result.returncode, 0)
            self.assertIn(b"zfs-observe:", result.stderr)
            self.assertEqual(output.read_bytes(), b"")


if __name__ == "__main__":
    unittest.main()
