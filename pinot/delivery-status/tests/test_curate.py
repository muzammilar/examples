import json
from pathlib import Path
import tempfile
import unittest
from unittest.mock import patch

from scripts import curate


class ReaderReport(unittest.TestCase):
    def test_sweeps_count_attempts_and_separate_historical_query_latency(self):
        with tempfile.TemporaryDirectory() as root:
            path = Path(root) / "live-reader.jsonl"
            paged = {"readback_method": "primary-key-range-sweep"}
            rows = [
                {"result": "ok", "query_ns": 900, "lagging_entities": 4},
                {
                    **paged,
                    "result": "ok",
                    "sweep_ns": 100,
                    "broker_requests": 3,
                    "readback_pages": 3,
                    "lagging_entities": 1,
                },
                {
                    **paged,
                    "result": "fail",
                    "sweep_ns": 200,
                    "broker_requests": 2,
                    "readback_pages": 1,
                    "error": "native timeout",
                },
            ]
            path.write_text("".join(json.dumps(row) + "\n" for row in rows))
            methods = curate.reader_summary(path)["by_readback_method"]

        old, new = methods["historical-single-query"], methods["primary-key-range-sweep"]
        self.assertEqual(old["queries"], 1)
        self.assertEqual(old["query_latency_ns"]["max"], 900)
        self.assertNotIn("queries", new)
        self.assertEqual(new["sweeps"], 2)
        self.assertEqual(new["broker_requests"], 5)
        self.assertEqual(new["fail"], 1)
        self.assertEqual(new["sweep_latency_ns"]["max"], 200)

    def test_report_rejects_successful_sweep_with_unverified_page(self):
        with tempfile.TemporaryDirectory() as root:
            path = Path(root) / "live-reader.jsonl"
            path.write_text(json.dumps({
                "readback_method": "primary-key-range-sweep",
                "result": "ok",
                "sweep_ns": 100,
                "broker_requests": 3,
                "readback_pages": 2,
            }) + "\n")
            with self.assertRaisesRegex(ValueError, "request/page counts"):
                curate.reader_summary(path)

    def test_report_preserves_historical_snapshot(self):
        with tempfile.TemporaryDirectory() as temp:
            root = Path(temp)
            old = root / "reports/QUALIFICATION.json"
            old.parent.mkdir()
            old.write_bytes(b'{"historical":true}\n')
            (root / ".build").mkdir()
            (root / ".build/image-source.sha256").write_text("fixture\n")
            (root / "results/builds").mkdir(parents=True)
            for name in ("environment-storage.log", "segment-metadata.log"):
                (root / "results/builds" / name).touch()
            with patch.object(curate, "ROOT", root):
                curate.main()
            self.assertEqual(old.read_bytes(), b'{"historical":true}\n')
            output = json.loads((root / "results/current-report.json").read_text())
            self.assertEqual(output["image_source_sha256"], "fixture\n")


if __name__ == "__main__":
    unittest.main()
