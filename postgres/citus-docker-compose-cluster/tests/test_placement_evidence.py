"""Offline placement/SQL/copy admission. SQL inventories are explicit projections."""

import copy
import json
from pathlib import Path
import runpy
import subprocess
import sys
import tempfile
import unittest
from unittest.mock import patch

import control
import placement_evidence


def placements(workers=3):
    return [
        dict(
            orders=1000 + i,
            customers=2000 + i,
            profiles=3000 + i,
            group=i % workers + 1,
        )
        for i in range(30)
    ]


def full_report(workers=3):
    rows = placements(workers)
    metadata = sorted(
        [
            [r[key], r["group"], 1]
            for r in rows
            for key in ("orders", "customers", "profiles")
        ]
    )

    def body(group):
        return {
            "expected_group": group,
            "missing_acknowledged": 0,
            "wrong_values": 0,
            "wrong_shard": 0,
            "unexpected_rows": 0,
            "duplicate_ids": 0,
            "partial_transactions": 0,
            "committed_without_ack": 7,
            "profiles_without_ack": 2,
        }

    return {
        "at": "2026-11-30T00:00:00Z",
        "native": {str(i): {} for i in range(workers + 1)},
        "placements": rows,
        "coordinator_metadata": {f"s0n{i}": copy.deepcopy(metadata) for i in range(3)},
        "copies": {
            "router": body(-1),
            **{f"s{g}n{r}": body(g) for g in range(1, workers + 1) for r in range(3)},
        },
    }


class PlacementEvidence(unittest.TestCase):
    def setUp(self):
        reset = patch.object(placement_evidence, "_checker", None)
        reset.start()
        self.addCleanup(reset.stop)
        self.audit = placement_evidence.audit()

    def test_rebalance_completion_binds_returned_job(self):
        job = self.audit.check("rebalance-id", reply=str(2**63 - 1))
        self.assertEqual(job, 2**63 - 1)
        completed = {
            "job_id": job,
            "state": "finished",
            "job_type": "rebalance",
            "started_at": "start",
            "finished_at": "finish",
        }
        self.assertTrue(
            self.audit.check("rebalance-finished", job=job, status=[completed])
        )
        for value in ("", "0", "1.0", str(2**63), "1; SELECT 2"):
            with self.subTest(value=value), self.assertRaisesRegex(
                RuntimeError, "positive rebalance"
            ):
                self.audit.check("rebalance-id", reply=value)
        for change in (
            {"job_id": 1},
            {"job_id": float(job)},
            {"state": "running"},
            {"job_type": "other"},
            {"finished_at": None},
        ):
            with self.subTest(change=change), self.assertRaises(RuntimeError):
                self.audit.check(
                    "rebalance-finished", job=job, status=[completed | change]
                )

    def test_scaling_conserves_each_colocation_group_identity(self):
        before, after = placements(3), list(reversed(placements(5)))
        self.assertTrue(
            self.audit.check(
                "scale-placements", direction="scale-out", before=before, after=after
            )
        )
        self.assertTrue(
            self.audit.check(
                "scale-placements", direction="scale-in", before=after, after=before
            )
        )
        first, second = after[:2]
        first["profiles"], second["profiles"] = second["profiles"], first["profiles"]
        with self.assertRaisesRegex(RuntimeError, "logical colocated shard identity"):
            self.audit.check(
                "scale-placements", direction="scale-out", before=before, after=after
            )

    def test_member_removal_requires_original_stopped_process(self):
        before = {"id": "a" * 64, "start": "original"}
        state = {
            "Status": "exited",
            "Running": False,
            "Pid": 0,
            "StartedAt": before["start"],
            "FinishedAt": "then",
            "Paused": False,
            "Restarting": False,
            "Dead": False,
        }
        after = {"id": before["id"], "state": state}
        self.assertTrue(self.audit.check("drained-member", before=before, after=after))
        for change in (
            {"Pid": 8},
            {"StartedAt": "different"},
            {"Restarting": True},
            {"Status": "created"},
            {"FinishedAt": "0001-01-01T00:00:00Z"},
        ):
            with self.subTest(change=change), self.assertRaisesRegex(
                RuntimeError, "original container"
            ):
                self.audit.check(
                    "drained-member",
                    before=before,
                    after=after | {"state": state | change},
                )

    @staticmethod
    def wal_group():
        return {
            "group": 0,
            "primary": "s0n0",
            "native_primary": "s0n0",
            "frozen_lsn": "1/0",
            "system_id": "7258842477792953025",
            "peers": [
                {"node": "s0n1", "state": "streaming", "sync": "sync"},
                {"node": "s0n2", "state": "streaming", "sync": "async"},
            ],
            "members": {
                f"s0n{index}": {
                    "system_id": "7258842477792953025",
                    "replica": index != 0,
                    "started": "retained timestamp",
                    "lsn": "1/0",
                }
                for index in range(3)
            },
        }

    def test_native_wal_barrier_compares_exact_positions_and_physical_roles(self):
        request = self.wal_group()
        checked = self.audit.check("wal-group", **request)
        self.assertEqual(checked["members"], request["members"])
        request["members"]["s0n1"]["lsn"] = "0/FFFFFFFF"
        with self.assertRaisesRegex(RuntimeError, "behind frozen WAL"):
            self.audit.check("wal-group", **request)
        request["members"]["s0n1"]["lsn"] = "100000000/0"
        with self.assertRaisesRegex(RuntimeError, "Malformed native WAL"):
            self.audit.check("wal-group", **request)
        request = self.wal_group()
        request["members"]["s0n1"]["replica"] = False
        with self.assertRaisesRegex(RuntimeError, "Wrong physical member"):
            self.audit.check("wal-group", **request)

    def test_only_distinct_streaming_peers_supply_sync_evidence(self):
        request = self.wal_group()
        peer = request["peers"][0]
        request["peers"].append(dict(peer, state="catchup"))
        with self.assertRaisesRegex(RuntimeError, "redundancy incomplete"):
            self.audit.check("wal-group", **request)
        request = self.wal_group()
        request["peers"][0]["sync"] = "async"
        with self.assertRaisesRegex(RuntimeError, "No synchronous streaming standby"):
            self.audit.check("wal-group", **request)

    def test_live_barrier_reuses_same_identity_role_and_lsn_observation(self):
        request = self.wal_group()

        def sql(_node, statement):
            if "pg_current_wal_flush_lsn()" in statement:
                return request["frozen_lsn"]
            if "pg_stat_replication" in statement:
                return json.dumps(request["peers"])
            if "pg_dist_node" in statement:
                return request["native_primary"]
            raise AssertionError(f"Unexpected additional query: {statement}")

        with (
            patch.object(control, "groups", return_value=[0]),
            patch.object(control, "primary", return_value=request["primary"]),
            patch.object(control, "sql", sql),
            patch.object(control, "native_state", side_effect=request["members"].__getitem__),
            patch.object(control, "expected_identity", return_value=request["system_id"]),
        ):
            result = control.wait_native(Path("."))
        self.assertEqual(result["0"]["members"], request["members"])

    def test_three_and_five_worker_maps_and_allowed_ambiguous_commits(self):
        for count in (3, 5):
            report = full_report(count)
            self.assertIsNone(
                control.validate_placements(
                    report["placements"], list(range(1, count + 1))
                )
            )
            self.assertIs(
                self.audit.check(
                    "complete", report=report, final_placements=report["placements"]
                ),
                True,
            )

    def test_exact_physical_sql_uses_actual_table_and_order_shard_tags(self):
        local = [
            dict(orders=101, customers=201, profiles=301, group=1),
            dict(orders=102, customers=202, profiles=302, group=1),
        ]
        self.assertEqual(
            control.physical_queries(local),
            {
                "OWNED_SHARDS": "[101, 102]",
                "ORDER_QUERY": "SELECT op_id,customer_id,amount,101::bigint FROM public.orders_101 UNION ALL SELECT op_id,customer_id,amount,102::bigint FROM public.orders_102",
                "CUSTOMER_QUERY": "SELECT customer_id,name,101::bigint FROM public.customers_201 UNION ALL SELECT customer_id,name,102::bigint FROM public.customers_202",
                "PROFILE_QUERY": "SELECT customer_id,version,display_name,101::bigint FROM public.customer_profiles_301 UNION ALL SELECT customer_id,version,display_name,102::bigint FROM public.customer_profiles_302",
            },
        )

    def test_malformed_identifiers_and_local_ownership_cannot_generate_sql(self):
        for field, value in (
            ("orders", 1.5),
            ("orders", True),
            ("orders", "101; SELECT 1"),
            ("orders", 0),
            ("orders", 2**63),
            ("customers", 1000),
            ("group", 0),
            ("group", True),
        ):
            rows = placements()
            rows[0][field] = value
            with self.subTest(field=field, value=value), self.assertRaises(
                RuntimeError
            ):
                control.validate_placements(rows, [1, 2, 3])
        with self.assertRaises(RuntimeError):
            control.physical_queries([])
        with self.assertRaises(RuntimeError):
            control.physical_queries(placements()[:2])

    def test_inventory_is_rederived_and_orphans_missing_duplicates_wrong_node_refuse(
        self,
    ):
        local = [r for r in placements() if r["group"] == 1]
        actual = sorted(
            f"{table}_{r[key]}"
            for r in local
            for table, key in (
                ("orders", "orders"),
                ("customers", "customers"),
                ("customer_profiles", "profiles"),
            )
        )
        expected = control.physical_queries(local)
        self.assertEqual(
            self.audit.check(
                "inventory", local=local, node="s1n2", actual=actual[::-1]
            ),
            expected,
        )
        for observed in (actual[:-1], actual + [actual[0]], actual + ["orders_999999"]):
            with self.assertRaisesRegex(RuntimeError, "physical shard inventory"):
                self.audit.check("inventory", local=local, node="s1n0", actual=observed)
        with self.assertRaisesRegex(RuntimeError, "node differs"):
            self.audit.check("inventory", local=local, node="s2n0", actual=actual)

    def test_full_copy_metadata_ownership_and_failure_counters_are_sealed(self):
        original = full_report()
        for kind in (
            "metadata",
            "missing-copy",
            "wrong-copy-group",
            "unsigned-router-group",
            "wrong-shard",
            "ownership",
        ):
            report = copy.deepcopy(original)
            last = copy.deepcopy(report["placements"])
            if kind == "metadata":
                for value in report["coordinator_metadata"].values():
                    value.pop()
            elif kind == "missing-copy":
                del report["copies"]["s1n2"]
            elif kind == "wrong-copy-group":
                report["copies"]["s1n0"]["expected_group"] = 2
            elif kind == "unsigned-router-group":
                report["copies"]["router"]["expected_group"] = 2**64 - 1
            elif kind == "wrong-shard":
                report["copies"]["s1n0"]["wrong_shard"] = 1
            else:
                last.reverse()
            with self.subTest(kind=kind), self.assertRaises(RuntimeError):
                self.audit.check("complete", report=report, final_placements=last)

    def test_stale_or_changed_native_pin_refuses_before_new_transport(self):
        with patch.object(
            placement_evidence.subprocess, "check_output", return_value="stale"
        ):
            with self.assertRaisesRegex(RuntimeError, "Stale"):
                placement_evidence.PlacementAudit()
        with patch.object(
            placement_evidence, "identity", return_value=("changed", "changed")
        ), patch.object(placement_evidence.subprocess, "run") as transport:
            with self.assertRaisesRegex(RuntimeError, "changed"):
                self.audit.check("physical", local=[])
            transport.assert_not_called()

    def test_missing_native_binary_blocks_both_direct_entrypoints_before_work(self):
        script = Path(control.__file__)
        with patch.object(placement_evidence, "_checker", None), patch.object(
            placement_evidence, "BINARY", script.with_name("missing-audit")
        ), patch.object(sys, "argv", [str(script), "status"]), patch(
            "subprocess.run", side_effect=AssertionError("unexpected transport")
        ):
            with self.assertRaisesRegex(RuntimeError, "build-placement-audit"):
                runpy.run_path(str(script), run_name="__main__")
        with patch.object(
            control, "placement_audit", side_effect=RuntimeError("missing audit")
        ), patch.object(control, "fixture") as fixture:
            with self.assertRaisesRegex(RuntimeError, "missing audit"):
                runpy.run_path(
                    str(script.with_name("placement_guard.py")), run_name="__main__"
                )
            fixture.assert_not_called()

    def test_duplicate_or_incomplete_json_has_no_native_output(self):
        for body in ('{"local":[],"local":[]}', '{"local":', '{"local":[]}\0'):
            result = subprocess.run(
                [placement_evidence.BINARY, "physical"],
                input=body,
                text=True,
                capture_output=True,
                timeout=15,
            )
            self.assertNotEqual(result.returncode, 0)
            self.assertEqual(result.stdout, "")


if __name__ == "__main__":
    unittest.main()
