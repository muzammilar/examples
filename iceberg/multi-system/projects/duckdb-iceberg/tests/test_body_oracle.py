"""Offline body/version oracle controls; synthetic artifacts and no database."""
import importlib.util
import hashlib
import sys
from types import SimpleNamespace
import json
from pathlib import Path
import tempfile
import unittest
from unittest.mock import patch

import body_oracle as oracle


def body(rows=10):
    return {"rows": rows, "unique_ids": rows, "first_id": 0,
            "last_id": rows - 1, "amount_total_cents": rows * (rows + 1) // 2,
            "invalid_bodies": 0}


def artifacts(root):
    def save(name, value):
        (root / (name + ".json")).write_text(json.dumps(value))
    for stage in ("before", "rolled-back", "committed", "noop", "negative-rolled-back"):
        save(stage + "-rows", [body()])
        save(stage + "-catalog", [{"metadata": {
            "current-snapshot-id": 9007199254740993 if stage in ("before", "rolled-back") else 9007199254740995,
            "table-uuid": "68d62776-a759-43ab-aa7c-13f624f49521", "format-version": 2,
        }}])
    for name in ("inside-transaction", "retained-snapshot"):
        save(name + "-rows", [body()])
    save("negative-body-rows", [body() | {"invalid_bodies": 1}])
    for stage, count in (("before", 2), ("committed", 1)):
        save(stage + "-files", [{"status": "ADDED", "content": "DATA",
             "manifest_content": "DATA", "file_format": "PARQUET",
             "file_path": f"s3://warehouse/{stage}/{i}.parquet", "record_count": 10 // count}
            for i in range(count)])
        save(stage + "-parquet", [{"rows": 10}])
        save(stage + "-compression", [{"compressed_bytes": 500, "uncompressed_bytes": 1000}])
    rewrite = {"rewritten_data_files_count": 2, "added_data_files_count": 1,
               "rewritten_bytes_count": 1000, "failed_data_files_count": 0,
               "removed_delete_files_count": 0}
    values = [[rewrite], [], [rewrite], [], [{key: 0 for key in rewrite}]]
    (root / "cli-stdout.jsonstream").write_text("\n".join(json.dumps(v) for v in values))
    save("native", [{"engine": "v2.0.1"}])
    save("extensions", [{"extension_name": name, "extension_version": version, "loaded": True}
         for name, version in (("avro", "4176191c96"), ("httpfs", "f71cfdb4bf"), ("iceberg", "f979b5b28a"))])
    for stage in ("rollback", "committed", "noop"):
        save(stage + "-profile", {"query": {"total_time": 1.25}})


class BodyOracle(unittest.TestCase):
    def test_maintenance_plan_exact_sql_and_partial_final_batch(self):
        sql = oracle.evaluate("maintenance-plan", table="duck_compact_" + "a" * 32,
                              rows=11, customers=3, batch=2)
        self.assertEqual(hashlib.sha256(sql.encode()).hexdigest(),
                         "17a67395b45045cb01fcaac3f8a40faccf0fb33ab8d2ed7cdc16b78d9f04ec9d")
        self.assertIn("FROM range(10,11) t(i);", sql)
        self.assertIn("CAST(getvariable('old_snapshot') AS UBIGINT)", sql)
        self.assertEqual(sql.count("wrong-body-control"), 1)

    def test_maintenance_plan_rejects_untyped_or_unsafe_inputs(self):
        request = dict(table="duck_compact_" + "a" * 32, rows=10, customers=3, batch=2)
        for name, values in {
            "table": [None, 1, "events", "duck_compact_" + "A" * 32,
                      "duck_compact_" + "a" * 32 + "; DROP SCHEMA lake.lab"],
            "rows": [True, 10.0, "10", -1, 0, 10000001, 2**64],
            "customers": [False, 3.0, "3", -1, 0, 11],
            "batch": [True, 2.0, "2", -1, 0, 3, 2**64-1],
        }.items():
            for value in values:
                with self.subTest(name=name, value=value), self.assertRaises(RuntimeError):
                    oracle.evaluate("maintenance-plan", **(request | {name: value}))
        for missing in request:
            with self.subTest(missing=missing), self.assertRaises(RuntimeError):
                oracle.evaluate("maintenance-plan", **{k: v for k, v in request.items() if k != missing})

    def test_exact_body_and_typed_mismatch_are_distinct_from_bad_evidence(self):
        self.assertIsNone(oracle.evaluate("check-rows", rows=10, value=body()))
        for change in ({"invalid_bodies": 1}, {"unique_ids": 9}, {"amount_total_cents": 54}):
            with self.subTest(change=change), self.assertRaises(oracle.BodyMismatchError):
                oracle.evaluate("check-rows", rows=10, value=body() | change)
        for value in (body() | {"rows": 10.0}, body() | {"rows": True}, {"rows": 10},
                      body() | {"rows": 0, "first_id": None, "last_id": None,
                                "amount_total_cents": None}):
            with self.subTest(value=value), self.assertRaises(oracle.BodyMismatchError):
                oracle.evaluate("check-rows", rows=10, value=value)
        for value in ([], "invalid row", None):
            with self.assertRaises(RuntimeError) as error:
                oracle.evaluate("check-rows", rows=10, value=value)
            self.assertNotIsInstance(error.exception, oracle.BodyMismatchError)

    def test_zero_row_null_aggregate_preserves_all_scanner_failure_phases(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory).resolve()
            for threads in (1, 2):
                for stage in ("local", "stream", "stored"):
                    value = body()
                    if threads == 1 and stage == "local":
                        value = {"rows": 0, "unique_ids": 0, "first_id": None,
                                 "last_id": None, "amount_total_cents": None,
                                 "invalid_bodies": 0}
                    (root / f"{stage}-{threads}.json").write_text(json.dumps([value]))
                (root / f"flags-{threads}.json").write_text(json.dumps([
                    {"rows": 10, "ingress_bad_rows": 0, "null_flags": 0}
                ]))
            maintenance = SimpleNamespace(
                single=lambda path, name: json.loads((path / (name + ".json")).read_text())[0],
                check_rows=lambda value, rows: oracle.evaluate("check-rows", value=value, rows=rows),
                BodyMismatchError=oracle.BodyMismatchError,
            )
            control = SimpleNamespace(save=lambda path, value: path.write_text(json.dumps(value)))
            scanner = Path(__file__).resolve().parents[2] / "duckdb-clickhouse/clickhouse-scanner/scripts/connector_read_isolation.py"
            with patch.dict(sys.modules, {"duckdb_maintenance": maintenance,
                                          "duckdb_clickhouse": SimpleNamespace(),
                                          "recovery_control": control}):
                spec = importlib.util.spec_from_file_location("scanner_body_control", scanner)
                module = importlib.util.module_from_spec(spec)
                spec.loader.exec_module(module)
                with self.assertRaisesRegex(RuntimeError, "wrong-answer isolation failed"):
                    module.verify_read(root, 10)
            saved = json.loads((root / "isolation-checks.json").read_text())
            self.assertEqual(saved["failed_stages"], ["local-1"])
            self.assertEqual(len(saved["checks"]), 8)
            self.assertIsNone(saved["checks"]["local-1"]["first_id"])

    def test_stale_or_missing_reporter_is_not_body_mismatch(self):
        with patch.object(oracle, "identity", return_value=("0" * 64, "pinned")):
            with self.assertRaisesRegex(RuntimeError, "stale") as error:
                oracle.evaluate("check-rows", rows=10, value=body())
            self.assertNotIsInstance(error.exception, oracle.BodyMismatchError)
        with tempfile.TemporaryDirectory() as directory:
            with patch.object(oracle, "BINARY", Path(directory) / "missing"):
                with self.assertRaises(RuntimeError) as error:
                    oracle.evaluate("check-rows", rows=10, value=body())
                self.assertNotIsInstance(error.exception, oracle.BodyMismatchError)

    def test_complete_native_maintenance_and_large_exact_snapshots(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory).resolve()
            artifacts(root)
            result = oracle.evaluate("verify", root=str(root), rows=10)
            self.assertEqual(result["snapshots"]["before"], 9007199254740993)
            self.assertEqual(result["storage"]["before"]["files"], 2)
            self.assertEqual(result["storage"]["committed"]["files"], 1)
            self.assertEqual(result["storage"]["committed"]["encoded_chunk_compression_ratio"], 2.0)

    def test_native_negative_cases_cannot_pass_the_fixture(self):
        for name in ("rounded-snapshot", "empty-table", "wrong-version", "wrong-extension",
                     "missing-noop-counters", "noop-rewrite", "wrong-body", "linked-evidence",
                     "missing-evidence", "truncated-json-stream", "object-for-array"):
            with self.subTest(name=name), tempfile.TemporaryDirectory() as directory:
                root = Path(directory).resolve()
                artifacts(root)
                if name in ("rounded-snapshot", "empty-table"):
                    path = root / "rolled-back-catalog.json"
                    value = json.loads(path.read_text())
                    if name == "rounded-snapshot": value[0]["metadata"]["current-snapshot-id"] = 9007199254740992.0
                    else:
                        for catalog in root.glob("*-catalog.json"):
                            rows = json.loads(catalog.read_text())
                            rows[0]["metadata"]["table-uuid"] = ""
                            catalog.write_text(json.dumps(rows))
                    if name == "rounded-snapshot": path.write_text(json.dumps(value))
                elif name == "wrong-version":
                    (root / "native.json").write_text('[{"engine":"v1.5.5"}]')
                elif name == "wrong-extension":
                    path = root / "extensions.json"
                    value = json.loads(path.read_text()); value[0]["loaded"] = False
                    path.write_text(json.dumps(value))
                elif name in ("missing-noop-counters", "noop-rewrite", "truncated-json-stream"):
                    path = root / "cli-stdout.jsonstream"
                    values = [json.loads(line) for line in path.read_text().splitlines()]
                    if name == "missing-noop-counters": values[-1] = [{"rewritten_data_files_count": 0}]
                    if name == "noop-rewrite": values[-1][0]["added_data_files_count"] = 1
                    text = "\n".join(json.dumps(v) for v in values)
                    path.write_text(text + ("\n[" if name == "truncated-json-stream" else ""))
                elif name == "wrong-body":
                    (root / "committed-rows.json").write_text(json.dumps([body() | {"invalid_bodies": 1}]))
                elif name == "linked-evidence":
                    (root / "before-rows.json").unlink()
                    (root / "before-rows.json").symlink_to(root / "committed-rows.json")
                elif name == "missing-evidence":
                    (root / "retained-snapshot-rows.json").unlink()
                else:
                    path = root / "before-files.json"
                    value = json.loads(path.read_text())
                    path.write_text(json.dumps({str(i): v for i, v in enumerate(value)}))
                expected = {
                    "rounded-snapshot": "expected nonnegative integral evidence counter",
                    "empty-table": "empty native table identity",
                    "wrong-version": "unexpected actual CLI engine",
                    "wrong-extension": "loaded native extensions differ",
                    "missing-noop-counters": "incomplete native no-op rewrite counters",
                    "noop-rewrite": "repeated maintenance unexpectedly rewrote files",
                    "wrong-body": "complete deterministic body oracle failed",
                    "linked-evidence": "linked maintenance evidence",
                    "missing-evidence": "missing/non-regular maintenance evidence",
                    "truncated-json-stream": "parse_error",
                    "object-for-array": "expected manifest entry array",
                }
                with self.assertRaisesRegex(RuntimeError, expected[name]):
                    oracle.evaluate("verify", root=str(root), rows=10)

    def test_conflict_binds_native_error_to_wide_snapshot_ids_and_acks(self):
        before, appended, replanned = (
            9007199254740993,
            9007199254740995,
            9007199254740997,
        )
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory).resolve()
            for name in ("seed", "append", "observer", "after", "replan", "rewrite"):
                (root / (name + "-exit.txt")).write_text(
                    "1\n" if name == "rewrite" else "0\n"
                )
            for name, size in (("rewrite", 2), ("replan", 3)):
                counters = {
                    "rewritten_data_files_count": size,
                    "added_data_files_count": 1,
                    "failed_data_files_count": 0,
                    "removed_delete_files_count": 0,
                    "rewritten_bytes_count": 1000,
                }
                (root / (name + "-stdout.log")).write_text(
                    "[]\n" + json.dumps([counters])
                )
            for name, snap, rows in (
                ("before", before, 4),
                ("staged", before, 4),
                ("appended", appended, 6),
                ("observer", appended, 6),
                ("after-conflict", appended, 6),
                ("replanned", replanned, 6),
            ):
                metadata = {
                    "table-uuid": "owned-table",
                    "format-version": 2,
                    "current-snapshot-id": snap,
                    "snapshots": [{"snapshot-id": snap}],
                }
                (root / (name + "-catalog.json")).write_text(
                    json.dumps([{"metadata": metadata}])
                )
                (root / (name + "-rows.json")).write_text(json.dumps([body(rows)]))
            for name, low, high in (("0", 0, 2), ("2", 2, 4), ("append", 4, 6)):
                (root / f"ack-{name}.json").write_text(
                    json.dumps([{"first_id": low, "end_id": high}])
                )
            error = root / "rewrite-stderr.log"
            conflict = f'Conflict_409 branch "main" has changed: expected id {before}, found {appended}'
            error.write_text(conflict + "\n")
            args = {"root": str(root), "rows": 6, "seed_rows": 4, "append_rows": 2}
            result = oracle.evaluate("verify-conflicts", **args)
            self.assertEqual(result["snapshots"]["appended"], appended)
            self.assertEqual(result["acknowledged_append_rows"], 2)
            error.write_text(conflict + "1\n")
            with self.assertRaisesRegex(RuntimeError, "actual competing snapshots"):
                oracle.evaluate("verify-conflicts", **args)
            error.write_text(conflict)
            observer = root / "observer-catalog.json"
            original = observer.read_text()
            rounded = json.loads(original)
            rounded[0]["metadata"]["snapshots"][0]["snapshot-id"] = float(appended)
            observer.write_text(json.dumps(rounded))
            with self.assertRaisesRegex(
                RuntimeError, "changed the append's published state"
            ):
                oracle.evaluate("verify-conflicts", **args)
            observer.write_text(original)
            (root / "ack-append.json").write_text('[{"first_id":4,"end_id":5}]')
            with self.assertRaisesRegex(RuntimeError, "acknowledged append interval"):
                oracle.evaluate("verify-conflicts", **args)

    def test_rejections_require_native_errors_and_complete_rollback_evidence(self):
        pending = "has uncommitted changes in this transaction; commit them first"
        rejection = {
            "pending-write": pending,
            "pending-schema": pending,
            "v3": "iceberg_rewrite_data_files does not yet support V3 tables",
        }
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory).resolve()
            for name in ("seed", *rejection, "verify"):
                (root / f"{name}-exit.txt").write_text(
                    "1" if name in rejection else "0"
                )
                (root / f"{name}-stderr.log").write_text(
                    "Not implemented Error: " + rejection[name]
                    if name in rejection
                    else ""
                )
            for phase in ("before", "after"):
                (root / f"{phase}-rows.json").write_text(json.dumps([body()]))
                for prefix, version in (("", 2), ("v3-", 3)):
                    (root / f"{prefix}{phase}-catalog.json").write_text(
                        json.dumps([{"metadata": {"format-version": version}}])
                    )
            (root / "v3-after-rows.json").write_text('[{"rows":0}]')
            schema = root / "after-schema.json"
            schema.write_text(
                json.dumps(
                    [
                        {"column_name": name, "data_type": kind}
                        for name, kind in (
                            ("event_id", "BIGINT"),
                            ("customer_id", "INTEGER"),
                            ("amount_cents", "BIGINT"),
                            ("payload_sha256", "VARCHAR"),
                        )
                    ]
                )
            )
            args = {"root": str(root), "rows": 10}
            result = oracle.evaluate("verify-rejections", **args)
            self.assertEqual(result["expected_rejections"], list(rejection))
            self.assertTrue(result["pending_data_and_schema_rolled_back"])
            status = root / "pending-schema-exit.txt"
            status.write_text("0")
            with self.assertRaisesRegex(
                RuntimeError, "native CLI outcome: pending-schema"
            ):
                oracle.evaluate("verify-rejections", **args)
            status.write_text("1")
            stderr = root / "pending-schema-stderr.log"
            original = stderr.read_text()
            stderr.write_text("Not implemented Error: unrelated\n" + pending)
            with self.assertRaisesRegex(
                RuntimeError, "wrong native rejection: pending-schema"
            ):
                oracle.evaluate("verify-rejections", **args)
            stderr.write_text(original)
            schema.write_bytes(schema.read_bytes() + b"\x00ignored")
            with self.assertRaisesRegex(RuntimeError, "raw NUL byte"):
                oracle.evaluate("verify-rejections", **args)

    def test_authority_requires_exact_unique_committed_snapshot_and_file_count(self):
        committed = 9007199254740995
        snap = {
            "snapshot-id": committed,
            "summary": {"operation": "replace", "total-data-files": "2"},
        }
        metadata = {
            "table-uuid": "owned-table",
            "format-version": 2,
            "current-snapshot-id": committed,
            "snapshots": [snap],
        }
        location = "s3://warehouse/table/metadata/v2.metadata.json"
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory).resolve()
            (root / "before-catalog.json").write_text(
                '[{"metadata":{"table-uuid":"owned-table"}}]'
            )
            receipt = root / "authoritative-catalog.json"
            args = {"root": str(root), "snapshot": committed, "files": 2}
            receipt.write_text(
                json.dumps({"metadata-location": location, "metadata": metadata})
            )
            self.assertEqual(
                oracle.evaluate("verify-authority", **args),
                {
                    "table_uuid": "owned-table",
                    "snapshot_id": committed,
                    "metadata_location": location,
                },
            )
            for delta, message in (
                ({"snapshots": [snap, snap]}, "duplicate current snapshots"),
                ({"current-snapshot-id": float(committed)}, "nonnegative integral"),
                (
                    {"table-uuid": "other-table"},
                    "differs from the native rewrite proof",
                ),
            ):
                with self.subTest(delta=delta):
                    receipt.write_text(
                        json.dumps(
                            {
                                "metadata-location": location,
                                "metadata": metadata | delta,
                            }
                        )
                    )
                    with self.assertRaisesRegex(RuntimeError, message):
                        oracle.evaluate("verify-authority", **args)
            bad = snap | {
                "summary": {"operation": "replace", "total-data-files": "2extra"}
            }
            receipt.write_text(
                json.dumps(
                    {
                        "metadata-location": location,
                        "metadata": metadata | {"snapshots": [bad]},
                    }
                )
            )
            with self.assertRaisesRegex(
                RuntimeError, "invalid native catalog file count"
            ):
                oracle.evaluate("verify-authority", **args)
