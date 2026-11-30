"""An equal historical hash must not conceal changed or stale etcd members."""

from copy import deepcopy
import unittest

from scripts.metadata_audit import evaluate


class CurrentMetadata(unittest.TestCase):
    def setUp(self):
        self.status = []
        self.native = []
        for i in range(3):
            endpoint = f"http://etcd{i}:2379"
            header = {
                "revision": 10,
                "member_id": 18_446_744_073_709_551_610 + i,
                "cluster_id": 9_223_372_036_854_775_809,
                "raft_term": 3,
            }
            self.status.append({"Endpoint": endpoint, "Status": {"header": header}})
            self.native.append(
                {
                    "Endpoint": endpoint,
                    "HashKV": {"hash": 123, "hash_revision": 10, "header": dict(header)},
                }
            )

    def verify(self, native):
        return evaluate("metadata-proof", {"status": self.status, "native": native})

    def test_healthy_roster_keeps_exact_64_bit_ids(self):
        self.assertEqual(evaluate("metadata-revision", self.status), 10)
        proof = self.verify(self.native[::-1])
        self.assertEqual(proof["native"], self.native[::-1])
        self.assertEqual(proof["status"], self.status)
        self.assertTrue(proof["current_revision_on_all_members"])

    def test_historical_hashes_do_not_qualify_a_lagging_member(self):
        changed = deepcopy(self.native)
        changed[0]["HashKV"]["hash_revision"] = 9
        with self.assertRaisesRegex(RuntimeError, "historical hashes"):
            self.verify(changed)
        self.status[0]["Status"]["header"]["revision"] = 9
        with self.assertRaisesRegex(RuntimeError, "current metadata state"):
            evaluate("metadata-revision", self.status)

    def test_changed_member_at_same_revision_is_rejected(self):
        changed = deepcopy(self.native)
        changed[0]["HashKV"]["header"]["member_id"] -= 1
        with self.assertRaisesRegex(RuntimeError, "historical hashes"):
            self.verify(changed)
        changed[0]["Endpoint"] = changed[1]["Endpoint"]
        with self.assertRaisesRegex(RuntimeError, "duplicate etcd endpoint"):
            self.verify(changed)

    def test_same_revision_with_different_hashes_is_rejected(self):
        self.native[0]["HashKV"]["hash"] = 999
        with self.assertRaisesRegex(RuntimeError, "replicas differ"):
            self.verify(self.native)
