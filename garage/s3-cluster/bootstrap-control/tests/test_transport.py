"""Exercise the active facade with a real planner and fake Docker responses."""

from contextlib import ExitStack
import importlib.util
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest
from unittest.mock import patch

SCRIPT = Path(__file__).resolve().parents[2] / "scripts/bootstrap.py"
BINARY = Path.cwd() / ".build/garage-bootstrap/debug/garage-bootstrap-plan"
spec = importlib.util.spec_from_file_location("bootstrap_transport", SCRIPT)
bootstrap = importlib.util.module_from_spec(spec)
spec.loader.exec_module(bootstrap)
REAL_RUN = subprocess.run


class Transport(unittest.TestCase):
    def setUp(self):
        self.stack = ExitStack()
        self.addCleanup(self.stack.close)
        temporary = tempfile.TemporaryDirectory()
        self.addCleanup(temporary.cleanup)
        self.root = Path(temporary.name).resolve()
        (self.root / "scripts").mkdir()
        (self.root / "scripts/bootstrap.py").symlink_to(SCRIPT)
        self.config = self.root / "config/generated"
        self.config.mkdir(parents=True)
        self.marker = self.config / "bootstrap.json"
        binary = self.root / ".build/garage-bootstrap/debug/garage-bootstrap-plan"
        binary.parent.mkdir(parents=True)
        os.link(BINARY, binary)
        self.peers = [f"{i:064x}@garage{i}:3901" for i in range(9)]
        self.calls = []
        self.reads = 0
        self.foreign = False
        self.ids = [f"{i+1:064x}" for i in range(9)]
        self.failure = None
        self.stack.enter_context(
            patch.dict(bootstrap.OWNERS, {self.root: "bootstrap.py"})
        )
        self.stack.enter_context(
            patch.object(sys, "argv", [str(SCRIPT), "--project", "test-bootstrap"])
        )
        self.stack.enter_context(
            patch.dict(
                os.environ,
                {
                    "GARAGE_CONFIG_DIR": str(self.config),
                    "S3_ACCESS_KEY": "GK0123456789abcdef01234567",
                    "S3_SECRET_KEY": "local-only-object-storage-secret-key",
                },
            )
        )
        previous = Path.cwd()
        os.chdir(self.root)
        self.addCleanup(os.chdir, previous)
        self.stack.enter_context(
            patch.object(bootstrap.subprocess, "run", side_effect=self.native)
        )

    def native(self, args, **kwargs):
        if str(args[0]) != "docker":
            return REAL_RUN(args, **kwargs)
        if args[1] == "compose":
            self.assertEqual(
                args[:6],
                [
                    "docker",
                    "compose",
                    "--project-directory",
                    str(self.root),
                    "--project-name",
                    "test-bootstrap",
                ],
            )
            self.assertEqual(args[6:9], ["ps", "-aq", "--no-trunc"])
            return subprocess.CompletedProcess(args, 0, "\n".join(self.ids), "")
        if args[1] == "inspect":
            self.assertEqual(args[2], "--format")
            self.assertNotIn("Env", args[3])
            rows = [
                {
                    "id": value,
                    "project": "test-bootstrap",
                    "service": f"garage{i}",
                    "root": "/another-checkout" if self.foreign else str(self.root),
                    "running": True,
                }
                for i, value in enumerate(self.ids)
            ]
            return subprocess.CompletedProcess(
                args, 0, "\n".join(json.dumps(row) for row in rows), ""
            )
        self.assertEqual(args[1], "exec")
        self.assertIn(args[2], self.ids)
        self.assertEqual(args[3], "/garage")
        node = self.ids.index(args[2])
        command = args[4:]
        if command == ["node", "id", "-q"]:
            self.reads += 1
            return subprocess.CompletedProcess(args, 0, self.peers[node] + "\n", "")
        self.assertEqual(node, 0)
        self.calls.append(command)
        if command[:2] == self.failure:
            raise subprocess.CalledProcessError(23, args)
        return subprocess.CompletedProcess(args, 0, "", "")

    def test_fresh_order_and_retained_marker_are_preserved(self):
        bootstrap.main()
        self.assertEqual(len(self.calls), 23)
        self.assertEqual(
            [args[3] for args in self.calls[8:17]],
            ["zone0"] * 3 + ["zone1"] * 3 + ["zone2"] * 3,
        )
        self.assertEqual(self.calls[17], ["layout", "apply", "--version", "1"])
        self.assertEqual(self.calls[-1], ["status"])
        original = self.marker.read_bytes()
        self.assertEqual(json.loads(original), {"peers": self.peers})
        self.calls.clear()
        bootstrap.main()
        self.assertEqual(self.calls, [["status"]])
        self.assertEqual(self.marker.read_bytes(), original)

    def test_duplicate_current_or_retained_peer_refuses_all_mutations(self):
        self.peers[1] = self.peers[0].split("@")[0] + "@garage1:3901"
        with self.assertRaises(subprocess.CalledProcessError):
            bootstrap.main()
        self.assertEqual(self.calls, [])
        self.assertFalse(self.marker.exists())
        self.marker.write_text(json.dumps({"peers": self.peers}))
        self.peers[1] = f"{1:064x}@garage1:3901"
        original = self.marker.read_bytes()
        with self.assertRaises(subprocess.CalledProcessError):
            bootstrap.main()
        self.assertEqual(self.calls, [])
        self.assertEqual(self.marker.read_bytes(), original)

    def test_failed_layout_does_not_publish_a_success_marker(self):
        self.failure = ["layout", "apply"]
        with self.assertRaises(subprocess.CalledProcessError):
            bootstrap.main()
        self.assertFalse(self.marker.exists())
        self.assertEqual(len(self.calls), 18)

    def test_stale_tooling_refuses_before_docker(self):
        with patch.object(
            bootstrap, "identity", side_effect=RuntimeError("stale")
        ), patch.object(bootstrap.subprocess, "run") as run:
            with self.assertRaisesRegex(RuntimeError, "stale"):
                bootstrap.main()
            run.assert_not_called()

    def test_linked_marker_and_nonlab_secret_refuse_mutations(self):
        outside = self.root / "outside"
        outside.write_text("preserve")
        self.marker.symlink_to(outside)
        with self.assertRaisesRegex(RuntimeError, "linked"):
            bootstrap.main()
        self.assertEqual(outside.read_text(), "preserve")
        self.marker.unlink()
        with patch.dict(
            os.environ, {"S3_SECRET_KEY": "not-a-lab-secret"}
        ), self.assertRaisesRegex(RuntimeError, "local lab"):
            bootstrap.main()
        self.assertEqual(self.calls, [])
        self.assertFalse(self.marker.exists())

    def test_foreign_checkout_refuses_before_any_peer_read_or_mutation(self):
        self.foreign = True
        with self.assertRaisesRegex(RuntimeError, "another project/checkout"):
            bootstrap.main()
        self.assertEqual(self.reads, 0)
        self.assertEqual(self.calls, [])
        self.assertFalse(self.marker.exists())

    def test_present_null_or_scalar_marker_refuses_before_peer_reads(self):
        for value in (None, [], True, "marker"):
            original = json.dumps(value)
            self.marker.write_text(original)
            with self.assertRaisesRegex(RuntimeError, "JSON object"):
                bootstrap.main()
            self.assertEqual(self.reads, 0)
            self.assertEqual(self.calls, [])
            self.assertEqual(self.marker.read_text(), original)

    def test_overlapping_bootstrap_refuses_without_native_actions(self):
        with bootstrap.bootstrap_lock(self.root):
            with self.assertRaises(BlockingIOError):
                bootstrap.main()
        self.assertEqual(self.reads, 0)
        self.assertEqual(self.calls, [])
        bootstrap.main()
        self.assertTrue(self.marker.is_file())

    def test_atomic_marker_publication_never_overwrites_an_occupied_target(self):
        self.marker.write_bytes(b"original")
        with self.assertRaises(FileExistsError):
            bootstrap.publish(self.marker, self.peers)
        self.assertEqual(self.marker.read_bytes(), b"original")
        self.assertEqual(list(self.config.iterdir()), [self.marker])


if __name__ == "__main__":
    unittest.main()
