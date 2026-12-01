"""Exercise tablet and worker admission without a Kubernetes client."""

import copy
import unittest

from resource_evidence import ResourceEvidence


def topology():
    return {
        "frontends": [
            {
                "Name": f"fe-{i}",
                "Host": f"10.0.0.{i}",
                "Alive": "true",
                "Role": "FOLLOWER",
                "IsMaster": "true" if i == 1 else "false",
            }
            for i in range(1, 4)
        ],
        "backends": [
            {"BackendId": str(i), "Host": f"be-{i}", "Alive": "true"}
            for i in range(1, 4)
        ],
        "replicas": [
            {
                "TabletId": str(tablet),
                "ReplicaId": str(tablet * 10 + backend),
                "BackendId": str(backend),
                "Version": "1",
                "State": "NORMAL",
                "LstFailedVersion": "-1",
            }
            for tablet in range(1, 9)
            for backend in range(1, 4)
        ],
        "pods": [
            {
                "role": role,
                "name": f"orders-{prefix}-{i}",
                "worker": "doris-kubernetes-operator-worker" + suffix,
                "claims": [f"storage-{prefix}-{i}"],
            }
            for role, prefix in (("frontend", "fe"), ("backend", "be"))
            for i, suffix in enumerate(("", "2", "3"))
        ],
    }


class TopologyChecks(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.native = ResourceEvidence()

    def test_three_voters_and_three_replicas_per_tablet(self):
        self.assertEqual(
            self.native.topology(topology()),
            {
                "voting_frontends": 3,
                "leaders": 1,
                "backends": 3,
                "tablets": 8,
                "replica_records": 24,
                "copies_per_tablet": 3,
                "versions_agree": True,
            },
        )

    def test_duplicate_backend_and_matching_duplicate_tablet_owners_are_rejected(self):
        value = topology()
        value["backends"][2]["BackendId"] = "2"
        for replica in value["replicas"]:
            if replica["BackendId"] == "3":
                replica["BackendId"] = "2"
        with self.assertRaisesRegex(ValueError, "distinct live backends"):
            self.native.topology(value)

    def test_rejects_duplicate_voters_and_inconsistent_replica_metadata(self):
        for group, column, replacement in (
            ("frontends", "Name", "fe-2"),
            ("frontends", "IsMaster", "maybe"),
            ("replicas", "ReplicaId", "12"),
            ("replicas", "Version", "2"),
            ("replicas", "Version", "1.0"),
            ("replicas", "LstFailedVersion", "1"),
            ("replicas", "BackendId", "4"),
        ):
            value = topology()
            value[group][0][column] = replacement
            with self.subTest(group=group, column=column), self.assertRaises(
                ValueError
            ):
                self.native.topology(value)

    def test_own_workers_and_distinct_persistent_claims_are_required(self):
        fixture = topology()
        for field, replacement in (
            ("worker", "foreign-worker"),
            ("name", "foreign-fe-0"),
            ("claims", ["storage-fe-1"]),
            ("claims", []),
        ):
            value = copy.deepcopy(fixture)
            value["pods"][0][field] = replacement
            with self.subTest(field=field, replacement=replacement), self.assertRaises(
                ValueError
            ):
                self.native.topology(value)
