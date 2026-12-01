import json
from pathlib import Path
import tempfile
import unittest
from unittest.mock import patch

import backend_recovery
import resource_evidence
import topology


def topology_observation():
    return {
        "frontends": [
            {
                "Name": f"fe-{n}",
                "Host": f"172.30.42.1{n}",
                "Alive": "true",
                "Join": "true",
                "Role": "FOLLOWER",
                "IsMaster": str(n == 1).lower(),
                "ClusterId": "21",
            }
            for n in range(1, 4)
        ],
        "backends": [
            {
                "BackendId": str(n),
                "Host": f"172.30.42.2{n}",
                "Alive": "true",
                "SystemDecommissioned": "false",
            }
            for n in range(1, 4)
        ],
        "replicas": [
            {
                "TabletId": str(tablet),
                "ReplicaId": str(tablet * 10 + backend),
                "BackendId": str(backend),
                "Version": "5",
                "State": "NORMAL",
                "LstFailedVersion": "-1",
            }
            for tablet in range(1, 9)
            for backend in range(1, 4)
        ],
    }


def stopped_container(root="/local/doris"):
    return {
        "Id": "b" * 64,
        "Name": "/doris-replicated-orders-be1-1",
        "Config": {
            "Labels": {
                "com.docker.compose.project": "doris-replicated-orders",
                "com.docker.compose.service": "be1",
                "com.docker.compose.project.working_dir": str(root),
            }
        },
        "State": {
            "Status": "exited",
            "Running": False,
            "Paused": False,
            "Restarting": False,
            "OOMKilled": False,
            "Pid": 0,
            "ExitCode": 137,
            "StartedAt": "2026-11-26T21:31:07.031105927Z",
            "FinishedAt": "2026-11-26T21:33:38.685281219Z",
        },
    }


class RecoveryEvidence(unittest.TestCase):
    def setUp(self):
        self.checker = resource_evidence.ResourceEvidence()

    def test_topology_requires_distinct_joined_members_and_body_versions(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory).resolve()
            path = root / "results/topology.json"
            path.parent.mkdir()
            with patch.object(resource_evidence, "ROOT", root):
                path.write_text(json.dumps(topology_observation()))
                receipt = self.checker.check("topology", path=path)
                self.assertEqual(
                    (receipt["tablets"], receipt["replica_records"]), (8, 24)
                )
                for table, row, field, invalid in (
                    ("frontends", 1, "ClusterId", "22"),
                    ("frontends", 1, "Name", "fe-1"),
                    ("backends", 2, "Host", "172.30.42.24"),
                    ("backends", 2, "BackendId", "2"),
                    ("replicas", 1, "ReplicaId", "11"),
                    ("replicas", 1, "Version", "6"),
                    ("replicas", 1, "LstFailedVersion", "7"),
                ):
                    with self.subTest(table=table, field=field):
                        observation = topology_observation()
                        observation[table][row][field] = invalid
                        path.write_text(json.dumps(observation))
                        with self.assertRaises(RuntimeError):
                            self.checker.check("topology", path=path)

    def test_native_table_transport_refuses_ambiguous_columns_and_torn_rows(self):
        for output in ("A\tA\n1\t2\n", "A\tB\n1\n", "A\n1\t2\n"):
            with self.subTest(output=output):
                with patch.object(
                    topology.subprocess, "check_output", return_value=output
                ):
                    with self.assertRaises(RuntimeError):
                        topology.query("SHOW BACKENDS")

    def test_outage_attempt_requires_real_oracle_success_inside_deadline(self):
        result = {
            "orders": 1000000,
            "amount_cents": 599500000,
            "expected_revision": 1,
            "fixed_replica_index": -1,
            "missing": 0,
            "wrong": 0,
            "fetch_verify_ms": 2.0,
            "query_and_fetch_verify_ms": 3.0,
        }
        success = {
            "code": 0,
            "elapsed_since_fault_s": 2.0,
            "duration_s": 1.0,
            "stdout": json.dumps(result),
            "stderr": "",
        }
        check = self.checker.check_observation
        self.assertEqual(check("outage-attempt", success), result)
        self.assertIsNone(check("outage-attempt", success | {"code": 1, "stdout": ""}))
        for invalid in (
            {"elapsed_since_fault_s": 90.001},
            {"duration_s": 3.0},
            {"stdout": "{}"},
            {"stdout": json.dumps(result | {"orders": 1000000.0})},
            {"code": 1, "stderr": "wrong order at position 23"},
        ):
            with self.subTest(invalid=invalid), self.assertRaises(RuntimeError):
                check("outage-attempt", success | invalid)

    def test_later_state_cannot_swap_the_killed_backend_or_its_incarnation(self):
        killed = stopped_container()
        selected = killed | {
            "State": killed["State"] | {"Status": "running", "Running": True, "Pid": 7}
        }
        input = {"root": "/local/doris", "selected": selected, "killed": killed}
        check = self.checker.check_observation
        self.assertIs(check("backend-outage", input | {"after": killed}), True)
        for field, value in (
            ("FinishedAt", "2026-11-26T21:33:38.685281220Z"),
            ("OOMKilled", True),
            ("Running", True),
        ):
            with self.subTest(field=field), self.assertRaises(RuntimeError):
                after = killed | {"State": killed["State"] | {field: value}}
                check("backend-outage", input | {"after": after})
        with self.assertRaisesRegex(RuntimeError, "changed incarnation"):
            check("backend-outage", input | {"after": killed | {"Id": "c" * 64}})
        with self.assertRaisesRegex(RuntimeError, "differs from the selected"):
            check("backend-outage", input | {"killed": killed | {"Id": "c" * 64}})

    def test_same_named_foreign_checkout_refuses_before_any_mutation(self):
        snapshot = stopped_container("/other/checkout")
        snapshot["State"].update(Status="running", Running=True, Pid=7)
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory).resolve()
            with (
                patch.object(backend_recovery, "ROOT", root),
                patch.object(backend_recovery.Path, "cwd", return_value=root),
                patch.object(
                    backend_recovery, "inspect_backend", return_value=snapshot
                ),
                patch.object(backend_recovery.Path, "mkdir"),
            ):
                run = backend_recovery.subprocess.run
                with patch.object(
                    backend_recovery.subprocess, "run", wraps=run
                ) as commands:
                    with self.assertRaisesRegex(
                        RuntimeError, "backend container identity"
                    ):
                        backend_recovery.main()
                self.assertTrue(
                    all(
                        call.args[0][0] == resource_evidence.BINARY
                        for call in commands.call_args_list
                    )
                )
