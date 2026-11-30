import json
from pathlib import Path
import tempfile
import unittest
from unittest.mock import patch

import control
from report import observations
import shard_observations


class PhaseEvidence(unittest.TestCase):
    def test_failures_do_not_improve_success_latency_and_wrong_reads_fail(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp).resolve()
            base = {"shard": 0, "started": "2026-11-16T00:00:00Z", "count": 100}
            writes = [
                base
                | {"stage": "ack", "at": "2026-11-16T00:00:03Z", "latency_ms": 500},
                base
                | {
                    "stage": "error",
                    "at": "2026-11-16T00:00:04Z",
                    "latency_ms": 1,
                    "ambiguous": True,
                },
            ]
            reads = [
                base
                | {"outcome": "missing", "at": "2026-11-16T00:00:03Z", "latency_ms": 2},
                base
                | {"outcome": "ok", "at": "2026-11-16T00:00:05Z", "latency_ms": 20},
            ]
            for name, rows in (("writes", writes), ("reads", reads)):
                (root / (name + ".jsonl")).write_text(
                    "".join(json.dumps(r) + "\n" for r in rows)
                )
            result = observations(
                root,
                [
                    {"phase": "before", "at": "2026-11-16T00:00:00Z"},
                    {"phase": "outage", "at": "2026-11-16T00:00:02Z"},
                ],
                "2026-11-16T00:00:06Z",
            )
            shard = result["phases"][1]["shards"]["0"]
            self.assertEqual(shard["write_ok"]["p99_ms"], 500)
            self.assertEqual(shard["write_errors"]["p99_ms"], 1)
            self.assertEqual(shard["ambiguous_commit_responses"], 1)
            self.assertEqual(result["phases"][0]["shards"]["0"]["write_ok"]["count"], 0)
            self.assertEqual(result["contract_failures"], 1)

    def test_boundary_and_incomplete_tail_match_the_legacy_contract(self):
        with tempfile.TemporaryDirectory() as temporary:
            case = Path(temporary).resolve()
            (case / "writes.jsonl").write_text(
                '{"stage":"ack","shard":1,"at":"2026-11-16T00:00:01Z",'
                '"count":100,"latency_ms":5}\n{"stage":"truncated"'
            )
            (case / "reads.jsonl").write_text(
                '{"outcome":"ok","shard":1,"at":"2026-11-16T00:00:02Z","latency_ms":1}\n'
            )
            markers = [
                {"phase": "before", "at": "2026-11-16T00:00:00Z"},
                {"phase": "after", "at": "2026-11-16T00:00:01Z"},
            ]
            report = observations(case, markers, "2026-11-16T00:00:02Z")
            self.assertEqual(report["phases"][0]["shards"]["1"]["acknowledged_rows"], 0)
            self.assertEqual(
                report["phases"][1]["shards"]["1"]["acknowledged_rows"], 100
            )
            self.assertEqual(report["phases"][1]["shards"]["1"]["read_ok"]["count"], 0)
            self.assertEqual(report["shard_reads"]["1"]["read_ok"], 1)
            with self.assertRaisesRegex(ValueError, "undeclared workload shard"):
                shard_observations.summarize(
                    case, markers, "2026-11-16T00:00:02Z", scope="one"
                )

    def test_direct_scenario_refuses_missing_reporter_before_any_native_calls(self):
        with (
            patch.object(
                shard_observations, "BINARY", Path("/nonexistent/shard-reporter")
            ),
            patch.object(
                control, "fixture", side_effect=AssertionError("unexpected native call")
            ),
            self.assertRaisesRegex(ValueError, "make build-shard-observation-report"),
        ):
            control.scenario("failover")

    def test_oversized_native_request_rejects_even_with_valid_json_prefix(self):
        valid = '{"scope":"three","markers":[],"ended":"2026-11-16T00:00:01Z"}'
        request = valid.ljust(2**20) + "invalid"
        with self.assertRaisesRegex(ValueError, "request exceeds 1 MiB"):
            shard_observations.invoke(Path("/unused-case"), data=request)
