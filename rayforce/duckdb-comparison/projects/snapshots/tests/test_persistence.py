"""Persistence adapter confinement and pinned metadata negative controls."""

from pathlib import Path
import struct
import tempfile
import unittest
from unittest.mock import patch

import experiment
from persistence import (
    encoded_headers,
    run_probe,
    snapshot_sources,
    validate_snapshot_sources,
)


class PersistenceGates(unittest.TestCase):
    def test_database_paths_cannot_escape_the_owned_witness_mount(self):
        for path in [
            "/data/input.duckdb",
            "/verification/../outside",
            "/verification",
            "relative",
        ]:
            with self.subTest(path=path), self.assertRaises(ValueError):
                experiment.runtime_script("cpp", "duckdb", "plan", 1, path)
        with self.assertRaises(ValueError):
            experiment.runtime_script("cpp", "rayforce", "plan", 1, "/verification/db")
        command = experiment.runtime_script(
            "cpp", "duckdb", "plan", 1, "/verification/state.duckdb"
        )
        self.assertIn("/verification/state.duckdb", command)

    def test_encoded_metadata_rejects_wrong_row_count_and_generation(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            for table, columns, count in [
                ("trades", ["id", "customer", "symbol", "day", "qty", "price"], 2),
                ("customers", ["customer", "region", "factor"], 10000),
            ]:
                (root / table).mkdir()
                for column in columns:
                    header = bytearray(96)
                    header[17], header[18] = 2, 5
                    struct.pack_into("<q", header, 24, count)
                    header[32:36] = b"RENC"
                    (root / table / column).write_bytes(header)
            self.assertEqual(len(encoded_headers(root, 2)), 9)
            with self.assertRaisesRegex(RuntimeError, "column header"):
                encoded_headers(root, 3)
            path = root / "trades/id"
            header = bytearray(path.read_bytes())
            header[17] = 0
            path.write_bytes(header)
            with self.assertRaisesRegex(RuntimeError, "column header"):
                encoded_headers(root, 2)


class SnapshotSourceManifest(unittest.TestCase):
    def test_actual_imported_verifier_and_exact_eight_inputs_are_recorded(self):
        evidence = snapshot_sources()
        self.assertEqual(evidence["source_manifest_version"], 2)
        self.assertEqual(len(evidence["source_sha256"]), 8)
        self.assertEqual(evidence["body_verifier_source"], {
            "callable": "ingestion.verify_export",
            "path": "projects/ingestion/scripts/ingestion.py",
        })
        validate_snapshot_sources(evidence)
        validate_snapshot_sources({"source_sha256": {"historical": "unchanged"}})

    def test_changed_missing_or_unbound_verifier_is_rejected(self):
        for field in [
            "digest", "inventory", "binding", "missing_binding", "version", "float_version"
        ]:
            evidence = snapshot_sources()
            if field == "digest":
                evidence["source_sha256"]["projects/ingestion/scripts/ingestion.py"] = (
                    "0" * 64
                )
            elif field == "inventory":
                del evidence["source_sha256"]["projects/ingestion/scripts/ingestion.py"]
            elif field == "binding":
                evidence["body_verifier_source"]["path"] = "foreign.py"
            elif field == "missing_binding":
                del evidence["body_verifier_source"]
            elif field == "float_version":
                evidence["source_manifest_version"] = 2.0
            else:
                evidence["source_manifest_version"] = 3
            with self.subTest(field=field), self.assertRaisesRegex(RuntimeError, "changed"):
                validate_snapshot_sources(evidence)

    def test_preflight_receipt_is_retained_before_first_native_call(self):
        evidence = snapshot_sources()
        with tempfile.TemporaryDirectory() as directory:
            results = Path(directory) / "results"
            def interrupted(*args, **kwargs):
                receipts = list(results.glob("persistence/*/source-manifest.json"))
                self.assertEqual(len(receipts), 1)
                validate_snapshot_sources(evidence, receipts[0])
                raise RuntimeError("controlled native preflight interruption")
            with patch("persistence.bench.RESULTS", results), patch(
                "persistence.bench.capture", side_effect=interrupted
            ):
                with self.assertRaisesRegex(RuntimeError, "controlled native"):
                    run_probe()
            receipts = list(results.glob("persistence/*/source-manifest.json"))
            self.assertEqual(len(receipts), 1)
            receipts[0].write_text("{}")
            with self.assertRaisesRegex(RuntimeError, "receipt differs"):
                validate_snapshot_sources(evidence, receipts[0])
            borrowed = receipts[0].with_name("borrowed.json")
            receipts[0].rename(borrowed)
            receipts[0].symlink_to(borrowed)
            with self.assertRaisesRegex(RuntimeError, "receipt must be an owned file"):
                validate_snapshot_sources(evidence, receipts[0])

    def test_shadowed_import_fails_before_results_or_native_calls(self):
        with tempfile.TemporaryDirectory() as directory:
            results = Path(directory) / "absent-results"
            with patch("persistence.inspect.getsourcefile", return_value=__file__), patch(
                "persistence.bench.RESULTS", results
            ), patch("persistence.bench.capture") as capture:
                with self.assertRaisesRegex(RuntimeError, "unexpected source"):
                    run_probe()
                capture.assert_not_called()
                self.assertFalse(results.exists())


if __name__ == "__main__":
    unittest.main()
