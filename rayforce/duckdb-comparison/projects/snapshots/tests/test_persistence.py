"""Persistence adapter confinement and pinned metadata negative controls."""

from pathlib import Path
import struct
import tempfile
import unittest
from unittest.mock import patch

import experiment
import header_oracle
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
            root = Path(directory).resolve()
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
            with patch("persistence.bench.ROOT", root):
                self.assertEqual(len(encoded_headers(root, 2)), 9)
            with patch("persistence.bench.ROOT", root), self.assertRaisesRegex(RuntimeError, "column header"):
                encoded_headers(root, 3)
            path = root / "trades/id"
            header = bytearray(path.read_bytes())
            header[17] = 0
            path.write_bytes(header)
            with patch("persistence.bench.ROOT", root), self.assertRaisesRegex(RuntimeError, "column header"):
                encoded_headers(root, 2)


    def test_physical_header_bad_types_magic_links_and_truncation_reject(self):
        for mutation in ("truncated", "type", "magic", "negative-count", "link"):
            with self.subTest(mutation=mutation), tempfile.TemporaryDirectory() as directory:
                root = Path(directory).resolve()
                for table, columns, count in (
                    ("trades", ("id", "customer", "symbol", "day", "qty", "price"), 2),
                    ("customers", ("customer", "region", "factor"), 10000),
                ):
                    (root / table).mkdir()
                    for column in columns:
                        header = bytearray(96)
                        header[17], header[18] = 2, 5
                        struct.pack_into("<q", header, 24, count)
                        header[32:36] = b"RENC"
                        (root / table / column).write_bytes(header)
                path = root / "trades/id"
                header = bytearray(path.read_bytes())
                if mutation == "truncated": header = header[:95]
                elif mutation == "type": header[18] = 4
                elif mutation == "magic": header[32] = 0
                elif mutation == "negative-count": struct.pack_into("<q", header, 24, -2)
                if mutation == "link":
                    path.unlink()
                    path.symlink_to(root / "trades/customer")
                else: path.write_bytes(header)
                with patch("persistence.bench.ROOT", root), self.assertRaisesRegex(RuntimeError, "column header|owned, regular"):
                    encoded_headers(root, 2)

    def test_frozen_header_binary_identity_is_checked_before_execution(self):
        expected = header_oracle.identity()
        different = expected | {"binary_sha256": "0" * 64}
        with patch.object(header_oracle, "identity", return_value=different), patch(
            "header_oracle.subprocess.run"
        ) as run:
            with self.assertRaisesRegex(RuntimeError, "frozen preflight"):
                header_oracle.check(experiment.ROOT, experiment.RESULTS, 2, expected)
            run.assert_not_called()

    def test_preserved_verifier_is_exact_and_replacement_refuses_before_execution(self):
        expected = header_oracle.identity()
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory).resolve()
            program = header_oracle.preserve(root, expected)
            self.assertEqual(header_oracle.digest(program), expected["binary_sha256"])
            self.assertEqual(header_oracle.identity(program), expected)
            program.chmod(0o600)
            program.write_bytes(b"replaced verifier")
            with patch("header_oracle.subprocess.check_output") as query, patch(
                "header_oracle.subprocess.run"
            ) as run:
                with self.assertRaisesRegex(RuntimeError, "frozen preflight"):
                    header_oracle.check(root, root, 2, expected, program)
                query.assert_not_called()
                run.assert_not_called()

    def test_missing_physical_checker_refuses_before_results_or_runtime(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory).resolve()
            results = root / "absent-results"
            with patch.object(header_oracle, "BINARY", root / "missing"), patch(
                "persistence.bench.RESULTS", results
            ), patch("persistence.bench.capture") as capture:
                with self.assertRaisesRegex(RuntimeError, "native-report-build"):
                    run_probe()
                capture.assert_not_called()
                self.assertFalse(results.exists())


class SnapshotSourceManifest(unittest.TestCase):
    def test_imported_body_and_physical_verifiers_are_bound_to_exact_thirteen_inputs(self):
        evidence = snapshot_sources()
        self.assertEqual(evidence["source_manifest_version"], 3)
        self.assertEqual(len(evidence["source_sha256"]), 13)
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
                evidence["source_manifest_version"] = 3.0
            else:
                evidence["source_manifest_version"] = 4
            with self.subTest(field=field), self.assertRaisesRegex(RuntimeError, "changed"):
                validate_snapshot_sources(evidence)

    def test_version_three_physical_binding_and_native_sources_are_required(self):
        for mutation in ("binary", "source", "program", "missing", "source-file"):
            evidence = snapshot_sources()
            if mutation == "missing": del evidence["physical_header_verifier"]
            elif mutation == "source-file":
                del evidence["source_sha256"]["projects/snapshots/persistence-report/report.cpp"]
            else:
                key = {"binary": "binary_sha256", "source": "build_input_sha256", "program": "program"}[mutation]
                evidence["physical_header_verifier"][key] = "different"
            with self.subTest(mutation=mutation), self.assertRaisesRegex(RuntimeError, "changed"):
                validate_snapshot_sources(evidence)
        evidence = snapshot_sources()
        evidence["source_manifest_version"] = 2
        del evidence["physical_header_verifier"]
        evidence["source_sha256"] = {k: v for k, v in evidence["source_sha256"].items()
                                    if k != "projects/snapshots/scripts/header_oracle.py"
                                    and not k.startswith("projects/snapshots/persistence-report/")}
        validate_snapshot_sources(evidence)

    def test_preflight_receipt_is_retained_before_first_native_call(self):
        evidence = snapshot_sources()
        with tempfile.TemporaryDirectory() as directory:
            results = Path(directory).resolve() / "results"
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
            results = Path(directory).resolve() / "absent-results"
            with patch("persistence.inspect.getsourcefile", return_value=__file__), patch(
                "persistence.bench.RESULTS", results
            ), patch("persistence.bench.capture") as capture:
                with self.assertRaisesRegex(RuntimeError, "unexpected source"):
                    run_probe()
                capture.assert_not_called()
                self.assertFalse(results.exists())


if __name__ == "__main__":
    unittest.main()
