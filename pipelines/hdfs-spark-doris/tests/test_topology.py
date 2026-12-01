import json
from pathlib import Path
import sys
import tempfile
import unittest
from unittest.mock import patch

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "scripts"))
import phase_evidence
import topology


class TabletTests(unittest.TestCase):
    def fixture(self):
        frontends = [
            dict(
                Name=f"fe-{i}",
                Host=f"doris-fe-{i}",
                Alive="true",
                Role="FOLLOWER",
                IsMaster="true" if i == 0 else "false",
            )
            for i in range(3)
        ]

        def tablets(start):
            return [
                dict(TabletId=str(t), BackendId=str(b), Version="2", State="NORMAL")
                for t in range(start, start + 3)
                for b in range(3)
            ]

        return {
            "SHOW FRONTENDS": frontends,
            "SHOW BACKENDS": [
                dict(Host=f"doris-be-{i}", Alive="true", BackendId=str(i))
                for i in range(3)
            ],
            "SHOW TABLETS FROM pipeline.orders": tablets(100),
            "SHOW TABLETS FROM pipeline.regions": tablets(200),
        }

    def check(self, data):
        with tempfile.TemporaryDirectory() as directory:
            path = Path(directory) / "native.log"
            path.write_text(
                "Container oracle Creating\n"
                + "\n".join(json.dumps(dict(query=k, rows=v)) for k, v in data.items())
            )
            return topology.check_doris(path)

    def test_three_current_copies(self):
        self.assertEqual(self.check(self.fixture())["current_replicas"], 18)

    def test_stale_copy_is_not_a_pass(self):
        data = self.fixture()
        data["SHOW TABLETS FROM pipeline.orders"][0]["Version"] = "1"
        with self.assertRaises(ValueError):
            self.check(data)

    def test_tablet_placement_must_match_native_backend_members(self):
        data = self.fixture()
        data["SHOW TABLETS FROM pipeline.orders"][0]["BackendId"] = "unregistered"
        with self.assertRaisesRegex(ValueError, "three live backends"):
            self.check(data)

    def test_distinct_backend_ids_require_distinct_hosts(self):
        data = self.fixture()
        backends = data["SHOW BACKENDS"]
        backends[1]["Host"] = backends[0]["Host"]
        with self.assertRaisesRegex(ValueError, "topology field: Host"):
            self.check(data)

    def test_duplicate_backend_is_not_three_copies(self):
        data = self.fixture()
        data["SHOW TABLETS FROM pipeline.orders"][0]["BackendId"] = "1"
        with self.assertRaises(ValueError):
            self.check(data)


FSCK = (
    "0. BP-123:blk_80_5 len=64 Live_repl=3\n"
    "Status: HEALTHY\n"
    " Total blocks (validated):\t1 (avg. block size 64 B)\n"
)


class HdfsReplicaTests(unittest.TestCase):
    def test_summary_count_must_match_all_distinct_healthy_blocks(self):
        self.assertIs(
            phase_evidence.check("hdfs-recovered", request={"fsck": FSCK}), True
        )
        for text in (
            FSCK.replace("Live_repl=3", "Live_repl=2"),
            FSCK.replace("validated):\t1", "validated):\t2"),
            FSCK + FSCK.splitlines()[0] + "\n",
            FSCK.replace("Status: HEALTHY", "other Status: HEALTHY"),
        ):
            with self.subTest(text=text):
                self.assertIs(
                    phase_evidence.check("hdfs-recovered", request={"fsck": text}),
                    False,
                )

    def test_physical_body_replay_rejects_missing_wrong_and_invalid_hashes(self):
        copies = {
            role: [dict(block="blk_80", bytes=64, sha256="a" * 64)]
            for role in ("dn1", "dn2", "dn3")
        }
        request = {"fsck": FSCK, "copies": copies}
        self.assertEqual(
            phase_evidence.check("hdfs-replicas", request=request),
            {"published_blocks": 1, "bytes_read": 192, "physical_copies": 3},
        )
        for records, error in (
            ([], "missing from"),
            ([dict(block="blk_80", bytes=64, sha256="b" * 64)], "bodies differ"),
            ([dict(block="blk_80", bytes=64, sha256="invalid")], "physical block"),
        ):
            copies["dn3"] = records
            with self.subTest(records=records), self.assertRaisesRegex(
                ValueError, error
            ):
                phase_evidence.check("hdfs-replicas", request=request)

    def test_live_reader_executes_only_the_checked_data_node_container(self):
        with tempfile.TemporaryDirectory() as directory:
            base = Path(directory)
            transport = []
            current = ""

            def compose(*args):
                nonlocal current
                self.assertEqual(args[:2], ("ps", "--quiet"))
                current = args[2][-1] * 64
                return current[:12] + "\n"

            def inspect(identifier, role):
                self.assertTrue(current.startswith(identifier))
                return {
                    "Id": current,
                    "Config": {
                        "Labels": {
                            "com.docker.compose.project.working_dir": str(
                                topology.lab.ROOT
                            )
                        }
                    },
                }

            def output(*args, **kwargs):
                self.assertEqual(args[:3], ("docker", "exec", current))
                transport.append(current)
                return json.dumps([dict(block="blk_80", bytes=64, sha256="f" * 64)])

            with (
                patch.object(topology.lab, "hdfs", return_value=FSCK),
                patch.object(topology.lab, "compose", compose),
                patch.object(topology.lab, "owned", inspect),
                patch.object(topology.lab, "output", output),
            ):
                self.assertEqual(topology.hdfs_replicas(base)["bytes_read"], 192)
            self.assertEqual(transport, [digit * 64 for digit in "123"])
