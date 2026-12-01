"""Projected native resource receipts: no Docker, socket, guest or fault calls."""

import copy
import hashlib
import json
from pathlib import Path
import subprocess
import tempfile
import unittest

ROOT = Path(__file__).absolute().parents[1]
BINARY = ROOT / ".build/recovery-report/cephfs-recovery-report"


class NativeWindows(unittest.TestCase):
    def setUp(self):
        self.directory = tempfile.TemporaryDirectory(dir=ROOT / ".build")
        self.addCleanup(self.directory.cleanup)
        self.root = Path(self.directory.name)
        (self.root / "results").mkdir()
        self.path = self.root / "results/resources-42.jsonl"
        self.receipt = self.root / "results/resource-observation-42.json"

    def rows(self):
        observer = {
            "source_sha256": "a" * 64,
            "binary_sha256": "b" * 64,
            "epoch_keys": True,
            "root": str(self.root),
            "project": "ceph-filesystem-ha",
            "docker_endpoint": "unix:///owned/nonexistent.sock",
        }
        result = [
            {
                "type": "environment",
                "run_id": 42,
                "observer": observer,
                "command": [
                    "make",
                    "--directory",
                    str(self.root),
                    "--file",
                    str(self.root / "Makefile"),
                    "kernel-compare",
                    "COMPOSE_PROJECT_NAME=ceph-filesystem-ha",
                ],
            }
        ]
        identifier = "c" * 64
        for second, cpu, epoch in [(1, 10, 0), (2, 12, 0), (4, 100, 3), (5, 103, 3)]:
            started = f"2026-11-01T00:00:0{epoch}.000000002Z"
            result.append(
                {
                    "type": "resources",
                    "actors": [
                        {
                            "id": json.dumps([identifier, started]),
                            "names": ["/ceph-guests-1"],
                            "configuration": {
                                "container_id": identifier,
                                "started_at": started,
                            },
                            "counters": {
                                "read": f"2026-11-01T00:00:0{second}.000000003Z",
                                "cpu_stats": {
                                    "cpu_usage": {"total_usage": cpu * 10**9}
                                },
                                "memory_stats": {"usage": 100},
                                "networks": None,
                            },
                        }
                    ],
                }
            )
        return result

    def seal(self, rows, *, ending=b"\n", tail=b""):
        raw = ending.join(json.dumps(row).encode() for row in rows) + ending + tail
        self.path.write_bytes(raw)
        receipt = {
            "run_id": 42,
            "observer": rows[0]["observer"],
            "stream_sha256": hashlib.sha256(raw).hexdigest(),
            "complete": True,
            "controller_exit_code": 0,
            "collector_error": None,
            "interrupted_by": None,
        }
        self.receipt.write_text(json.dumps(receipt) + "\n")
        return receipt

    def read(self, success=True):
        result = subprocess.run(
            [BINARY, "resources", self.root, self.path],
            text=True,
            capture_output=True,
            timeout=15,
        )
        if success:
            self.assertEqual(result.returncode, 0, result.stderr)
            return json.loads(result.stdout)
        self.assertNotEqual(result.returncode, 0, result.stdout)
        self.assertEqual(result.stdout, "")
        return result

    def test_epochs_preserve_deltas_and_unknown_network_is_unavailable(self):
        self.seal(self.rows())
        report = self.read()
        self.assertEqual(len(report["actors"]), 2)
        self.assertEqual(
            [a["counter_deltas"] for a in report["actors"]],
            [{"cpu_core_s": 2.0}, {"cpu_core_s": 3.0}],
        )
        self.assertEqual(
            report["observer_completion_sha256"],
            hashlib.sha256(self.receipt.read_bytes()).hexdigest(),
        )

    def test_single_sample_epoch_has_empty_delta_object(self):
        rows = self.rows()
        self.seal([rows[0], rows[1], rows[3]])
        self.assertEqual([a["counter_deltas"] for a in self.read()["actors"]], [{}, {}])

    def test_wrong_container_epoch_and_nanosecond_prestart_refuse(self):
        for kind in ("id", "epoch", "before-start", "duplicate"):
            rows = self.rows()
            actor = rows[1]["actors"][0]
            if kind == "id":
                actor["configuration"]["container_id"] = "d" * 64
            if kind == "epoch":
                actor["configuration"]["started_at"] = "2026-11-01T00:00:00Z"
            if kind == "before-start":
                actor["counters"]["read"] = "2026-11-01T00:00:00.000000001Z"
            if kind == "duplicate":
                rows[1]["actors"].append(copy.deepcopy(actor))
            with self.subTest(kind=kind):
                self.seal(rows)
                self.read(False)

    def test_one_container_cannot_appear_with_two_epochs_or_as_a_gap_in_one_poll(self):
        for gap in (False, True):
            rows = self.rows()
            duplicate = copy.deepcopy(rows[1]["actors"][0])
            identifier = duplicate["configuration"]["container_id"]
            if gap:
                duplicate = {
                    "id": identifier,
                    "names": duplicate["names"],
                    "collector_error": "disappeared",
                }
            else:
                started = "2026-11-01T00:00:01.000000002Z"
                duplicate["configuration"]["started_at"] = started
                duplicate["id"] = json.dumps([identifier, started])
            rows[1]["actors"].append(duplicate)
            self.seal(rows)
            self.assertIn("duplicate native container", self.read(False).stderr)

    def test_failed_missing_foreign_or_noninteger_receipt_refuses(self):
        for key, value in (
            ("complete", False),
            ("complete", "true"),
            ("controller_exit_code", 0.0),
            ("run_id", 43),
            ("collector_error", "failed"),
            ("stream_sha256", "a" * 64),
        ):
            self.seal(self.rows())
            receipt = json.loads(self.receipt.read_text())
            receipt[key] = value
            self.receipt.write_text(json.dumps(receipt))
            with self.subTest(key=key, value=value):
                self.read(False)
        self.seal(self.rows())
        self.receipt.unlink()
        self.read(False)
        rows = self.rows()
        rows[0]["observer"]["root"] = "/foreign"
        self.seal(rows)
        self.read(False)

    def test_framing_and_same_byte_binding(self):
        rows = self.rows()
        for ending, tail in ((b"\r\n", b""), (b"\n", b"{}\x00ignored\n")):
            self.seal(rows, ending=ending, tail=tail)
            self.read(False)
        self.seal(rows)
        data = self.path.read_bytes()[:-1]
        self.path.write_bytes(data)
        receipt = json.loads(self.receipt.read_text())
        receipt["stream_sha256"] = hashlib.sha256(data).hexdigest()
        self.receipt.write_text(json.dumps(receipt))
        self.read(False)
        self.seal(rows)
        self.path.write_bytes(
            self.path.read_bytes().replace(b'"usage": 100', b'"usage": 200')
        )
        self.read(False)

    def test_native_command_cannot_be_downgraded_but_legacy_remains_readable(self):
        rows = self.rows()
        self.seal(rows)
        del rows[0]["observer"]
        self.path.write_text("".join(json.dumps(row) + "\n" for row in rows))
        self.receipt.unlink()
        self.assertIn("lacks native receipt metadata", self.read(False).stderr)
        rows[0]["command"] = ["make", "kernel-compare"]
        self.path.write_text("".join(json.dumps(row) + "\n" for row in rows))
        self.assertNotIn("observer_completion_sha256", self.read())

    def test_endpoint_controls_are_not_a_unix_capture(self):
        for control in ("\n", "\0", "\x7f"):
            rows = self.rows()
            rows[0]["observer"]["docker_endpoint"] += control
            self.seal(rows)
            self.read(False)

    def test_linked_or_orphaned_receipts_refuse(self):
        self.seal(self.rows())
        other = self.receipt.with_name("saved.json")
        self.receipt.rename(other)
        self.receipt.symlink_to(other)
        self.read(False)
        self.receipt.unlink()
        other.rename(self.receipt)
        self.path.write_text(json.dumps({"type": "environment"}) + "\n")
        self.read(False)


if __name__ == "__main__":
    unittest.main()
