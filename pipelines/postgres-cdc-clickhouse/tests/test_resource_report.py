import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest


ROOT = Path(__file__).resolve().parents[1]


@unittest.skipUnless(
    os.environ.get("CDC_CHECK_RESOURCE_EVIDENCE") == "1",
    "run make check-resource-evidence for the native reporter",
)
class SharedResourceReport(unittest.TestCase):
    def test_local_bridge_reduces_saved_stream(self):
        script = ROOT / "scripts/resource_report.py"
        with tempfile.TemporaryDirectory() as temporary:
            stream = Path(temporary).resolve() / "resources.jsonl"
            header = {"type": "environment", "fixture": "test", "run_id": 1}
            rows = [header, {"type": "resources", "actors": []}]
            stream.write_text("".join(json.dumps(row) + "\n" for row in rows))
            report = json.loads(
                subprocess.check_output(
                    [sys.executable, script, stream], cwd=stream.parent, timeout=15
                )
            )
        self.assertEqual(report["environment"], header)
        self.assertEqual(report["evidence"], str(stream))
        self.assertEqual(report["actors"], [])
        self.assertEqual(report["sampled_aggregate_memory_mean_bytes"], 0.0)


if __name__ == "__main__":
    unittest.main()
