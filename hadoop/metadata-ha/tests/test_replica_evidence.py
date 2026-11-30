import hashlib
import json
from pathlib import Path
import runpy
import sys
import tempfile
import unittest
from unittest.mock import patch

import physical_blocks
import replica_evidence


RUN = "a" * 32
POOL = "BP-123-127.0.0.1-456"
NAME = "/lab/objects/" + RUN + "/0"
BODY = {"bytes": 5, "sha256": hashlib.sha256(b"hello").hexdigest()}
LOCATIONS = ", ".join(
    f"DatanodeInfoWithStorage[172.19.0.{node}:9866,DS-{node},DISK]"
    for node in (10, 11, 12)
)
FSCK = (
    f"/lab/objects/{RUN} <dir>\n"
    f"{NAME} 5 bytes, replicated: replication=3, 2 block(s):  OK\n"
    f"0. {POOL}:blk_101_2 len=2 Live_repl=3  [{LOCATIONS}]\n"
    f"1. {POOL}:blk_102_2 len=3 Live_repl=3  [{LOCATIONS}]\n"
    "Status: HEALTHY\n"
)


def witness():
    fields = {"sequence": 0, "path": NAME, **BODY}
    return {
        RUN: {
            "acks": 1,
            "journal": "".join(
                json.dumps({"event": event, **fields}) + "\n"
                for event in ("attempt", "ack")
            ),
        }
    }


class ReplicaProof(unittest.TestCase):
    def setUp(self):
        self.evidence = replica_evidence.ReplicaEvidence()

    def test_complete_three_replica_readback_and_missing_body(self):
        capture = {"fsck": FSCK, "witnesses": witness(), "blockpool": POOL}
        copies = {node: {NAME: BODY} for node in ("dn1", "dn2", "dn3")}
        report = self.evidence.check("verify", copies=copies, **capture)
        self.assertEqual(report["published_files"], 1)
        self.assertEqual(report["blocks"], 2)
        self.assertEqual(report["logical_body_bytes"], 5)
        self.assertIs(report["all_three_physical_hashes_match"], True)
        for body in (
            {},
            {NAME: dict(BODY, bytes=5.0)},
            {NAME: dict(BODY, sha256="b" * 64)},
        ):
            with self.assertRaisesRegex(RuntimeError, "physical replica bodies"):
                self.evidence.check("verify", copies={**copies, "dn2": body}, **capture)
        with self.assertRaisesRegex(RuntimeError, "physical node coverage"):
            self.evidence.check("verify", copies={"dn1": copies["dn1"]}, **capture)

    def test_malformed_or_incomplete_fsck_rejects(self):
        for broken in (
            FSCK.replace("blk_102", "blk_101"),
            FSCK.replace("len=2", "len=1"),
            FSCK.replace("Live_repl=3", "Live_repl=2"),
            FSCK.replace("172.19.0.12", "172.19.0.11"),
            FSCK.replace(POOL, "BP-different"),
            FSCK.replace("Status: HEALTHY", "Status: CORRUPT"),
        ):
            with self.subTest(fsck=broken), self.assertRaises(RuntimeError):
                self.evidence.check(
                    "plan", fsck=broken, witnesses=witness(), blockpool=POOL
                )

    def test_incomplete_journal_and_different_runtime_count_refuse(self):
        captured = witness()
        captured[RUN]["acks"] = 0
        with self.assertRaisesRegex(RuntimeError, "different counts"):
            self.evidence.check("plan", fsck=FSCK, witnesses=captured, blockpool=POOL)
        captured[RUN]["journal"] = captured[RUN]["journal"].rstrip("\n")
        with self.assertRaisesRegex(RuntimeError, "incomplete HDFS journal"):
            self.evidence.check("plan", fsck=FSCK, witnesses=captured, blockpool=POOL)

    def test_finalized_blocks_are_hashed_in_planned_order(self):
        plan = self.evidence.check(
            "plan", fsck=FSCK, witnesses=witness(), blockpool=POOL
        )
        with tempfile.TemporaryDirectory() as temporary:
            volume = Path(temporary).resolve()
            finalized = volume / POOL / "current/finalized"
            finalized.mkdir(parents=True)
            (finalized / "blk_101").write_bytes(b"he")
            (finalized / "blk_102").write_bytes(b"llo")
            self.assertEqual(
                physical_blocks.read_blocks(plan["files"], volume, POOL), {NAME: BODY}
            )
            (volume / POOL).rename(volume / "BP-old")
            with self.assertRaisesRegex(
                ValueError, "Missing or linked finalized block pool"
            ):
                physical_blocks.read_blocks(plan["files"], volume, POOL)
            (volume / "BP-old").rename(volume / POOL)
            (finalized / "duplicate").mkdir()
            (finalized / "duplicate/blk_101").write_bytes(b"he")
            with self.assertRaisesRegex(ValueError, "duplicate finalized block"):
                physical_blocks.read_blocks(plan["files"], volume, POOL)

    def test_missing_binary_blocks_direct_controller(self):
        script = replica_evidence.ROOT / "scripts/test.py"
        with (
            patch.object(sys, "argv", [str(script), "verify"]),
            patch.object(replica_evidence, "BINARY", script.with_name("missing")),
            patch("subprocess.run", side_effect=AssertionError("unexpected command")),
            self.assertRaisesRegex(RuntimeError, "make build-replica-evidence"),
        ):
            runpy.run_path(str(script), run_name="__main__")


if __name__ == "__main__":
    unittest.main()
