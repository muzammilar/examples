"""Check raw SSH evidence using the actual archive helper functions."""

import ast
import hashlib
import json
import os
from pathlib import Path
import re
import shlex
import subprocess
import tempfile
import time
import traceback
from types import SimpleNamespace
import unittest
import uuid


SOURCE = Path(__file__).with_name("archive_verify.py")
# Loading the CLI's functions avoids importing its live lab dependencies.
FUNCTIONS = [
    node
    for node in ast.parse(SOURCE.read_text()).body
    if isinstance(node, ast.FunctionDef)
    and node.name in {"native_job", "captured_ssh"}
]
assert len(FUNCTIONS) == 2


class CaptureTests(unittest.TestCase):
    def run_job(self, stdout, stderr=b"actual stderr\r\n", code=0, timeout=False):
        directory = tempfile.TemporaryDirectory()
        self.addCleanup(directory.cleanup)
        root = Path(directory.name).resolve()
        calls = []

        def run(argv, **kwargs):
            self.assertEqual(
                argv,
                ["existing", "sudo-transport", "primary", "helper recover"],
            )
            self.assertEqual(kwargs, {"capture_output": True, "timeout": 600})
            calls.append(argv)
            if timeout:
                raise subprocess.TimeoutExpired(argv, 600, stdout, stderr)
            return subprocess.CompletedProcess(argv, code, stdout, stderr)

        def save(path, value):
            with path.open("x") as stream:
                json.dump(value, stream)

        scope = dict(
            lab=SimpleNamespace(
                ssh_args=lambda node, command: [
                    "existing", "sudo-transport", node, command
                ]
            ),
            subprocess=SimpleNamespace(
                run=run, TimeoutExpired=subprocess.TimeoutExpired
            ),
            history=SimpleNamespace(save=save),
            native_processes=lambda *_args, **_kwargs: {"helpers": [], "servers": []},
            shlex=shlex,
            hashlib=hashlib,
            json=json,
            os=os,
            time=time,
            traceback=traceback,
            uuid=uuid,
            re=re,
        )
        module = ast.Module(body=FUNCTIONS, type_ignores=[])
        exec(compile(module, str(SOURCE), "exec"), scope)
        value = error = None
        try:
            value = scope["native_job"](
                root, "a" * 32, "recover", ["helper", "recover"]
            )
        except Exception as caught:
            error = caught
        prefix = root / ("native-ssh-" + "a" * 32 + "-recover")
        receipt = json.loads(prefix.with_suffix(".json").read_text())
        for channel, body in (("stdout", stdout), ("stderr", stderr)):
            if body is None:
                self.assertFalse(receipt[channel + "_available"])
                self.assertFalse(prefix.with_suffix("." + channel).exists())
            else:
                self.assertEqual(prefix.with_suffix("." + channel).read_bytes(), body)
                self.assertEqual(
                    receipt[channel + "_sha256"], hashlib.sha256(body).hexdigest()
                )
        self.assertEqual(receipt["returncode"], None if timeout else code)
        self.assertEqual(receipt["timed_out"], timeout)
        self.assertEqual(len(calls), 1)
        return value, error, root

    def assert_failure_recorded(self, root):
        path = root / ("native-failure-" + "a" * 32 + "-recover.json")
        self.assertTrue(path.is_file())

    def test_actual_reply_bytes_preserved_before_json_parse(self):
        value, error, _ = self.run_job(b'  {"tables":["events"]}\r\n')
        self.assertIsNone(error)
        self.assertEqual(value, {"tables": ["events"]})

    def test_malformed_json_and_non_utf8_retained_as_failures(self):
        for body in (b"{malformed", b"\xff\xfe"):
            with self.subTest(body=body):
                _, error, root = self.run_job(body)
                self.assertIsNotNone(error)
                self.assert_failure_recorded(root)

    def test_nonzero_helper_reply_is_not_inventory_success(self):
        _, error, root = self.run_job(b'{"tables":[]}', code=17)
        self.assertIsInstance(error, RuntimeError)
        self.assertIn("exit=17", str(error))
        self.assert_failure_recorded(root)

    def test_timeout_preserves_partial_reply_without_inventing_stderr(self):
        _, error, root = self.run_job(b'{"tables":', stderr=None, timeout=True)
        self.assertIsInstance(error, subprocess.TimeoutExpired)
        self.assert_failure_recorded(root)


if __name__ == "__main__":
    unittest.main()
