"""Sampled resource accounting must fence container restarts and counter resets."""

import json
from pathlib import Path
import sys
import tempfile
import unittest

sys.path.insert(0, str(Path(__file__).absolute().parents[1] / "scripts"))
from report import quantiles, resource_summary, compact_readback


class ResourceAccounting(unittest.TestCase):
    def sample(self, stamp, cid, cpu, io):
        return {
            "type": "sample",
            "monotonic_ns": stamp * 10**9,
            "actors": [
                {
                    "container_id": cid,
                    "image_id": "pinned",
                    "counters": {
                        "cpu.stat": ["usage_usec " + str(cpu)],
                        "memory.current": ["1024"],
                        "io.stat": ["254:0 wbytes=" + str(io)],
                    },
                }
            ],
        }

    def summarize(self, rows):
        with tempfile.TemporaryDirectory() as directory:
            p = Path(directory) / "resources.jsonl"
            p.write_text("".join(json.dumps(r) + "\n" for r in rows))
            return resource_summary(p)

    def test_restart_does_not_subtract_previous_container(self):
        value = self.summarize(
            [
                self.sample(1, "old", 1000000, 50),
                self.sample(3, "old", 2000000, 90),
                self.sample(5, "new", 100000, 5),
                self.sample(7, "new", 600000, 15),
            ]
        )
        self.assertEqual(value["sampled_counter_deltas"]["cpu_core_seconds"], 1.5)
        self.assertEqual(value["sampled_counter_deltas"]["wbytes"], 50)
        self.assertEqual(value["cpu_pct_one_core_per_container_interval"]["max"], 50)

    def test_same_identity_counter_reset_fails(self):
        with self.assertRaisesRegex(ValueError, "Nonmonotonic"):
            self.summarize(
                [self.sample(1, "one", 1000000, 50), self.sample(3, "one", 100, 90)]
            )

    def test_unavailable_is_not_zero(self):
        self.assertIsNone(self.summarize([])["cpu_pct_one_core_per_container_interval"])
        self.assertIsNone(quantiles([]))


class CuratedFailures(unittest.TestCase):
    def test_failure_counts_are_bounded_and_raw_history_is_unchanged(self):
        with tempfile.TemporaryDirectory() as directory:
            p = Path(directory) / "case/readbacks/cut/readback.json"
            p.parent.mkdir(parents=True)
            raw = json.dumps(
                {
                    "common_projection_passed": False,
                    "signals": {
                        "traces": {
                            "counts": {"missing_acknowledged_ids": list(range(100))}
                        }
                    },
                }
            )
            p.write_text(raw)
            result = compact_readback(p)
            self.assertFalse(result["common_projection_passed"])
            counts = result["signals"]["traces"]["counts"]
            self.assertEqual(counts["missing_acknowledged_ids_count"], 100)
            self.assertEqual(len(counts["missing_acknowledged_ids_sample"]), 20)
            self.assertEqual(p.read_text(), raw)
