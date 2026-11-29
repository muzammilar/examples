import sys
from pathlib import Path
import unittest

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "scripts"))
from native import closed_replica_proof


class ReplicaQualification(unittest.TestCase):
    def test_dead_copy_does_not_count_as_restored_redundancy(self):
        replicas = [
            {
                "datanodeDetails": {"id": {"uuid": name}},
                "state": "CLOSED",
                "sequenceId": 17,
                "bytesUsed": 1234,
                "keyCount": 2,
            }
            for name in ("a", "b", "c")
        ]
        info = {
            "containerInfo": {"state": "CLOSED", "containerID": 2},
            "replicas": replicas,
        }
        nodes = [
            {
                "id": name,
                "healthState": "HEALTHY" if name != "c" else "DEAD",
                "opState": "IN_SERVICE",
            }
            for name in ("a", "b", "c")
        ]
        proof = closed_replica_proof(info, nodes)
        self.assertFalse(proof["stable"])
        self.assertEqual(proof["healthy_closed_ids"], ["a", "b"])

    def test_stale_sequence_does_not_pass_as_three_good_copies(self):
        replicas = [
            {
                "datanodeDetails": {"id": {"uuid": name}},
                "state": "CLOSED",
                "sequenceId": 17 if name != "c" else 16,
                "bytesUsed": 1234,
                "keyCount": 2,
            }
            for name in ("a", "b", "c")
        ]
        info = {
            "containerInfo": {"state": "CLOSED", "containerID": 2},
            "replicas": replicas,
        }
        nodes = [
            {"id": name, "healthState": "HEALTHY", "opState": "IN_SERVICE"}
            for name in ("a", "b", "c")
        ]
        self.assertFalse(closed_replica_proof(info, nodes)["stable"])


class VerifierResultQualification(unittest.TestCase):
    def test_zero_process_exit_cannot_override_failed_native_document(self):
        from native import replica_verification_summary

        document = {"pass": False, "keys": []}
        self.assertFalse(replica_verification_summary(document, [])["passed"])


if __name__ == "__main__":
    unittest.main()
