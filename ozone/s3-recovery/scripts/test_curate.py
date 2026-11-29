import json
from pathlib import Path
import tempfile
import unittest

from curate import case_directories


class HistoricalCases(unittest.TestCase):
    def test_active_and_all_retired_failed_cases_survive(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            for location, run, passed in [
                ("cases", "run-3", True),
                ("retired/first/cases", "run-1", False),
                ("retired/second/cases", "run-2", True),
            ]:
                directory = root / location / run
                directory.mkdir(parents=True)
                (directory / "fixture.json").write_text("{}")
                (directory / "case-status.json").write_text(
                    json.dumps({"passed": passed})
                )
            cases = case_directories(root)
            self.assertEqual(set(cases), {"run-1", "run-2", "run-3"})
            self.assertFalse(
                json.loads((cases["run-1"] / "case-status.json").read_text())["passed"]
            )
            duplicate = root / "retired/third/cases/run-1"
            duplicate.mkdir(parents=True)
            (duplicate / "fixture.json").write_text("{}")
            with self.assertRaises(ValueError):
                case_directories(root)
