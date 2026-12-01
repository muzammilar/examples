"""Offline admission controls; no command may contact Kubernetes or Docker."""

import ast
import copy
import json
import os
from pathlib import Path
import subprocess
import unittest
from unittest.mock import patch

from operation_evidence import BINARY, ROOT, OperationEvidence


def pods():
    # Shape is projected from the example's saved six database Pods; values are synthetic.
    return [
        {
            "metadata": {"name": f"orders-{role}-{n}", "uid": f"uid-{role}-{n}"},
            "spec": {"nodeName": "starrocks-operator-worker" + ("", "2", "3")[n]},
            "status": {
                "containerStatuses": [{"containerID": f"containerd://{role}-{n}"}]
            },
        }
        for role in ("fe", "be")
        for n in range(3)
    ]


@unittest.skipUnless(
    BINARY.is_file() or os.getenv("STARROCKS_OPERATION_EVIDENCE_REQUIRED"),
    "Build operation evidence first",
)
class OperationAdmission(unittest.TestCase):
    def setUp(self):
        self.native = OperationEvidence()

    def test_per_worker_placement_and_duplicate_pod(self):
        before = pods()
        self.assertTrue(self.native.check("placement", pods=before))
        before[1]["spec"]["nodeName"] = before[0]["spec"]["nodeName"]
        with self.assertRaisesRegex(RuntimeError, "one fe per worker"):
            self.native.check("placement", pods=before)
        with self.assertRaisesRegex(RuntimeError, "Duplicate"):
            self.native.check("placement", pods=pods() + [pods()[0]])

    def test_initial_placement_rejects_foreign_workers_and_substituted_names(self):
        foreign = pods()
        for pod in foreign:
            pod["spec"]["nodeName"] = "foreign-" + pod["spec"]["nodeName"]
        substituted = pods()
        substituted[1]["metadata"]["name"] = "orders-fe-foreign"
        for sample in (foreign, substituted):
            with self.subTest(sample=sample), self.assertRaises(RuntimeError):
                self.native.check("placement", pods=sample)
        scaled = pods() + [
            dict(
                metadata=dict(name=f"orders-be-{n}"),
                spec=dict(nodeName="starrocks-operator-worker"),
            )
            for n in (3, 4)
        ]
        with self.assertRaises(RuntimeError):
            self.native.check("placement", pods=scaled)

    def test_unrelated_uid_or_container_restart_never_passes(self):
        before = pods()
        for mutation in ("uid", "container"):
            after = copy.deepcopy(before)
            if mutation == "uid":
                after[0]["metadata"]["uid"] = "replacement"
            else:
                after[0]["status"]["containerStatuses"][0][
                    "containerID"
                ] = "replacement"
            with self.assertRaisesRegex(
                RuntimeError, "unrelated database member restarted"
            ):
                self.native.check(
                    "survivors",
                    before=before,
                    after=after,
                    case_mode="scale-out",
                    details={},
                )

    def test_expected_exclusions_keep_exact_unaffected_identity(self):
        before = pods()
        all_names = {p["metadata"]["name"] for p in before}
        cases = [
            ("scale-up", {}, {f"orders-be-{n}" for n in range(3)}),
            ("scale-down", {}, {f"orders-be-{n}" for n in range(3)}),
            ("rolling-restart", {}, {f"orders-be-{n}" for n in range(3)}),
            ("chaos-operator", {}, {f"orders-be-{n}" for n in range(3)}),
            ("chaos-write-quorum", {}, {"orders-be-1", "orders-be-2"}),
            (
                "chaos-node",
                {"target_node": "starrocks-operator-worker"},
                {"orders-fe-0", "orders-be-0"},
            ),
            (
                "drain-test",
                {"target_node": "starrocks-operator-worker"},
                {"orders-fe-0", "orders-be-0"},
            ),
            ("failover", {"target_pod": "orders-be-2"}, {"orders-be-2"}),
            ("chaos-fe-leader", {"target_pod": "orders-fe-0"}, {"orders-fe-0"}),
            ("disk-failure", {"target_pod": "orders-be-2"}, {"orders-be-2"}),
            ("scale-out", {}, set()),
            ("scale-in", {}, set()),
            ("chaos-network", {}, set()),
        ]
        for mode, details, excluded in cases:
            with self.subTest(mode=mode):
                after = [p for p in before if p["metadata"]["name"] not in excluded]
                actual = self.native.check(
                    "survivors",
                    before=before,
                    after=after,
                    case_mode=mode,
                    details=details,
                )
                self.assertEqual(set(actual), all_names - excluded)
                for pod in after:
                    name = pod["metadata"]["name"]
                    self.assertEqual(
                        actual[name],
                        {
                            "pod_uid": pod["metadata"]["uid"],
                            "container_ids": [
                                pod["status"]["containerStatuses"][0]["containerID"]
                            ],
                        },
                    )

    def test_stale_binary_is_refused_before_any_native_mutation(self):
        with patch(
            "operation_evidence.subprocess.check_output", return_value="not-current"
        ):
            with self.assertRaisesRegex(RuntimeError, "Stale operation"):
                OperationEvidence()
        with patch(
            "operation_evidence.identity", return_value=("changed", "changed")
        ), patch("operation_evidence.subprocess.run") as command:
            with self.assertRaisesRegex(RuntimeError, "changed during"):
                self.native.check("placement", pods=pods())
            command.assert_not_called()

    def test_request_framing_is_bounded_and_does_not_accept_a_valid_prefix(self):
        for body in (
            b'{"mode":"placement","pods":[]}\0ignored',
            b"{}" + b" " * (16 * 1024 * 1024),
        ):
            result = subprocess.run(
                [BINARY], input=body, capture_output=True, env={}, timeout=15
            )
            self.assertNotEqual(result.returncode, 0)
            self.assertFalse(result.stdout)

    def test_active_readiness_waits_preserve_native_then_physical_order(self):
        source = ast.parse((ROOT / "scripts/operations.py").read_text())
        function = next(
            n
            for n in source.body
            if isinstance(n, ast.FunctionDef) and n.name == "native_ready"
        )
        events = []
        front = [
            {
                "Id": str(n),
                "IP": f"fe{n}",
                "Alive": "true",
                "Role": "LEADER" if n == 0 else "FOLLOWER",
            }
            for n in range(3)
        ]
        back = [
            {"BackendId": str(n), "IP": f"be{n}", "Alive": "true"} for n in range(3)
        ]

        def metadata(query):
            events.append(query)
            if query == "SHOW FRONTENDS":
                return front
            if query == "SHOW BACKENDS":
                return back
            return [
                {"BE_ID": str(n), "NAME": "sync_tablet_meta", "VALUE": "true"}
                for n in range(3)
            ]

        def wait(predicate, description, **kwargs):
            events.append(description)
            self.assertTrue(predicate())

        scope = {
            "admission": self.native,
            "be_count": lambda: 3,
            "metadata": metadata,
            "wait": wait,
            "tool": lambda *a, **k: events.append(a[0]),
        }
        exec(
            compile(
                ast.Module(body=[function], type_ignores=[]), "native_ready", "exec"
            ),
            scope,
        )
        scope["native_ready"]()
        self.assertEqual(
            events[:3], ["native membership", "SHOW FRONTENDS", "SHOW BACKENDS"]
        )
        self.assertEqual(
            events[3:5],
            ["physical tablet copies and backend query readiness", "replica-health"],
        )


if __name__ == "__main__":
    unittest.main()
