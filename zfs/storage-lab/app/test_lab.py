"""Negative recovery gates; live tests exercise real kernels and storage."""

import unittest
from pathlib import Path
import subprocess
import sys
import tempfile
from unittest.mock import patch

import lab


class ObserverProvisioning(unittest.TestCase):
    def test_guest_observer_executes_before_package_installation(self):
        with (
            patch.object(lab.subprocess, "run") as copy,
            patch.object(lab, "ssh", return_value="versions") as ssh,
            patch.object(lab, "save"),
            patch("builtins.print"),
        ):
            lab.provision()
        self.assertEqual(copy.call_count, len(lab.NODES))
        for node, call in zip(lab.NODES, copy.call_args_list, strict=True):
            self.assertEqual(
                call.args[0][-2:], ["/opt/lab/bin/zfs-observe", "lab@" + node + ":/tmp/"]
            )
        for call in ssh.call_args_list[: len(lab.NODES)]:
            command = call.args[1]
            self.assertTrue(command.startswith("set -e; "))
            self.assertLess(
                command.index("/opt/zfslab/zfs-observe action /usr/bin/true"),
                command.index("dpkg --install"),
            )


class FioCompletionTests(unittest.TestCase):
    def test_rejects_short_io_even_without_fio_error(self):
        with self.assertRaisesRegex(RuntimeError, "complete expected byte range"):
            lab.checked_fio({"jobs": [{"error": 0, "write": {"io_bytes": 1048575}}]}, 1)

    def test_rejects_io_error_even_with_complete_byte_count(self):
        with self.assertRaisesRegex(RuntimeError, "fio failed"):
            lab.checked_fio({"jobs": [{"error": 5, "write": {"io_bytes": 1048576}}]}, 1)

    def test_requires_a_job_result(self):
        with self.assertRaisesRegex(RuntimeError, "fio failed"):
            lab.checked_fio({"jobs": []}, 1)

    def test_rejects_invalid_or_overflowing_native_counters(self):
        for jobs in (
            [{"error": False, "write": {"io_bytes": 1048576}}],
            [{"error": 0, "write": {"io_bytes": -1}}],
            [{"error": 0, "write": {"io_bytes": 1048576.0}}],
            [{"error": 0, "write": {"io_bytes": size}} for size in (2**64 - 1, 1)],
        ):
            with (
                self.subTest(jobs=jobs),
                self.assertRaisesRegex(RuntimeError, "fio failed"),
            ):
                lab.checked_fio({"jobs": jobs}, 1)

    def test_benchmark_refuses_empty_fio_report_through_entry_point(self):
        with (
            patch.object(lab, "reset"),
            patch.object(lab, "ssh", side_effect=["", '{"jobs":[]}']),
            patch.object(lab, "fio_file") as verify,
            patch.object(lab, "save") as save,
            self.assertRaisesRegex(RuntimeError, "no jobs"),
        ):
            lab.benchmark()
        verify.assert_not_called()
        save.assert_not_called()

    def test_timed_mixed_io_requires_activity(self):
        job = {"error": 0, "read": {"io_bytes": 0}, "write": {"io_bytes": 0}}
        with self.assertRaisesRegex(RuntimeError, "did not record any timed I/O"):
            lab.fio_evidence({"jobs": [job]}, "mixed")
        job["write"]["io_bytes"] = 128
        report = {"jobs": [job]}
        self.assertIs(lab.fio_evidence(report, "mixed"), report)


class ReplicationTransferTests(unittest.TestCase):
    def setUp(self):
        directory = self.enterContext(tempfile.TemporaryDirectory())
        self.source = Path(directory) / "send.zfs"
        self.destination = Path(directory) / "received.zfs"
        self.payload = bytes(range(256)) * 513
        self.source.write_bytes(self.payload)
        self.sender = [
            sys.executable,
            "-c",
            "import sys; from pathlib import Path; "
            "sys.stdout.buffer.write(Path(sys.argv[1]).read_bytes())",
            str(self.source),
        ]

    def receiver(self, exit_code=0):
        return [
            sys.executable,
            "-c",
            "import sys; from pathlib import Path; "
            "Path(sys.argv[1]).write_bytes(sys.stdin.buffer.read()); "
            "sys.exit(int(sys.argv[2]))",
            str(self.destination),
            str(exit_code),
        ]

    def test_full_and_interrupted_transfer_copy_exact_bytes(self):
        for limit, code in ((None, 0), (65536, 1)):
            with self.subTest(limit=limit), patch.object(
                lab, "ssh_args", side_effect=[self.sender, self.receiver(code)]
            ):
                result = lab.replicate("source", "target", "x", interrupt_bytes=limit)
                expected = self.payload[:limit]
                self.assertEqual(result["bytes"], len(expected))
                self.assertIs(result["interrupted"], limit is not None)
                self.assertEqual(self.destination.read_bytes(), expected)

    def test_short_stream_and_failed_receive_cannot_succeed(self):
        for limit, code, error in (
            (len(self.payload) + 1, 0, "expected byte boundary"),
            (None, 7, "replication 0/7"),
        ):
            with (
                self.subTest(limit=limit),
                patch.object(lab, "ssh_args", side_effect=[self.sender, self.receiver(code)]),
                self.assertRaisesRegex(RuntimeError, error),
            ):
                lab.replicate("source", "target", "x", interrupt_bytes=limit)

    def test_transfer_timeout_and_receiver_launch_failure_reap_children(self):
        sleeper = [sys.executable, "-c", "import time; time.sleep(60)"]
        missing = [str(self.source.with_name("missing-receiver"))]
        real_popen = subprocess.Popen

        for receiver, error in (
            (self.receiver(), subprocess.TimeoutExpired),
            (missing, FileNotFoundError),
        ):
            children = []

            def remember(*args, **kwargs):
                process = real_popen(*args, **kwargs)
                children.append(process)
                return process

            with (
                self.subTest(error=error),
                patch.object(lab, "ssh_args", side_effect=[sleeper, receiver]),
                patch.object(lab, "REPLICATION_TRANSFER_TIMEOUT", 0.2),
                patch.object(lab.subprocess, "Popen", side_effect=remember),
                self.assertRaises(error),
            ):
                lab.replicate("source", "target", "x")
            self.assertTrue(children)
            self.assertTrue(all(child.returncode is not None for child in children))


class PromotionGateTests(unittest.TestCase):
    def run_rejected_promotion(self, reason):
        def ssh(node, command, **kwargs):
            if "receive_resume_token" in command:
                return "-" if reason == "no-resume-token" else "resume-token"
            if command == "zpool export zfslab" and reason == "export-failed":
                raise RuntimeError("injected export failure")
            if "echo imported" in command:
                return "imported" if reason == "still-imported" else "fenced"
            return ""

        def info(node, filename):
            return {
                "bytes": 1,
                "sha256": "bad"
                if node == "target" and reason == "bad-hash"
                else "good",
            }

        with (
            patch.object(lab, "reset"),
            patch.object(lab, "fio_file"),
            patch.object(lab, "file_info", side_effect=info),
            patch.object(lab, "replicate", return_value={}),
            patch.object(lab, "ssh", side_effect=ssh) as remote,
            patch.object(lab, "save") as save,
        ):
            with self.assertRaises(RuntimeError):
                lab.replication_test()
            commands = [call.args[1] for call in remote.call_args_list]
            self.assertFalse(any("readonly=off" in command for command in commands))
            save.assert_not_called()
            if reason in ("no-resume-token", "bad-hash"):
                self.assertNotIn("zpool export zfslab", commands)

    def test_missing_resume_token_cannot_promote(self):
        self.run_rejected_promotion("no-resume-token")

    def test_corrupt_received_copy_cannot_promote(self):
        self.run_rejected_promotion("bad-hash")

    def test_failed_source_export_cannot_promote(self):
        self.run_rejected_promotion("export-failed")

    def test_source_still_imported_cannot_promote(self):
        self.run_rejected_promotion("still-imported")


class PoolCreationTests(unittest.TestCase):
    def setUp(self):
        self.archive = patch.object(lab.evidence, "archive_pool", return_value=None)
        self.archive.start()
        self.addCleanup(self.archive.stop)

    def test_unrelated_failure_is_not_retried(self):
        with patch.object(
            lab, "ssh", side_effect=["", RuntimeError("read-only device")]
        ) as remote:
            with self.assertRaisesRegex(RuntimeError, "read-only"):
                lab.reset("source", "mirror")
            self.assertEqual(remote.call_count, 2)

    def test_existing_pool_stops_creation_retry(self):
        with patch.object(
            lab,
            "ssh",
            side_effect=[
                "",
                RuntimeError("one or more devices is currently unavailable"),
                "exists",
            ],
        ) as remote:
            with self.assertRaisesRegex(RuntimeError, "pool exists"):
                lab.reset("source", "mirror")
            self.assertEqual(remote.call_count, 3)

    def test_only_settled_partitions_are_used_for_single_retry(self):
        with patch.object(
            lab,
            "ssh",
            side_effect=[
                "",
                RuntimeError("one or more devices is currently unavailable"),
                "absent",
                "",
                "",
            ],
        ) as remote:
            lab.reset("source", "raidz2")
            commands = [call.args[1] for call in remote.call_args_list]
            self.assertIn("udevadm settle --timeout=60", commands[3])
            self.assertIn("test -b /dev/disk/by-id/virtio-zfslab-d3-part1", commands[3])
            self.assertIn("virtio-zfslab-d3-part1", commands[4])
            self.assertEqual(remote.call_count, 5)


if __name__ == "__main__":
    unittest.main()
