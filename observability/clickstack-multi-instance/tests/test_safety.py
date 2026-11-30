"""Reject remote Docker endpoints and destruction before telemetry qualification."""

import importlib.util
from pathlib import Path
import subprocess
import sys
import unittest
from unittest.mock import patch

SCRIPT = Path(__file__).resolve().parents[1] / "scripts/lab.py"
sys.path.insert(0, str(SCRIPT.parent))


def load():
    spec = importlib.util.spec_from_file_location("tested_multi_lab", SCRIPT)
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


class Safety(unittest.TestCase):
    def test_remote_endpoint_rejected(self):
        with patch.object(subprocess, "check_output", return_value="tcp://remote:2375"):
            with self.assertRaisesRegex(RuntimeError, "Local Unix"):
                load()

    def test_unverified_state_cannot_be_destroyed(self):
        with patch.object(subprocess, "check_output", return_value="unix:///test.sock"):
            load()
        from types import SimpleNamespace
        import tempfile

        with tempfile.TemporaryDirectory() as directory:
            control = SimpleNamespace(
                ROOT=Path(directory).resolve(),
                ROLES=[],
                ACTORS=[],
                PROJECT="owned",
                DOCKER=[],
                command=unittest.mock.Mock(),
                owned=unittest.mock.Mock(),
                save=unittest.mock.Mock(),
            )
            spec = importlib.util.spec_from_file_location(
                "tested_lifecycle", SCRIPT.parent / "lifecycle.py"
            )
            lifecycle = importlib.util.module_from_spec(spec)
            with patch.dict(
                sys.modules,
                lab=control,
                telemetry=SimpleNamespace(
                    case_paths=lambda: [], verify=unittest.mock.Mock()
                ),
            ):
                spec.loader.exec_module(lifecycle)
            with self.assertRaisesRegex(RuntimeError, "reconciliation"):
                lifecycle.destroy()
            control.command.assert_not_called()

    def test_failed_history_blocks_stop_and_receipt(self):
        from types import SimpleNamespace
        import tempfile
        import json
        from unittest.mock import Mock

        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory).resolve()
            case = root / "results/cases" / ("a" * 32)
            case.mkdir(parents=True)
            fixture = case / "fixture.json"
            fixture.write_text("{}")
            (case / "status.json").write_text(json.dumps({"passed": False}))
            command = Mock(return_value=SimpleNamespace(stdout=""))
            control = SimpleNamespace(
                ROOT=root,
                ROLES=[],
                ACTORS=[],
                PROJECT="owned",
                DOCKER=[],
                command=command,
                owned=Mock(),
                save=Mock(),
            )
            telemetry = SimpleNamespace(case_paths=lambda: [fixture], verify=Mock())
            spec = importlib.util.spec_from_file_location(
                "tested_failed_lifecycle", SCRIPT.parent / "lifecycle.py"
            )
            lifecycle = importlib.util.module_from_spec(spec)
            with patch.dict(sys.modules, lab=control, telemetry=telemetry):
                spec.loader.exec_module(lifecycle)
            with self.assertRaisesRegex(RuntimeError, "Failed/incomplete"):
                lifecycle.stop()
            self.assertFalse(
                any(
                    "stop" in call.args or "down" in call.args
                    for call in command.call_args_list
                )
            )
            telemetry.verify.assert_not_called()
            control.save.assert_not_called()

    def test_short_seed_cannot_qualify_as_full_publication(self):
        from types import SimpleNamespace
        from unittest.mock import Mock
        import tempfile
        import json

        control = SimpleNamespace(
            **{
                name: Mock()
                for name in [
                    "ROOT",
                    "PROJECT",
                    "ROLES",
                    "ACTORS",
                    "DOCKER",
                    "command",
                    "owned",
                    "save",
                ]
            }
        )
        spec = importlib.util.spec_from_file_location(
            "tested_telemetry", SCRIPT.parent / "telemetry.py"
        )
        telemetry = importlib.util.module_from_spec(spec)
        with patch.dict(
            sys.modules,
            lab=control,
            application=SimpleNamespace(
                request=Mock(), login=Mock(), wait_ready=Mock()
            ),
        ):
            spec.loader.exec_module(telemetry)
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory).resolve()
            case = root / "results/cases" / ("a" * 32)
            case.mkdir(parents=True)
            telemetry.ROOT = root
            (case / "fixture.json").write_text(
                json.dumps(
                    {"requests": 10000, "metric_points": 100, "logs_per_request": 100}
                )
            )
            rows = [
                {
                    "signal": signal,
                    "completed": True,
                    "planned_items": count,
                    "emitted_items": count,
                }
                for signal, count in [
                    ("metrics", 10000),
                    ("logs", 10000),
                    ("traces", 100),
                ]
            ]
            (case / "incident-publisher.log").write_text(
                "\n".join(json.dumps(row) for row in rows) + "\n"
            )
            with self.assertRaisesRegex(RuntimeError, "Incomplete publication"):
                telemetry.publication_complete(case)


if __name__ == "__main__":
    unittest.main()
