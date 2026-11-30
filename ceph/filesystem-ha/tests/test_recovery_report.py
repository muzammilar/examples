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
        return {"type": "resources", "actors": [value, {"id": "unobserved"}]}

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

    def test_invalid_clock_samples_cannot_replace_the_resource_baseline(self):
        header = {"type": "environment"}
        first = self.actor("2026-11-01T00:00:00Z", 100, disks=10)
        middle = self.actor("2026-11-01T00:00:01Z", 200, disks=20)
        last = self.actor("2026-11-01T00:00:02Z", 220, disks=24)
        stale = self.actor("2026-11-01T00:00:00Z", 150, memory=300, disks=15)
        sentinel = self.actor("0001-01-01T00:00:00Z", 0, memory=400)
        expected = self.summarize([header, first, middle, last])
        actual = self.summarize([header, sentinel, first, middle, stale, last])
        self.assertEqual(actual.pop("rejected_stale_samples"), 2)
        self.assertEqual(actual, expected)
        self.assertNotEqual(
            self.summarize([header, first, header], False).returncode, 0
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

    def test_kernel_recovery_rejects_duplicate_ack_and_namespace_receipts(self):
        case = self.root / "results/case"
        namespace = self.root / "results/namespaces"

        def save(path, value):
            path.parent.mkdir(parents=True, exist_ok=True)
            path.write_text(json.dumps(value) + "\n")

        def replay():
            return subprocess.run(
                [
                    str(BINARY),
                    "kernel-recovery",
                    str(self.root),
                    str(case),
                    "results/before.json",
                    "results/after.json",
                    "results/window.jsonl",
                    str(namespace),
                ],
                text=True,
                capture_output=True,
                timeout=15,
            )

        for stem, reads, stamp in (("before", 1, 1), ("after", 2, 10**9 + 1)):
            guest = {
                "boot_id": "retained",
                "sample_monotonic_ns": stamp,
                "kernel": "fixture",
                "units": {
                    unit: {"CPUUsageNSec": str(reads * 400)}
                    for unit in ("ceph-mds@fs0.service", "ceph-osd@0.service")
                },
                "diskstats": "".join(
                    f"8 {minor} {name} {reads} 0 {reads * 20} 3 4 0 5 {reads * 60} 0 7 8\n"
                    for minor, name in enumerate(("sda", "sdb", "sdc", "sda1", "sdd"))
                ),
            }
            save(
                self.root / f"results/{stem}.json",
                {
                    "status": {"fsid": "fixture"},
                    "guests": {str(node): guest for node in range(3)},
                    **dict.fromkeys(
                        (
                            "df",
                            "virtual_disks",
                            "osd_perf",
                            "data_pool_config",
                            "metadata_pool_config",
                        ),
                        {},
                    ),
                },
            )
        fixtures = {
            "status.json": {"passed": True},
            "finalizer.json": {"errors": []},
            "recovery.json": {"case": "live"},
            "fault.json": {"name": "fs0", "kill_proven": True},
            "provenance.json": {
                "projects/kernel-client/posix-workload-source/main.cpp": "a" * 64,
            },
            "live-readback/result.json": {"acks": 512, "wrong": 0, "missing_ack": 0},
            "old-kernel-readback/result.json": {
                "acks": 1,
                "wrong": 0,
                "missing_ack": 0,
            },
            "library-readback/result.json": {},
        }
        for path, value in fixtures.items():
            save(case / path, value)
        reader = [{"event": "verified", "run": "baseline"}, {"event": "resources"}]
        (case / "reader.log").write_text(
            "".join(json.dumps(row) + "\n" for row in reader)
        )
        writer = [
            {
                "event": "ack",
                "run": "live",
                "sequence": n,
                "utc_end_ms": n,
                "duration_ms": 1.5,
            }
            for n in range(512)
        ] + [{"event": "resources"}]
        journal = case / "writer.log"
        journal.write_text("".join(json.dumps(row) + "\n" for row in writer))
        self.summarize(
            [
                {
                    "type": "environment",
                    "environment": {},
                    "command": ["make", "kernel-mds-failure"],
                }
            ]
        )
        for run, files in (("live", 512), ("baseline", 1)):
            for node in (1, 2):
                save(
                    namespace / run / f"guest-{node}-namespace.json",
                    {
                        "run": run,
                        "node": node,
                        "all_regular_files": True,
                        "names": sorted(map(str, range(files))),
                    },
                )
        valid = replay()
        self.assertEqual(valid.returncode, 0, valid.stderr)
        report = json.loads(valid.stdout)
        self.assertEqual(report["writer"]["acks"], 512)
        disks = report["virtual_osd_disks"]
        self.assertEqual(
            set(disks),
            {f"{node}/{name}" for node in range(3) for name in ("sda", "sdb", "sdc")},
        )
        self.assertEqual(disks["0/sda"]["counter_deltas"]["read_bytes"], 20 * 512)
        self.assertEqual(disks["0/sda"]["counter_deltas"]["write_ms"], 60)
        daemons = report["native_daemons"]
        self.assertIsNone(daemons["0/ceph-mds@fs0.service"]["cpu_core_s_delta"])
        self.assertEqual(daemons["0/ceph-osd@0.service"]["cpu_core_s_delta"], 0.0000004)

        observer = self.window.read_bytes()
        self.window.write_bytes(
            observer.replace(b"kernel-mds-failure", b"kernel-compare")
        )
        invalid = replay()
        self.assertNotEqual(invalid.returncode, 0)
        self.assertIn("different kernel operation", invalid.stderr)
        self.window.write_bytes(observer)

        snapshot = self.root / "results/after.json"
        body = snapshot.read_bytes()
        reduced = json.loads(body)
        reduced["guests"]["0"]["diskstats"] = reduced["guests"]["0"][
            "diskstats"
        ].splitlines()[0]
        save(snapshot, reduced)
        invalid = replay()
        self.assertNotEqual(invalid.returncode, 0)
        self.assertIn(
            "Expected three complete native OSD-disk counters", invalid.stderr
        )
        snapshot.write_bytes(body)

        duplicate = namespace / "live/guest-2-namespace.json"
        body = duplicate.read_bytes()
        duplicate.write_bytes((namespace / "live/guest-1-namespace.json").read_bytes())
        invalid = replay()
        self.assertNotEqual(invalid.returncode, 0)
        self.assertIn("duplicate kernel namespace receipt", invalid.stderr)
        wrong_names = json.loads(body)
        wrong_names["names"][-1] = wrong_names["names"][0]
        save(duplicate, wrong_names)
        invalid = replay()
        self.assertNotEqual(invalid.returncode, 0)
        self.assertIn("Kernel namespace names differ from the corpus", invalid.stderr)
        duplicate.write_bytes(body)

        writer[1]["sequence"] = 0
        journal.write_text("".join(json.dumps(row) + "\n" for row in writer))
        invalid = replay()
        self.assertNotEqual(invalid.returncode, 0)
        self.assertIn("duplicate kernel writer acknowledgement", invalid.stderr)

        writer[1]["sequence"] = 512
        journal.write_text("".join(json.dumps(row) + "\n" for row in writer))
        invalid = replay()
        self.assertNotEqual(invalid.returncode, 0)
        self.assertIn("out-of-range", invalid.stderr)


class MdsAdmission(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        if not BINARY.is_file():
            raise unittest.SkipTest("Build the native recovery report first")

    def check(self, mode, **envelope):
        result = subprocess.run(
            [BINARY, "mds-admission", ROOT, mode],
            input=json.dumps(envelope),
            text=True,
            env={},
            capture_output=True,
            timeout=5,
        )
        if result.returncode:
            raise RuntimeError(result.stderr.strip())
        return json.loads(result.stdout)

    def test_roles_use_the_exact_filesystem_and_at_most_one_active_daemon(self):
        active = {"state": "up:active", "gid": 101, "name": "a", "rank": 0}
        standby = {"state": "up:standby", "gid": 102, "name": "b", "rank": 0}
        mds = {
            "fs_name": "labfs",
            "info": {"gid_101": active, "gid_102": standby},
            "in": [0],
            "up": {"mds_0": 101},
        }
        fs = {"mdsmap": mds}
        self.assertEqual(self.check("roles", filesystems=[fs]), [active])
        with self.assertRaisesRegex(RuntimeError, "duplicate labfs"):
            self.check("roles", filesystems=[fs, fs])
        with self.assertRaisesRegex(RuntimeError, "active MDS"):
            self.check("roles", filesystems=[{"mdsmap": mds | {"up": {"mds_0": 9}}}])
        mds["info"]["gid_102"] = standby | {"state": "up:active"}
        with self.assertRaisesRegex(RuntimeError, "active MDS"):
            self.check("roles", filesystems=[fs])

    def test_only_live_role_specific_operations_count_in_the_phase(self):
        status = {
            "MainPID": "59",
            "ActiveState": "active",
            "SubState": "running",
            "ExecMainStartTimestampMonotonic": "103000",
        }
        read = {
            "event": "read",
            "result": "ok",
            "utc_start_ms": 10,
            "utc_end_ms": 11,
            "path": "/case/x",
        }
        ack = {
            "event": "ack",
            "phase_start": "after",
            "run": "writer-run",
            "sequence": 1,
        }
        log = (
            "\n".join(
                json.dumps(r)
                for r in (
                    ack,
                    read | {"phase_start": "before"},
                    {"event": "diagnosis", "result": "ok", "phase_start": "after"},
                    read | {"phase_start": "after"},
                )
            )
            + "\n"
        )

        def progress(role, **fields):
            request = dict(
                status=status,
                after=status,
                run="writer-run",
                role=role,
                phase="after",
                log=log,
            )
            return self.check("progress", **(request | fields))

        self.assertEqual(progress("writer"), 1)
        self.assertEqual(
            progress("reader"),
            1,
        )
        with self.assertRaisesRegex(RuntimeError, "changed during log capture"):
            progress(
                "reader", after=status | {"ExecMainStartTimestampMonotonic": "104000"}
            )
        with self.assertRaisesRegex(RuntimeError, "duplicate writer acknowledgement"):
            progress("writer", log=log + json.dumps(ack) + "\n")
        self.assertEqual(progress("writer", log=log + json.dumps(ack)), 1)

    def test_cooperative_exit_requires_zero_pid_and_rejects_failed_state(self):
        status = {
            "MainPID": "0",
            "ExecMainStatus": "0",
            "ExecMainCode": "1",
            "ActiveState": "active",
            "SubState": "exited",
        }
        self.assertEqual(self.check("stop", **status), "clean")
        self.assertEqual(self.check("stop", **(status | {"MainPID": "59"})), "pending")
        self.assertEqual(
            self.check("stop", **(status | {"ExecMainCode": "2"})), "pending"
        )
        self.assertEqual(
            self.check("stop", **(status | {"ActiveState": "failed"})), "failed"
        )


if __name__ == "__main__":
    unittest.main()
