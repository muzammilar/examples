"""Verify the native placement barrier and failed-actor journal gate offline."""

from copy import deepcopy
import json
from pathlib import Path
from subprocess import CalledProcessError
import sys
import tempfile
import unittest

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "scripts"))
import offline_report


class NativePlacement(unittest.TestCase):
    def setUp(self):
        directory = tempfile.TemporaryDirectory()
        self.addCleanup(directory.cleanup)
        self.root = Path(directory.name).resolve()
        self.evidence = self.root / "input.json"
        self.inputs = {
            "status": {
                "osdmap": {"num_osds": 9, "num_up_osds": 9, "num_in_osds": 9},
                "pgmap": {
                    "num_pgs": 2,
                    "pgs_by_state": [{"state_name": "active+clean", "count": 2}],
                },
            },
            "pools": {
                pool: {"size": 3, "min_size": 2}
                for pool in ("labfs_meta", "labfs_data")
            },
            "osd_metadata": [
                {"id": i, "hostname": "ceph" + str(i // 3)} for i in range(9)
            ],
            "pgs": [
                {"pgid": "1.0", "state": "active+clean", "acting": [0, 3, 6]},
                {"pgid": "1.1", "state": "active+clean", "acting": [1, 4, 7]},
            ],
            "quorum_names": ["ceph0", "ceph1", "ceph2"],
        }

    def verify(self, inputs):
        self.evidence.write_text(json.dumps(inputs))
        return offline_report.run("placement", self.evidence, root=self.root)

    def test_native_inventory_requires_every_placement_group(self):
        self.assertEqual(self.verify(self.inputs)["pgs"], self.inputs["pgs"])
        for pgs in ([], self.inputs["pgs"][:1], [self.inputs["pgs"][0]] * 2):
            with self.subTest(pgs=pgs), self.assertRaises(CalledProcessError):
                self.verify(self.inputs | {"pgs": pgs})

    def test_foreign_osd_unreplicated_pg_and_changed_durability_reject(self):
        foreign = deepcopy(self.inputs)
        foreign["osd_metadata"][8]["hostname"] = "outside"
        colocated = deepcopy(self.inputs)
        colocated["pgs"][0]["acting"] = [0, 1, 2]
        durability = deepcopy(self.inputs)
        durability["pools"]["labfs_meta"]["min_size"] = 1
        missing_osd = deepcopy(self.inputs)
        missing_osd["status"]["osdmap"]["num_osds"] = 10
        for invalid in (foreign, colocated, durability, missing_osd):
            with self.subTest(invalid=invalid), self.assertRaises(CalledProcessError):
                self.verify(invalid)

    def test_nul_cannot_hide_trailing_bytes(self):
        self.evidence.write_bytes(json.dumps(self.inputs).encode() + b"\0invalid")
        with self.assertRaises(CalledProcessError) as refusal:
            offline_report.run("placement", self.evidence, root=self.root)
        self.assertFalse(refusal.exception.stdout)

    def test_mount_error_cannot_mask_workload_publication(self):
        log = self.root / "writer.log"
        run = "a" * 32
        failure = (
            b'{"event":"fatal","error":"mount native CephFS client: unavailable"}\n'
        )
        log.write_bytes(failure)
        self.assertIs(
            offline_report.run("blocked-publication", log, run, root=self.root), True
        )
        with self.assertRaises(CalledProcessError):
            offline_report.run("blocked-publication", log, "bad-run", root=self.root)
        for extra in (b'{"event":"ack"}\n', b"torn\0line"):
            log.write_bytes(failure + extra)
            with self.assertRaises(CalledProcessError):
                offline_report.run("blocked-publication", log, run, root=self.root)
