"""Guard the native maintenance scope and the complete-body oracle."""

import json
import tempfile
import unittest
from pathlib import Path
from unittest.mock import Mock, patch

import duckdb_maintenance as maintenance
import duckdb_rejections as rejections
import duckdb_conflicts as conflicts


class NativeMaintenance(unittest.TestCase):
    def test_known_cli_identity_never_follows_a_reused_name(self):
        identifier, replacement = "a" * 64, "b" * 64
        sampler = Mock()
        sampler.close.return_value = ([], {})
        with (
            patch.object(
                maintenance.control, "call", return_value=replacement
            ) as call,
            patch.object(
                maintenance.control, "owned", side_effect=RuntimeError("original absent")
            ) as owned,
            patch.object(maintenance.control, "save"),
        ):
            errors = maintenance.finish_cli(
                Path("unused"),
                lambda: maintenance.inspect_cli(
                    "probe", "sha256:" + "c" * 64, identifier
                ),
                sampler,
                [],
            )
        owned.assert_called_once_with(identifier, "runner")
        call.assert_not_called()
        sampler.close.assert_called_once()
        self.assertEqual(len(errors), 1)
        self.assertIn("original absent", errors[0])

    def test_native_inspection_must_match_id_name_and_image(self):
        identifier, image = "a" * 64, "sha256:" + "c" * 64
        expected = {"Id": identifier, "Name": "/probe", "Image": image}
        for field, value in (
            ("Id", "b" * 64),
            ("Name", "/other"),
            ("Image", "sha256:" + "d" * 64),
        ):
            with self.subTest(field=field), patch.object(
                maintenance.control, "owned", return_value=expected | {field: value}
            ), self.assertRaisesRegex(RuntimeError, "immutable identity differs"):
                maintenance.inspect_cli("probe", image, identifier)
        with patch.object(maintenance.control, "owned", return_value=expected):
            self.assertEqual(
                maintenance.inspect_cli("probe", image, identifier), expected
            )

    def test_precreate_collision_does_not_authorize_actor_fencing(self):
        planned, sampler = Mock(), Mock()
        sampler.close.return_value = ([], {})
        with patch.object(maintenance.control, "save"), patch.object(
            maintenance.control, "call"
        ) as call:
            errors = maintenance.finish_cli(
                Path("unused"), planned, sampler, [], creation_attempted=False
            )
        self.assertEqual(errors, [])
        planned.assert_not_called()
        call.assert_not_called()
        sampler.close.assert_called_once()

    def test_unsealed_launch_lists_and_preserves_candidates_without_stopping(self):
        for observed in ([], ["a" * 64]):
            with (
                self.subTest(observed=observed),
                tempfile.TemporaryDirectory() as directory,
            ):
                root = Path(directory)
                sampler = Mock()
                sampler.close.return_value = ([], {})
                with (
                    patch.object(
                        maintenance.control, "call", return_value="\n".join(observed)
                    ) as call,
                    patch.object(maintenance.control, "owned") as owned,
                ):
                    errors = maintenance.finish_cli(
                        root,
                        lambda: maintenance.record_unsealed_launch(root, "probe"),
                        sampler,
                        [],
                    )
                call.assert_called_once_with(
                    [
                        "docker", "ps", "--all", "--no-trunc", "-q",
                        "--filter", "name=^/probe$",
                    ]
                )
                owned.assert_not_called()
                sampler.close.assert_called_once()
                self.assertEqual(
                    json.loads((root / "unsealed-launch.json").read_text()),
                    {"name": "probe", "observed_ids": observed},
                )
                if observed:
                    self.assertEqual(len(errors), 1)
                    self.assertIn("unsealed native maintenance launch", errors[0])
                else:
                    self.assertEqual(errors, [])

    def test_stale_rewrite_success_cannot_pass_a_conflict_rejection_test(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory).resolve()
            for name in ("seed", "append", "observer", "after", "replan", "rewrite"):
                (root / (name + "-exit.txt")).write_text("0\n")
            with self.assertRaisesRegex(
                RuntimeError, "unexpected native CLI outcome: rewrite"
            ):
                conflicts.verify(root, conflicts.ROWS)

    def test_rejection_requires_the_specific_native_error_not_just_exit_one(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory).resolve()
            (root / "seed-exit.txt").write_text("0\n")
            (root / "seed-stderr.log").write_text("")
            (root / "pending-write-exit.txt").write_text("1\n")
            (root / "pending-write-stderr.log").write_text("Connection refused")
            with self.assertRaisesRegex(RuntimeError, "wrong native rejection"):
                rejections.verify(root, 10)

    def test_changed_catalog_cannot_pass_as_an_expected_rejection(self):
        row = {
            "rows": 10,
            "unique_ids": 10,
            "first_id": 0,
            "last_id": 9,
            "amount_total_cents": 55,
            "invalid_bodies": 0,
        }
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory).resolve()
            pending = "has uncommitted changes in this transaction; commit them first"
            errors = {
                "pending-write": pending,
                "pending-schema": pending,
                "v3": "iceberg_rewrite_data_files does not yet support V3 tables",
            }
            for name in ("seed", *rejections.REJECTIONS, "verify"):
                (root / (name + "-exit.txt")).write_text("1" if name in errors else "0")
                (root / (name + "-stderr.log")).write_text(
                    "Not implemented Error: " + errors[name] if name in errors else ""
                )
            for phase in ("before", "after"):
                (root / (phase + "-rows.json")).write_text(json.dumps([row]))
                (root / (phase + "-catalog.json")).write_text(
                    json.dumps(
                        [
                            {
                                "metadata_location": phase,
                                "metadata": {"format-version": 2},
                            }
                        ]
                    )
                )
            with self.assertRaisesRegex(RuntimeError, "changed committed metadata"):
                rejections.verify(root, 10)

    def test_fencing_failure_does_not_skip_resource_shutdown(self):
        planned = Mock(side_effect=OSError("runtime unavailable"))
        sampler = Mock()
        sampler.close.return_value = ([], {})
        with patch.object(maintenance.control, "save") as save:
            errors = maintenance.finish_cli(Path("unused"), planned, sampler, [])
        sampler.close.assert_called_once()
        save.assert_called_once()
        self.assertEqual(len(errors), 1)
        self.assertIn("fencing", errors[0])

    def test_all_cleanup_failures_are_retained_and_survivors_still_checked(self):
        planned = Mock(side_effect=OSError("inspection failed"))
        sampler = Mock()
        sampler.close.side_effect = RuntimeError("sampler failed")
        with patch.object(
            maintenance.control, "owned", side_effect=OSError("survivor unknown")
        ) as owned:
            errors = maintenance.finish_cli(
                Path("unused"), planned, sampler, [{"Id": "backend"}]
            )
        self.assertEqual(len(errors), 3)
        sampler.close.assert_called_once()
        owned.assert_called_once_with("backend")
        self.assertIn("resources", errors[1])
        self.assertIn("survivor", errors[2])

    def test_parquet_case_does_not_hide_deleted_or_duplicated_files(self):
        entry = {
            "status": "ADDED",
            "content": "DATA",
            "manifest_content": "DATA",
            "file_format": "parquet",
            "file_path": "s3://warehouse/lab/data/a.parquet",
        }
        self.assertEqual(maintenance.live_files([entry]), [entry])
        self.assertEqual(
            len(maintenance.live_files([entry | {"file_format": "PARQUET"}])), 1
        )
        self.assertEqual(
            maintenance.live_files([entry, entry | {"status": "DELETED"}]), [entry]
        )
        with self.assertRaises(RuntimeError):
            maintenance.live_files([entry, entry])
        for bad in (
            {"status": "UNKNOWN"},
            {"content": "POSITION_DELETES"},
            {"file_format": "ORC"},
        ):
            with self.subTest(bad=bad), self.assertRaises(RuntimeError):
                maintenance.live_files([entry | bad])

    def test_wrong_body_is_rejected_even_when_counts_and_sums_match(self):
        value = {
            "rows": 10000,
            "unique_ids": 10000,
            "first_id": 0,
            "last_id": 9999,
            "amount_total_cents": 50005000,
            "invalid_bodies": 0,
        }
        maintenance.check_rows(value, 10000)
        with self.assertRaises(RuntimeError):
            maintenance.check_rows(value | {"invalid_bodies": 1}, 10000)

    def test_duplicate_or_missing_identity_cannot_hide_behind_valid_body_flags(self):
        value = {
            "rows": 10000,
            "unique_ids": 9999,
            "first_id": 0,
            "last_id": 9999,
            "amount_total_cents": 50005000,
            "invalid_bodies": 0,
        }
        with self.assertRaises(RuntimeError):
            maintenance.check_rows(value, 10000)

    def test_body_query_keeps_composable_sources_for_other_connectors(self):
        for source in (
            "evaluated",
            "read('http://clickhouse:8123/?query=SELECT%20event_id', format='JSONEachRow')",
            "iceberg_scan('s3://warehouse/metadata.json')",
        ):
            with self.subTest(source=source), patch.object(
                maintenance, "native_oracle", side_effect=AssertionError("generic renderer is Python")
            ):
                sql = maintenance.oracle_query(source, 2000000, 10000)
                self.assertTrue(sql.endswith("FROM " + source))
                self.assertIn("event_id >= 2000000 OR customer_id != event_id % 10000", sql)
                self.assertIn("payload_sha256 != sha256(CAST(event_id AS VARCHAR))", sql)

    def test_non_owned_identifiers_and_unbounded_counts_fail_before_runtime(self):
        for table, rows, customers, batch in [
            ("events", 2000000, 10000, 100000),
            (
                "duck_compact_" + "a" * 32 + "; DROP SCHEMA lake.lab",
                2000000,
                10000,
                100000,
            ),
            ("duck_compact_" + "a" * 32, 2000000, 0, 100000),
            ("duck_compact_" + "a" * 32, 2000000, 10000, 2000000),
            ("duck_compact_" + "a" * 32, 10000001, 10000, 100000),
        ]:
            with self.subTest(table=table, rows=rows), self.assertRaises(ValueError):
                maintenance.program(table, rows, customers, batch)


if __name__ == "__main__":
    unittest.main()
