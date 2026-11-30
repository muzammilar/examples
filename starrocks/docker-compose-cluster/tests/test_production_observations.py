import os
from pathlib import Path
import runpy
import sys
import unittest
from unittest.mock import patch

import production_observations as observations


class ComposePhaseReporter(unittest.TestCase):
    def test_local_reporter_is_available(self):
        self.assertEqual(len(observations.require_reporter()), 64)
        self.assertEqual(
            observations.BINARY.parents[3],
            Path(__file__).resolve().parents[1],
        )

    def test_faults_refuse_missing_reporter_before_docker(self):
        script = Path(observations.__file__).with_name("fault.py")
        for system in ("starrocks", "clickhouse"):
            for mode in ("process", "disk", "leader"):
                with (
                    self.subTest(system=system, mode=mode),
                    patch.object(sys, "argv", [str(script), system, mode]),
                    patch.dict(
                        os.environ, {"COMPOSE_PROJECT_NAME": "starrocks-orders"}
                    ),
                    patch.object(
                        observations, "BINARY", script.with_name("missing-reporter")
                    ),
                    patch(
                        "subprocess.run",
                        side_effect=AssertionError("unexpected command"),
                    ),
                    self.assertRaisesRegex(
                        RuntimeError, "make build-observation-report"
                    ),
                ):
                    runpy.run_path(str(script), run_name="__main__")


if __name__ == "__main__":
    unittest.main()
