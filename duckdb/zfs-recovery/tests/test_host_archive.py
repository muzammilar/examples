"""Host adapter controls only; Rust owns projected Docker workflow controls."""

import hashlib
import json
from pathlib import Path
import signal
import tempfile
from types import SimpleNamespace
import unittest
from unittest.mock import Mock, patch

import production


class HostArchiveAdapter(unittest.TestCase):
    def setUp(self):
        self.root = Path(self.enterContext(tempfile.TemporaryDirectory())).resolve()
        (self.root / "scripts").mkdir()
        (self.root / "scripts/production.py").write_bytes(
            Path(production.__file__).read_bytes()
        )
        (self.root / "recovery-audit").mkdir()
        for name in production.AUDIT_SOURCES:
            (self.root / "recovery-audit" / name).write_bytes(
                (production.ROOT / "recovery-audit" / name).read_bytes()
            )
        self.enterContext(patch.object(production, "ROOT", self.root))
        self.enterContext(
            patch.dict(
                production.os.environ,
                RESULTS_DIR="results/control",
                ARCHIVE_RUNTIME="cpp",
            )
        )
        self.host = self.enterContext(
            patch.object(
                production,
                "host_archive_identity",
                return_value=("host-source", "host-binary"),
            )
        )
        self.enterContext(
            patch.object(
                production, "native_audit_binary", return_value=self.root / "oracle"
            )
        )
        self.enterContext(
            patch.object(
                production,
                "audit_identity",
                return_value=("audit-source", "audit-binary"),
            )
        )
        self.enterContext(
            patch.object(
                production.uuid,
                "uuid4",
                side_effect=[
                    SimpleNamespace(hex="a" * 32),
                    SimpleNamespace(hex="b" * 32),
                ],
            )
        )
        self.case = self.root / "results/control" / ("archive-controller-" + "a" * 32)

    def fake(self, disposition=None):
        process = Mock(returncode=0)

        def communicate(body, timeout):
            self.request = json.loads(body)
            production.history.save(
                self.case / "result.json",
                disposition if disposition is not None else {"passed": True},
            )
            return str(self.case) + "\n", ""

        process.communicate.side_effect = communicate
        return process

    def test_missing_or_stale_host_tool_fails_before_docker_or_new_case(self):
        self.host.side_effect = RuntimeError("run make host-archive-build")
        with patch.object(production, "run") as docker:
            with self.assertRaisesRegex(RuntimeError, "host-archive-build"):
                production.verify_archives()
            docker.assert_not_called()
        self.assertFalse((self.root / "results").exists())

    def test_guest_mode_profile_and_all_authority_pins_reach_one_rust_session(self):
        process = self.fake()
        with patch.object(
            production.subprocess, "Popen", return_value=process
        ) as launch:
            production.verify_archives()
        self.assertEqual(self.request["archive_runtime"], "cpp")
        self.assertEqual(self.request["boot_profile"], "native")
        self.assertEqual(self.request["host_binary_sha256"], "host-binary")
        self.assertEqual(self.request["audit_source_sha256"], "audit-source")
        self.assertEqual(self.request["audit_binary_sha256"], "audit-binary")
        self.assertEqual(
            self.request["audit_sources"][0],
            [
                production.AUDIT_SOURCES[0],
                hashlib.sha256(
                    (
                        self.root / "recovery-audit" / production.AUDIT_SOURCES[0]
                    ).read_bytes()
                ).hexdigest(),
            ],
        )
        self.assertTrue(launch.call_args.kwargs["start_new_session"])
        self.assertEqual(process.communicate.call_args.kwargs["timeout"], 5400)

    def test_parent_interrupt_requests_rust_cleanup_and_preserves_original(self):
        original = KeyboardInterrupt("test interrupt")
        process = Mock()
        process.communicate.side_effect = [original, ("", "")]
        with patch.object(production.subprocess, "Popen", return_value=process):
            with self.assertRaises(KeyboardInterrupt) as error:
                production.verify_archives()
        self.assertIs(error.exception, original)
        process.send_signal.assert_called_once_with(signal.SIGTERM)
        self.assertFalse((self.case / "result.json").exists())

    def test_nonboolean_success_and_changed_host_pin_refuse(self):
        process = self.fake({"passed": 1})
        with patch.object(production.subprocess, "Popen", return_value=process):
            with self.assertRaisesRegex(RuntimeError, "exact host success"):
                production.verify_archives()

    def test_residual_session_blocks_docker_and_successors_without_deleting_evidence(
        self,
    ):
        self.case.mkdir(parents=True)
        marker = self.root / "results/host-archive-session.json"
        receipt = {
            "controller_pid": 123,
            "case": str(self.case),
            "nonce": "duckdb-zfs-recovery-archive-" + "e" * 32,
            "source_sha256": "a" * 64,
            "binary_sha256": "b" * 64,
        }
        marker.write_text(json.dumps(receipt))
        marker.chmod(0o600)
        before = marker.read_bytes()
        with patch.object(production.subprocess, "run") as run, patch.object(
            production.subprocess, "Popen"
        ) as launch:
            with self.assertRaisesRegex(RuntimeError, "active or unresolved"):
                production.run(["docker", "ps"])
            with self.assertRaisesRegex(RuntimeError, "active or unresolved"):
                production.verify_archives()
            run.assert_not_called()
            launch.assert_not_called()
        self.assertEqual(marker.read_bytes(), before)
        with patch.object(
            production.sys, "argv", ["production.py", "archive-session-preflight"]
        ), patch.object(production.os, "getppid", return_value=123), patch.dict(
            production.os.environ, DUCKLAB_HOST_ARCHIVE_SESSION_NONCE=receipt["nonce"]
        ):
            production.host_archive_session_check()
        with patch.object(
            production.sys, "argv", ["production.py", "archive-session-preflight"]
        ), patch.object(production.os, "getppid", return_value=123), patch.dict(
            production.os.environ, DUCKLAB_HOST_ARCHIVE_SESSION_NONCE="wrong"
        ):
            with self.assertRaisesRegex(RuntimeError, "active or unresolved"):
                production.host_archive_session_check()

    def test_linked_result_parent_refuses_before_subprocess_launch(self):
        foreign = self.root / "foreign"
        foreign.mkdir()
        results = self.root / "results"
        results.mkdir()
        (results / "linked").symlink_to(foreign, target_is_directory=True)
        with patch.dict(
            production.os.environ, RESULTS_DIR="results/linked/run"
        ), patch.object(production.subprocess, "Popen") as launch:
            with self.assertRaisesRegex(RuntimeError, "unlinked"):
                production.verify_archives()
            launch.assert_not_called()
        self.assertEqual(list(foreign.iterdir()), [])


if __name__ == "__main__":
    unittest.main()
