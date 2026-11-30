"""Native barriers preserve pending states and fail before accepting incomplete proof."""

import json
import hashlib
import os
from pathlib import Path
import shutil
import tempfile
import unittest
from unittest.mock import patch

import control
import recovery_evidence as evidence


class NativeRecoveryEvidence(unittest.TestCase):
    def test_pending_native_health_is_polled_then_all_nine_observed(self):
        calls = []

        def api(node, endpoint):
            calls.append(node)
            return {
                "status": "healthy",
                "storageNodes": 9,
                "storageNodesUp": 8 if len(calls) <= 9 else 9,
                "partitionsAllOk": 256,
                "partitionsQuorum": 256,
            }

        with patch.object(control, "api", side_effect=api), patch.object(
            control, "save"
        ), patch.object(control.time, "sleep"):
            control.healthy(Path("unused"))
        self.assertEqual(calls, [f"garage{i}" for i in range(9)] * 2)

    def audit_fixture(self, root):
        ring = {"version": 1, "owners": [[0, 3, 6]] * 256}
        ring["sha256"] = hashlib.sha256(
            json.dumps(ring, sort_keys=True).encode()
        ).hexdigest()
        block = "00" * 32
        values = {
            "fixture.json": {
                "id": "owned",
                "peers": [f"{i:064x}@garage{i}" for i in range(9)],
            },
            "native-ring.json": ring,
            "physical-baseline.json": [block],
            "block-placement.json": {block: [0, 3, 6]},
            "physical-recovery.json": {
                "baseline_blocks": 1,
                "physical_blocks": 1,
                "verified_copies": 3,
                "required_native_copies_verified": 3,
                "native_partitions": 256,
                "required_partitions_covered": 1,
                "layout_version": 1,
                "ring_sha256": ring["sha256"],
                "missing_native_replicas": 0,
                "misplaced_live_blocks": 0,
                "corrupt_blocks": 0,
            },
        }
        for name, value in values.items():
            (root / name).write_text(json.dumps(value))
        return {name: (root / name).read_bytes() for name in values}

    def audit_process(self, root, refresh=()):
        original_popen = control.subprocess.Popen

        class Exited:
            returncode = 0

            def poll(self):
                return 0

        def popen(command, *args, **kwargs):
            if command[0] != "docker":
                return original_popen(command, *args, **kwargs)
            for name in refresh:
                temporary = root / (name + ".replacement")
                temporary.write_bytes((root / name).read_bytes())
                os.replace(temporary, root / name)
            return Exited()

        return patch.object(control.subprocess, "Popen", side_effect=popen)

    def test_noop_exit_cannot_reuse_complete_valid_prior_placement(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory).resolve()
            before = self.audit_fixture(root)
            evidence.placement(root)  # The previous observation is independently valid.
            (root / "old-failure.json").write_text('{"passed": false}\n')
            with self.audit_process(root), patch.object(
                control, "env_for", return_value={}
            ):
                with self.assertRaisesRegex(RuntimeError, "did not refresh"):
                    control.native(root, "wait")
            self.assertEqual(
                {name: (root / name).read_bytes() for name in before}, before
            )
            self.assertEqual(
                (root / "old-failure.json").read_text(), '{"passed": false}\n'
            )
            self.assertEqual(len(list(root.glob("native-wait-*.failure.json"))), 1)
            self.assertFalse(list(root.glob("native-wait-*.verified.json")))

    def test_byte_identical_atomic_refresh_qualifies_both_modes(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory).resolve()
            self.audit_fixture(root)
            for mode, refresh in [
                ("snapshot", ("native-ring.json", "physical-baseline.json")),
                (
                    "wait",
                    (
                        "native-ring.json",
                        "block-placement.json",
                        "physical-recovery.json",
                    ),
                ),
            ]:
                with self.audit_process(root, refresh), patch.object(
                    control, "env_for", return_value={}
                ):
                    control.native(root, mode)
                self.assertEqual(
                    len(list(root.glob(f"native-{mode}-*.verified.json"))), 1
                )

    def test_partial_refresh_and_changed_wait_input_cannot_qualify(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory).resolve()
            self.audit_fixture(root)
            with self.audit_process(root, ("native-ring.json",)), patch.object(
                control, "env_for", return_value={}
            ):
                with self.assertRaisesRegex(RuntimeError, "did not refresh"):
                    control.native(root, "wait")
            before = evidence.begin_audit(root, "wait")
            path = root / "physical-baseline.json"
            replacement = path.with_suffix(".replacement")
            replacement.write_bytes(path.read_bytes())
            os.replace(replacement, path)
            with self.assertRaisesRegex(RuntimeError, "input changed"):
                evidence.finish_audit(root, before)

    def test_same_mtime_source_edit_and_pinned_run_changes_are_rejected(self):
        with tempfile.TemporaryDirectory(dir=evidence.ROOT / ".build") as directory:
            root = Path(directory).resolve()
            for name in evidence.SOURCES:
                destination = root / "report-curator" / name
                destination.parent.mkdir(parents=True, exist_ok=True)
                shutil.copyfile(evidence.ROOT / "report-curator" / name, destination)
            binary = root / ".build/report-curator/debug/garage-saved-report"
            binary.parent.mkdir(parents=True)
            shutil.copyfile(evidence.BINARY, binary)
            binary.chmod(0o700)
            with patch.object(evidence, "ROOT", root), patch.object(
                evidence, "BINARY", binary
            ), patch.object(evidence, "_PINNED", None):
                evidence.preflight()
                source = root / "report-curator/src/recovery.rs"
                before = source.stat()
                source.write_bytes(source.read_bytes() + b"\n// changed source\n")
                os.utime(source, ns=(before.st_atime_ns, before.st_mtime_ns))
                with self.assertRaisesRegex(RuntimeError, "changed during"):
                    evidence.preflight()
                with patch.object(evidence, "_PINNED", None), self.assertRaisesRegex(
                    RuntimeError, "stale"
                ):
                    evidence.preflight()

    def test_strict_counter_and_duplicate_required_worker_reject_false_ready(self):
        stats = {
            "tableStats": [
                {"tableName": "object", "merkleQueueLen": False, "insertQueueLen": 0}
            ],
            "blockManagerStats": {"resyncErrors": 0},
        }
        workers = [
            {"name": "object" + suffix, "state": "idle", "consecutiveErrors": 0}
            for suffix in [" sync", " Merkle", " queue"]
        ]
        with self.assertRaises(RuntimeError):
            control.metadata_idle(stats, workers)
        stats["tableStats"][0]["merkleQueueLen"] = 0
        workers.append(workers[0].copy())
        with self.assertRaises(RuntimeError):
            control.metadata_idle(stats, workers)
