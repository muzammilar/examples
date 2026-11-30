"""Offline resource counter and report completeness controls."""

import json
from pathlib import Path
import subprocess
import tempfile
import unittest

ROOT = Path(__file__).resolve().parents[1]
BINARY = ROOT / ".build/recovery-report/cephfs-recovery-report"


class ResourceCounters(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        if not BINARY.is_file():
            raise unittest.SkipTest("Build the native recovery report first")

    def setUp(self):
        self.temp = tempfile.TemporaryDirectory()
        self.addCleanup(self.temp.cleanup)
        self.root = Path(self.temp.name).resolve()
        (self.root / "results").mkdir()
        self.window = self.root / "results/window.jsonl"

    def actor(self, stamp, cpu, memory=100, rx=0, tx=0, disks=None, configuration=None):
        counters = {
            "read": stamp,
            "cpu_stats": {"cpu_usage": {"total_usage": cpu}},
            "memory_stats": {"usage": memory},
            "networks": {"eth0": {"rx_bytes": rx, "tx_bytes": tx}},
        }
        if disks is not None:
            counters["blkio_stats"] = {
                "io_service_bytes_recursive": [{"op": "Read", "value": disks}]
            }
        value = {"id": "original", "names": ["/guests-1"], "counters": counters}
        if configuration is not None:
            value["configuration"] = configuration
        return {"type": "sample", "actors": [value, {"id": "unobserved"}]}

    def summarize(self, rows, check=True):
        self.window.write_text("".join(json.dumps(row) + "\n" for row in rows))
        result = subprocess.run(
            [str(BINARY), "resources", str(self.root), "results/window.jsonl"],
            text=True,
            capture_output=True,
            check=check,
            timeout=15,
        )
        return json.loads(result.stdout) if check else result

    def test_resets_are_per_counter_and_cpu_reset_interval_is_excluded(self):
        rows = [
            {"type": "environment", "environment": {"host": "local"}},
            self.actor(
                "2026-11-01T00:00:00.000000123Z",
                2_000_000_000,
                100,
                10,
                20,
                10,
                {"generation": 1},
            ),
            self.actor(
                "2026-11-01T00:00:01.000000999Z", 8_000_000_000, 200, 20, 30, 40
            ),
            self.actor(
                "2026-11-01T00:00:02.000000500Z",
                1_000_000_000,
                50,
                5,
                8,
                None,
                {"generation": 2},
            ),
        ]
        result = self.summarize(rows)
        self.assertEqual(result["sampled_aggregate_memory_peak_bytes"], 200)
        self.assertEqual(len(result["actors"]), 1)
        actor = result["actors"][0]
        self.assertEqual(actor["counter_resets"], 3)
        self.assertEqual(
            actor["counter_deltas"],
            {
                "cpu_core_s": 7,
                "network_rx_bytes": 15,
                "network_tx_bytes": 18,
                "disk_read_bytes": 30,
            },
        )
        self.assertEqual(actor["cpu_utilization_pct_one_core_min"], 600)
        self.assertEqual(actor["cpu_utilization_pct_one_core_max"], 600)
        self.assertEqual(actor["cpu_utilization_pct_one_core_average"], 350)
        self.assertEqual(actor["sampled_mean_memory_bytes"], 350 / 3)
        self.assertEqual(actor["configuration"], {"generation": 2})

    def test_timezone_and_microsecond_truncation_match(self):
        header = {"type": "environment", "environment": {}}
        result = self.summarize(
            [
                header,
                self.actor("2026-11-01T01:30:00.123456789+01:30", 0),
                self.actor("2026-11-01T00:00:01.123456000Z", 1_000_000_000),
            ]
        )
        self.assertEqual(result["actors"][0]["observed_s"], 1)
        self.assertEqual(
            result["actors"][0]["cpu_utilization_pct_one_core_average"], 100
        )

    def test_zero_duration_does_not_invent_utilization(self):
        header = {"type": "environment", "environment": {}}
        actor = self.actor("2026-11-01T00:00:00Z", 1_000_000_000)
        value = self.summarize([header, actor, actor])["actors"][0]
        self.assertEqual(value["observed_s"], 0)
        self.assertNotIn("cpu_utilization_pct_one_core_average", value)
        self.assertNotIn("cpu_utilization_pct_one_core_min", value)
        self.assertEqual(
            self.summarize([header, actor])["actors"][0]["counter_deltas"], {}
        )

    def test_crlf_and_cr_resource_records(self):
        rows = [
            {"type": "environment", "environment": {}},
            self.actor("2026-11-01T00:00:00Z", 0),
            self.actor("2026-11-01T00:00:01Z", 1000000000),
        ]
        self.window.write_bytes(
            "\r".join(json.dumps(row) for row in rows).encode() + b"\r\n"
        )
        result = subprocess.run(
            [str(BINARY), "resources", str(self.root), "results/window.jsonl"],
            text=True,
            capture_output=True,
            check=True,
            timeout=15,
        )
        self.assertEqual(json.loads(result.stdout)["actors"][0]["samples"], 2)

    def test_missing_environment_and_bad_timestamp_fail(self):
        self.assertNotEqual(self.summarize([], False).returncode, 0)
        value = self.actor("invalid", 1)
        self.assertNotEqual(
            self.summarize([{"type": "environment"}, value], False).returncode, 0
        )

    def fault_fixture(self, guest):
        case = self.root / "results/case"
        case.mkdir(exist_ok=True)
        for name in (
            "status.json",
            "result.json",
            "injection.json",
            "writer-resources.json",
            "reader-resources.json",
        ):
            (case / name).write_text("{}")
        for name in ("writer.log", "reader.log"):
            (case / name).write_text("")
        (self.root / "files-workload").mkdir(exist_ok=True)
        (self.root / "files-workload/main.cpp").write_text("source")
        native = self.root / "results/native.json"
        native.write_text(json.dumps({"df": {"pools": []}, "guests": {"0": guest}}))
        self.summarize([{"type": "environment", "environment": {}}])
        return subprocess.run(
            [
                str(BINARY),
                "fault",
                str(self.root),
                "results/case",
                "results/window.jsonl",
                "results/native.json",
            ],
            text=True,
            capture_output=True,
            timeout=15,
        )

    def test_missing_guest_boot_identity_is_rejected(self):
        for guest in (
            {"diskstats": ""},
            {"diskstats": "", "boot_id": None},
            {"diskstats": "", "boot_id": ""},
        ):
            with self.subTest(guest=guest):
                result = self.fault_fixture(guest)
                self.assertNotEqual(result.returncode, 0)
                self.assertIn("missing guest boot identity", result.stderr)

    def test_diskstats_tokens_cannot_have_trailing_junk(self):
        for major, minor in (("8oops", "0"), ("8", "0junk")):
            result = self.fault_fixture(
                {
                    "boot_id": "original",
                    "diskstats": f"{major} {minor} sda 1 0 2 3 4 0 5 6 0 7 8\n",
                }
            )
            self.assertNotEqual(result.returncode, 0)
            self.assertIn("invalid diskstats integer", result.stderr)


if __name__ == "__main__":
    unittest.main()
