"""Exercise the native deletion veto before any mocked Compose mutation."""

import importlib.util
import json
from pathlib import Path
import sys
import tempfile
from types import SimpleNamespace
import unittest
from unittest.mock import Mock, patch

ROOT = Path(__file__).absolute().parents[1]
sys.path.insert(0, str(ROOT / "scripts"))
import case_gate


class CaseGate(unittest.TestCase):
    def test_failed_realistic_case_prevents_any_backend_stop(self):
        with tempfile.TemporaryDirectory(dir=ROOT / ".build") as directory:
            root = Path(directory).resolve()
            case = root / "results/cases" / ("a" * 32)
            case.mkdir(parents=True)
            (case / "fixture.json").write_text("{}")
            (case / "status.json").write_text('{"passed":false}')
            command = Mock(return_value=SimpleNamespace(stdout=""))
            fake = SimpleNamespace(
                ROOT=root,
                ROLES=[],
                ACTORS=[],
                PROJECT="owned",
                DOCKER=[],
                command=command,
                owned=Mock(),
                save=Mock(),
            )
            telemetry = SimpleNamespace(
                case_paths=lambda: [case / "fixture.json"], verify=Mock()
            )
            spec = importlib.util.spec_from_file_location(
                "isolated_stop", ROOT / "scripts/lifecycle.py"
            )
            module = importlib.util.module_from_spec(spec)
            with patch.dict(sys.modules, lab=fake, telemetry=telemetry):
                spec.loader.exec_module(module)
                with self.assertRaisesRegex(RuntimeError, "Failed/incomplete"):
                    module.stop()
            self.assertEqual(
                [call.args for call in command.call_args_list], [("ps", "--quiet")]
            )
            fake.owned.assert_not_called()
            fake.save.assert_not_called()
            telemetry.verify.assert_not_called()

    def test_dangling_receipt_and_forged_preservation_do_not_authorize_delete(self):
        with tempfile.TemporaryDirectory(dir=ROOT / ".build") as directory:
            root = Path(directory).resolve()
            (root / "results").mkdir()
            receipt = root / "results/verified-down.json"
            receipt.symlink_to(root / "missing.json")
            with self.assertRaises(RuntimeError):
                case_gate.check(root, "destroy", current={})
            receipt.unlink()
            receipt.write_text(
                json.dumps(
                    {
                        "verified_for_destruction": "true",
                        "witnesses": {},
                        "containers": {},
                    }
                )
            )
            with self.assertRaises(RuntimeError):
                case_gate.check(root, "destroy", current={})

    def test_missing_case_tree_cannot_conceal_linked_results_parent(self):
        with tempfile.TemporaryDirectory(dir=ROOT / ".build") as directory:
            base = Path(directory).resolve()
            root = base / "owned"
            foreign = base / "foreign"
            root.mkdir()
            foreign.mkdir()
            (root / "results").symlink_to(foreign, target_is_directory=True)
            with self.assertRaises(RuntimeError):
                case_gate.check(root, "plan", kind="control", requests=100)
            self.assertEqual(list(foreign.iterdir()), [])

    def test_source_mismatch_refuses_before_the_case_gate_runs(self):
        before = case_gate.identity()
        with patch.object(
            case_gate.subprocess, "check_output", return_value="0" * 64
        ), patch.object(case_gate.subprocess, "run") as run:
            with self.assertRaisesRegex(RuntimeError, "stale"):
                case_gate.check(ROOT, "cases")
            run.assert_not_called()
        self.assertEqual(case_gate.identity(), before)
