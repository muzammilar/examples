"""Offline controls for terminal NameNode fencing evidence."""

import json
import subprocess
import unittest
from unittest.mock import patch

from replica_evidence import ReplicaEvidence
from test import lab, process_start, target_exec, undo_pause


class FencingEvidence(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.native = ReplicaEvidence()

    def test_preflight_binds_process_class_and_container_role(self):
        expected = {
            "node": "nn1",
            "project": "hadoop-metadata-ha",
            "service": "nn1",
            "checkout": str(lab.ROOT),
            "working_dir": str(lab.ROOT),
            "container_id": "1" * 64,
            "pid": "38",
            "start_ticks": "904",
            "cmdline": "/bin/java\0org.apache.hadoop.hdfs.server.namenode.NameNode\0",
            "roles": {"nn1": {"State": "active"}, "nn2": {"State": "standby"}},
        }
        self.assertIs(self.native.check("fence-preflight", **expected), True)
        for field, value in (
            (
                "cmdline",
                "java\0-Dname=org.apache.hadoop.hdfs.server.namenode.NameNode\0",
            ),
            ("service", "nn2"),
            ("project", "foreign"),
            ("working_dir", str(lab.ROOT / "alien")),
            ("container_id", "deadbeef"),
            ("start_ticks", "0"),
            ("pid", "2147483648"),
        ):
            with self.subTest(field=field), self.assertRaises(RuntimeError):
                self.native.check("fence-preflight", **{**expected, field: value})

    def test_proc_status_identifies_the_exact_stopped_process(self):
        valid = "Name:\tjava\nState:\tT (stopped)\nPid:\t38\n"
        self.assertIs(self.native.check("fence-paused", pid="38", status=valid), True)
        for status in (
            valid + "Pid:\t38\n",
            valid.replace("38", "39"),
            valid.replace("T ", "t "),
        ):
            with self.subTest(status=status), self.assertRaises(RuntimeError):
                self.native.check("fence-paused", pid="38", status=status)

    def test_recognizes_missing_process_only_on_clean_exit_one(self):
        receipt = {"host": "nn1", "port": 9000, "pids": ["38"], "listener": "refused"}
        evidence = {
            "node": "nn1",
            "pid": "38",
            "roles": {"nn1": {"State": "unavailable"}, "nn2": {"State": "active"}},
            "logs": "INFO OPENSSH_FENCE " + json.dumps(receipt) + "\n",
            "absence": {"exit": 1, "stdout": "", "stderr": ""},
        }
        self.assertIs(self.native.check("fence-complete", **evidence), True)
        for absence in (
            {"exit": 0, "stdout": "", "stderr": ""},
            {"exit": 125, "stdout": "", "stderr": ""},
            {"exit": 1, "stdout": "", "stderr": "container does not exist"},
        ):
            with (
                self.subTest(absence=absence),
                self.assertRaisesRegex(RuntimeError, "clean missing-file"),
            ):
                self.native.check("fence-complete", **{**evidence, "absence": absence})
        for bad in (
            dict(receipt, pids=[]),
            dict(receipt, port=9000.0),
            dict(receipt, listener="active"),
        ):
            with (
                self.subTest(proof=bad),
                self.assertRaisesRegex(RuntimeError, "native SSH kill proof"),
            ):
                self.native.check(
                    "fence-complete",
                    **{**evidence, "logs": "OPENSSH_FENCE " + json.dumps(bad)},
                )

    def test_target_exec_and_process_start_keep_immutable_identifiers(self):
        identity = "a" * 64
        result = subprocess.CompletedProcess([], 1, stdout="", stderr="")
        with patch("test.subprocess.run", return_value=result) as run:
            self.assertEqual(
                target_exec(identity, "test", "-e", "/proc/38", check=False).returncode,
                1,
            )
            self.assertEqual(
                run.call_args.args[0],
                [
                    "docker",
                    "exec",
                    "--user",
                    "hadoop",
                    identity,
                    "test",
                    "-e",
                    "/proc/38",
                ],
            )
        proc = "38 (named (process)) S " + "0 " * 18 + "904 0"
        self.assertEqual(process_start(proc), "904")
        with self.assertRaises(ValueError):
            process_start("not proc stat")

    def test_undo_pause_checks_incarnation_and_standby_before_resuming(self):
        identity = "a" * 64
        proc = "/proc/38"
        stat = "38 (NameNode) T " + "0 " * 18 + "904 0"
        alive = subprocess.CompletedProcess([], 0, stdout=stat, stderr="")
        for start, state in (("904", "standby"), ("901", "standby"), ("904", "active")):
            with (
                self.subTest(start=start, state=state),
                patch("test.target_exec", return_value=alive) as target,
                patch.object(lab, "states", return_value={"nn2": {"State": state}}),
            ):
                if state == "active":
                    with self.assertRaisesRegex(
                        RuntimeError, "Preserved the paused NameNode"
                    ):
                        undo_pause(identity, "38", proc, start, "nn2")
                else:
                    undo_pause(identity, "38", proc, start, "nn2")
                if (start, state) == ("904", "standby"):
                    target.assert_called_with(identity, "kill", "-CONT", "38")
                else:
                    target.assert_called_once_with(
                        identity, "cat", proc + "/stat", check=False
                    )
