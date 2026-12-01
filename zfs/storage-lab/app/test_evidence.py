"""Negative controls for external histories and native recovery evidence."""

import json
import hashlib
import math
from contextlib import nullcontext
import shutil
import statistics
from pathlib import Path
import subprocess
import tempfile
import unittest
from unittest.mock import patch, Mock
from types import SimpleNamespace

import evidence
import lab


class EvidenceTests(unittest.TestCase):
    def test_prior_history_is_not_overwritten(self):
        with tempfile.TemporaryDirectory() as directory:
            path = Path(directory) / "failed.json"
            evidence.save(path, {"passed": False})
            with self.assertRaises(FileExistsError):
                evidence.save(path, {"passed": True})
            self.assertFalse(json.loads(path.read_text())["passed"])

    def test_native_zero_exit_does_not_hide_corruption_or_truncation(self):
        good = b"hdrtype = 1\nhdrtype = 1\nTotal DRR_BEGIN records = 2\nTotal DRR_END records = 2\nTotal stream length = 1024\n"
        self.assertTrue(
            evidence.stream_complete(
                subprocess.CompletedProcess([], 0, good, b""), 1024
            )
        )
        for stdout, stderr in (
            (good, b"invalid checksum"),
            (good + b"Expected checksum differs from checksum in stream.\n", b""),
            (good.replace(b"END records = 2", b"END records = 1"), b""),
            (good, b""),
            (b"", b""),
        ):
            size = 1025 if stdout == good and not stderr else 1024
            self.assertFalse(
                evidence.stream_complete(
                    subprocess.CompletedProcess([], 0, stdout, stderr), size
                )
            )

    def test_send_stream_must_cover_each_native_dataset_snapshot(self):
        text = b"hdrtype = 1\ntoname = zfslab@evidence\nTotal DRR_BEGIN records = 1\nTotal DRR_END records = 1\nTotal stream length = 1024\n"
        result = subprocess.CompletedProcess([], 0, text, b"")
        self.assertTrue(evidence.stream_complete(result, 1024, ["zfslab@evidence"]))
        self.assertFalse(
            evidence.stream_complete(
                result, 1024, ["zfslab@evidence", "zfslab/data@evidence"]
            )
        )

    def test_zero_exit_send_warning_still_preserves_native_storage(self):
        with tempfile.TemporaryDirectory() as directory:

            def ssh(node, command):
                if command == "zpool list -H -o name":
                    return "zfslab"
                if command.startswith("zfs list -H -r -t snapshot"):
                    return "zfslab@" + snapshot[0]
                if command.startswith("zfs snapshot -r"):
                    snapshot.append(command.split("@")[-1])
                return ""

            snapshot = []
            with (
                patch.object(
                    evidence.subprocess,
                    "run",
                    return_value=subprocess.CompletedProcess(
                        [], 0, b"", b"cannot send dataset"
                    ),
                ),
                patch.object(
                    shutil, "disk_usage", return_value=SimpleNamespace(free=8 * 1024**3)
                ),
            ):
                with self.assertRaisesRegex(RuntimeError, "archive failed"):
                    evidence.archive_pool(
                        "source", Path(directory).resolve(), lambda *args: [], ssh
                    )
            self.assertEqual(
                len(list(Path(directory).glob("pool-archives/*/failure.json"))), 1
            )

    def test_linked_archive_root_refuses_before_contacting_the_guest(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary).resolve()
            outside = root / "outside"
            outside.mkdir()
            (root / "pool-archives").symlink_to(outside, target_is_directory=True)

            def guest(*_):
                self.fail("an unowned archive path must not contact the guest")

            with self.assertRaisesRegex(RuntimeError, "Refuse linked pool archive"):
                evidence.archive_pool("source", root, guest, guest)
            self.assertEqual(list(outside.iterdir()), [])

    def test_recursive_package_requires_its_extra_conclusion_end(self):
        output = b"hdrtype = 2\nhdrtype = 1\nhdrtype = 1\nTotal DRR_BEGIN records = 3\nTotal DRR_END records = 4\nTotal stream length = 1024\n"
        self.assertTrue(
            evidence.stream_complete(
                subprocess.CompletedProcess([], 0, output, b""), 1024
            )
        )
        for count in (3, 5):
            bad = output.replace(b"END records = 4", f"END records = {count}".encode())
            self.assertFalse(
                evidence.stream_complete(
                    subprocess.CompletedProcess([], 0, bad, b""), 1024
                )
            )
        bad = output.replace(b"hdrtype = 2", b"hdrtype = 1")
        self.assertFalse(
            evidence.stream_complete(subprocess.CompletedProcess([], 0, bad, b""), 1024)
        )

    def test_archive_failure_prevents_destructive_reset(self):
        with (
            patch.object(
                lab.evidence, "archive_pool", side_effect=RuntimeError("archive failed")
            ),
            patch.object(lab, "ssh") as remote,
        ):
            with self.assertRaisesRegex(RuntimeError, "archive failed"):
                lab.reset("source", "mirror")
            remote.assert_not_called()

    def test_reads_must_finish_inside_actual_native_repair_interval(self):
        read = {
            "kind": "read",
            "result": "ok",
            "started_monotonic_ns": 10,
            "ended_monotonic_ns": 20,
        }
        self.assertEqual(evidence.reads_within([read], 5, 25), [read])
        for start, end in ((11, 25), (5, 19), (21, 25)):
            self.assertEqual(evidence.reads_within([read], start, end), [])
        self.assertEqual(
            evidence.reads_within([dict(read, result="mismatch")], 5, 25), []
        )

    def test_overlap_waits_for_inflight_journal_delivery(self):
        reader = SimpleNamespace(records=[], error=None, process=Mock())
        reader.process.poll.return_value = None
        read = {
            "kind": "read",
            "result": "ok",
            "started_monotonic_ns": 10,
            "ended_monotonic_ns": 20,
        }
        with patch.object(
            evidence.time, "sleep", side_effect=lambda _: reader.records.append(read)
        ):
            evidence.Reader.wait_overlap(reader, 5, 25)
        reader.records = [dict(read, started_monotonic_ns=30, ended_monotonic_ns=40)]
        with self.assertRaisesRegex(RuntimeError, "no complete independent read"):
            evidence.Reader.wait_overlap(reader, 5, 25)


class NativeEvidenceTests(unittest.TestCase):
    def test_summary_retains_failure_crossings_empty_phases_and_exact_float_rounding(
        self,
    ):
        def row(phase, result="ok", elapsed=1, end=None):
            return {
                "kind": "read",
                "phase_start": phase,
                "phase_end": end or phase,
                "result": result,
                "elapsed_ns": elapsed,
            }

        values = [9007199254740993, 9007199254740991, 100000001]
        rows = [row("baseline", elapsed=n) for n in values]
        rows += [
            row("baseline", "fail"),
            row("baseline", "mismatch"),
            row("crossing", end="after"),
        ]
        result = evidence.summarize_reads(rows)
        times = sorted(n / 1e6 for n in values)
        self.assertEqual(result["baseline"]["mean_ms"], statistics.mean(times))
        self.assertEqual(result["baseline"]["p50_ms"], statistics.median(times))
        self.assertEqual(result["baseline"]["p99_ms"], times[-1])
        self.assertEqual(
            [result["baseline"][k] for k in ("ok", "fail", "mismatch")], [3, 1, 1]
        )
        self.assertEqual(result["crossing"]["ok"], 0)
        self.assertIsNone(result["crossing"]["mean_ms"])
        self.assertEqual(evidence.summarize_reads([]), {})

    def test_long_rich_histories_use_projected_bounded_packets_without_lost_rows(self):
        count = 20000
        records = [
            {
                "kind": "read",
                "phase_start": "baseline" if i % 2 else "after",
                "phase_end": "baseline" if i % 2 else "after",
                "result": "ok",
                "elapsed_ns": 9007199254740993 + i,
                "actual": {"body_diagnostic": "x" * 1024},
            }
            for i in range(count)
        ]
        self.assertGreater(len(json.dumps(records).encode()), 8 * 1024**2)
        packets = []
        native = evidence._native_evidence

        def capture(operation, **fields):
            packets.append(json.dumps(fields).encode())
            for record in fields["records"]:
                self.assertEqual(
                    set(record), {"phase_start", "phase_end", "result", "elapsed_ns"}
                )
            return native(operation, **fields)

        with patch.object(evidence, "_native_evidence", side_effect=capture):
            result = evidence.summarize_reads(records)
        self.assertGreater(len(packets), 1)
        self.assertLess(max(map(len, packets)), 1024**2 + 1024)
        self.assertEqual(list(result), ["after", "baseline"])
        for name, phase in result.items():
            values = sorted(
                record["elapsed_ns"] / 1e6
                for record in records
                if record["phase_start"] == name
            )
            self.assertEqual(phase["ok"], count // 2)
            self.assertEqual(phase["mean_ms"], statistics.mean(values))
            self.assertEqual(phase["p50_ms"], statistics.median(values))
            self.assertEqual(phase["p99_ms"], values[math.ceil(len(values) * 0.99) - 1])

    def test_malformed_duration_and_unknown_result_never_become_zero_failures(self):
        record = {
            "kind": "read",
            "phase_start": "fault",
            "phase_end": "fault",
            "result": "ok",
            "elapsed_ns": 1,
        }
        for value in (-1, 1.0, "1", None, True):
            with (
                self.subTest(value=value),
                self.assertRaises(subprocess.CalledProcessError),
            ):
                evidence.summarize_reads([dict(record, elapsed_ns=value)])
        with self.assertRaises(subprocess.CalledProcessError):
            evidence.summarize_reads([dict(record, result="unknown")])

    def test_duplicate_native_totals_and_unwritable_output_refuse(self):
        text = b"hdrtype = 1\nTotal DRR_BEGIN records = 1\nTotal DRR_END records = 1\nTotal stream length = 1024\n"
        self.assertFalse(
            evidence.stream_complete(
                subprocess.CompletedProcess(
                    [], 0, text + b"Total DRR_END records = 0\n", b""
                ),
                1024,
            )
        )
        binary = (
            Path(evidence.__file__).absolute().parent.parent
            / ".build/zfs-observe/debug/zfs-observe"
        )
        with tempfile.TemporaryDirectory() as directory:
            path = Path(directory) / "readonly"
            path.touch()
            with path.open("rb") as output:
                completed = subprocess.run(
                    [binary, "evidence"],
                    input='{"operation":"read-summary","records":[]}',
                    text=True,
                    stdout=output,
                    stderr=subprocess.PIPE,
                    env={},
                    timeout=5,
                )
            self.assertNotEqual(completed.returncode, 0)
            self.assertEqual(path.read_bytes(), b"")

    def test_local_source_mismatch_and_linked_binary_refuse(self):
        app = Path(evidence.__file__).absolute().parent
        binary = app.parent / ".build/zfs-observe/debug/zfs-observe"
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary).resolve()
            source = root / "app/zfs-observe"
            source.mkdir(parents=True)
            for name in evidence.OBSERVER_INPUTS:
                out = source / name
                out.parent.mkdir(parents=True, exist_ok=True)
                shutil.copyfile(app / "zfs-observe" / name, out)
            target = root / ".build/zfs-observe/debug/zfs-observe"
            target.parent.mkdir(parents=True)
            shutil.copyfile(binary, target)
            target.chmod(0o700)
            with patch.object(evidence, "__file__", str(root / "app/evidence.py")):
                self.assertEqual(evidence.summarize_reads([]), {})
                changed = source / "src/evidence.rs"
                changed.write_bytes(changed.read_bytes() + b"\n// stale build\n")
                with self.assertRaisesRegex(RuntimeError, "stale"):
                    evidence.summarize_reads([])
                target.unlink()
                target.symlink_to(binary)
                with self.assertRaisesRegex(RuntimeError, "unlinked"):
                    evidence.summarize_reads([])

    def test_archive_calls_real_native_admission_and_preserves_bad_stream(self):
        run = subprocess.run
        for bad in (0, 1, 2, 3, 4, 5):
            with tempfile.TemporaryDirectory() as temporary:
                snapshot = []

                def ssh(node, command):
                    if command == "zpool list -H -o name":
                        return "zfslab"
                    if command.startswith("zfs snapshot -r"):
                        snapshot.append(command.split("@")[-1])
                    if command.startswith("zfs list -H -r -t snapshot"):
                        return "zfslab@" + snapshot[0]
                    return ""

                def transport(args, **kwargs):
                    if args[0] != "fake-ssh":
                        return run(args, **kwargs)
                    if args[1].startswith("zfs send"):
                        kwargs["stdout"].write(b"x" * 1024)
                        return subprocess.CompletedProcess(args, 0, None, b"")
                    self.assertEqual(kwargs["stdin"].read(), b"x" * 1024)
                    if bad in (3, 4, 5):
                        source = next(Path(temporary).glob("pool-archives/*/pool.zfs"))
                        if bad == 3:
                            replacement = source.with_suffix(".replacement")
                            replacement.write_bytes(b"y" * 1024)
                            replacement.replace(source)
                        elif bad == 4:
                            with source.open("r+b") as changed:
                                changed.write(b"y" * 1024)
                                changed.flush()
                        else:
                            archives = source.parent.parent
                            moved = archives.with_name("moved-archives")
                            archives.rename(moved)
                            archives.symlink_to(moved, target_is_directory=True)
                    text = f"hdrtype = 1\ntoname = zfslab@{snapshot[0]}\nTotal DRR_BEGIN records = 1\nTotal DRR_END records = 1\nTotal stream length = 1024\n"
                    if bad == 1:
                        text += "Incorrect checksum\n"
                    return subprocess.CompletedProcess(args, 0, text.encode(), b"")

                with (
                    patch.object(evidence.subprocess, "run", side_effect=transport),
                    patch.object(
                        evidence.shutil,
                        "disk_usage",
                        return_value=SimpleNamespace(free=8 * 1024**3),
                    ),
                    (
                        patch.object(
                            evidence,
                            "_native_evidence",
                            side_effect=RuntimeError("stale native gate"),
                        )
                        if bad in (2, 3, 4, 5)
                        else nullcontext()
                    ),
                ):
                    if bad:
                        with self.assertRaisesRegex(
                            RuntimeError,
                            (
                                "preserve existing pool"
                                if bad in (2, 3, 4, 5)
                                else "checksum verification"
                            ),
                        ):
                            evidence.archive_pool(
                                "source",
                                Path(temporary).resolve(),
                                lambda node, command: ["fake-ssh", command],
                                ssh,
                            )
                        self.assertEqual(
                            len(
                                list(
                                    Path(temporary).glob("pool-archives/*/failure.json")
                                )
                            ),
                            0 if bad == 5 else 1,
                        )
                        self.assertFalse(
                            list(Path(temporary).glob("pool-archives/*/verified.json"))
                        )
                        if bad == 5:
                            stream, = Path(temporary).glob("moved-archives/*/pool.zfs")
                            self.assertEqual(stream.read_bytes(), b"x" * 1024)
                        elif bad in (3, 4):
                            failure = json.loads(
                                next(
                                    Path(temporary).glob("pool-archives/*/failure.json")
                                ).read_text()
                            )
                            self.assertEqual(
                                failure["stage"], "native-stream-admission"
                            )
                            self.assertIn("identity changed", failure["error"])
                    else:
                        proof = evidence.archive_pool(
                            "source",
                            Path(temporary).resolve(),
                            lambda node, command: ["fake-ssh", command],
                            ssh,
                        )
                        self.assertEqual(proof["bytes"], 1024)
                        self.assertEqual(
                            proof["sha256"], hashlib.sha256(b"x" * 1024).hexdigest()
                        )
                        self.assertEqual(
                            len(
                                list(
                                    Path(temporary).glob(
                                        "pool-archives/*/verified.json"
                                    )
                                )
                            ),
                            1,
                        )


if __name__ == "__main__":
    unittest.main()
