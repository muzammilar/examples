"""Synthetic API contradictions and controller wait ordering; no cluster calls."""

import copy
import json
from pathlib import Path
import subprocess
import unittest
from unittest.mock import patch

from operator_fixture import fixture
import operator_state
import runtime


class MakeContext(unittest.TestCase):
    def test_down_keeps_the_example_context_under_make_overrides(self):
        root = Path(__file__).resolve().parents[1]
        command = ["make", "-n", "down"]
        original = subprocess.check_output(command, cwd=root, text=True)
        changed = subprocess.check_output(
            [
                *command,
                "CURDIR=/outside-fixture",
                "PROJECT_DIR=/outside-fixture",
                "CLUSTER_NAME=foreign",
                "KUBECONFIG=/outside-fixture/kubeconfig",
                "NAMESPACE=foreign",
                "KUBECTL=unqualified-kubectl",
                "HELM=unqualified-helm",
                "RUN=unqualified-command",
            ],
            cwd=root,
            text=True,
        )
        self.assertEqual(changed, original)
        config = root / "results/kubeconfig"
        self.assertIn(
            f'kubectl --kubeconfig "{config}" --context kind-greptime-operator',
            changed,
        )
        self.assertIn(
            f'helm --kubeconfig "{config}" --kube-context kind-greptime-operator',
            changed,
        )


class OperatorState(unittest.TestCase):
    def test_healthy_state_and_supported_stale_cr_observed_generation(self):
        value = fixture()
        value["cr"]["status"]["observedGeneration"] = 1
        self.assertTrue(operator_state.evaluate("converged", value))
        self.assertTrue(runtime.desired_pods_match(value["cr"], value["pods"]))
        self.assertTrue(runtime.ready(value["pods"][0]))
        value["pods"][0]["spec"]["containers"][0][
            "image"
        ] = "docker.io/greptime/greptimedb:v1.3.1"
        self.assertTrue(operator_state.evaluate("converged", value))

    def test_contradictory_or_partial_objects_never_converge(self):
        mutations = [
            lambda s: s["controllers"].clear(),
            lambda s: s["controllers"].pop(0),
            lambda s: s["controllers"].append(copy.deepcopy(s["controllers"][0])),
            lambda s: s["controllers"][0]["status"].update(observedGeneration=3),
            lambda s: s["controllers"][1]["status"].update(currentRevision="old"),
            lambda s: s["controllers"][1]["status"].pop("currentRevision"),
            lambda s: s["controllers"][0]["spec"].update(replicas=2),
            lambda s: s["controllers"][2]["status"].update(replicas=3),
            lambda s: s["controllers"][2]["status"].pop("replicas"),
            lambda s: s["cr"]["status"]["meta"].update(readyReplicas=2),
            lambda s: s["pods"][0]["metadata"].update(
                deletionTimestamp="2026-11-30T00:00:00Z"
            ),
            lambda s: s["pods"][0]["status"]["conditions"][0].update(status="False"),
            lambda s: s["pods"][0]["spec"]["containers"][0].update(
                image="greptime/greptimedb:v1.3.0"
            ),
            lambda s: s["pods"][0]["spec"]["containers"][0].update(
                image="unrelated.invalid/foreign:v1.3.1"
            ),
            lambda s: s["pods"][0]["spec"]["containers"][0]["resources"][
                "limits"
            ].update(cpu="2"),
            lambda s: s["pods"][0]["metadata"]["annotations"].clear(),
            lambda s: s["pods"].pop(0),
            lambda s: s["pods"].append(copy.deepcopy(s["pods"][0])),
            lambda s: s["pods"][0]["status"]["conditions"].append(
                {"type": "Ready", "status": "False"}
            ),
        ]
        for mutate in mutations:
            value = fixture()
            mutate(value)
            with self.subTest(mutation=mutate):
                self.assertFalse(operator_state.evaluate("converged", value))

    def test_controller_kinds_must_match_the_pinned_role(self):
        for index in range(3):
            value = fixture()
            controller = value["controllers"][index]
            controller["kind"] = (
                "Deployment" if controller["kind"] == "StatefulSet" else "StatefulSet"
            )
            controller["status"].update(currentRevision="r4", updateRevision="r4")
            with self.subTest(role=controller["metadata"]["name"]):
                self.assertFalse(operator_state.evaluate("converged", value))

    def test_malformed_payloads_fail_closed(self):
        for bad in (True, -1, 1.0, "3"):
            value = fixture()
            value["cr"]["spec"]["meta"]["replicas"] = bad
            with self.subTest(value=bad), self.assertRaises(RuntimeError):
                operator_state.evaluate("converged", value)
        with self.assertRaises(RuntimeError):
            operator_state.evaluate("converged", {})

    def test_wait_never_queries_native_regions_before_kubernetes_convergence(self):
        value = fixture()
        value["controllers"] = []
        with (
            patch.object(
                runtime,
                "kubectl",
                side_effect=[json.dumps(value["cr"]), json.dumps({"items": []})],
            ),
            patch.object(runtime, "pods", return_value=value["pods"]),
            patch.object(runtime, "query") as query,
            patch.object(runtime, "wait_baseline") as baseline,
            patch.object(runtime.time, "monotonic", side_effect=[0, 0, 2]),
            patch.object(runtime.time, "sleep"),
        ):
            with self.assertRaisesRegex(RuntimeError, "did not converge"):
                runtime.wait_cluster(timeout=1)
            query.assert_not_called()
            baseline.assert_not_called()

    def test_wait_does_not_accept_empty_or_dead_native_regions(self):
        value = fixture()
        for regions in ([], [["DEAD"]]):
            with (
                patch.object(
                    runtime,
                    "kubectl",
                    side_effect=[
                        json.dumps(value["cr"]),
                        json.dumps({"items": value["controllers"]}),
                    ],
                ),
                patch.object(runtime, "pods", return_value=value["pods"]),
                patch.object(runtime, "query", return_value=regions),
                patch.object(runtime, "wait_baseline") as baseline,
                patch.object(runtime.time, "monotonic", side_effect=[0, 0, 2]),
                patch.object(runtime.time, "sleep"),
            ):
                with self.assertRaisesRegex(RuntimeError, "did not converge"):
                    runtime.wait_cluster(timeout=1)
                baseline.assert_not_called()

    def test_wait_requires_native_alive_then_complete_baseline(self):
        value = fixture()
        calls = []

        def query(sql):
            calls.append("regions")
            return [["ALIVE"]]

        def baseline():
            calls.append("baseline")
            raise RuntimeError("baseline incomplete")

        with (
            patch.object(
                runtime,
                "kubectl",
                side_effect=[
                    json.dumps(value["cr"]),
                    json.dumps({"items": value["controllers"]}),
                ],
            ),
            patch.object(runtime, "pods", return_value=value["pods"]),
            patch.object(runtime, "query", side_effect=query),
            patch.object(runtime, "wait_baseline", side_effect=baseline),
        ):
            with self.assertRaisesRegex(RuntimeError, "baseline incomplete"):
                runtime.wait_cluster()
        self.assertEqual(calls, ["regions", "baseline"])
