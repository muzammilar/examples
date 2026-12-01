"""Validate exactly which Doris container and storage identities survived a fault."""

from copy import deepcopy
import unittest

from resource_evidence import ResourceEvidence


def backend_status(pod):
    return pod["status"]["containerStatuses"][0]


class RecoveryEvidenceTests(unittest.TestCase):
    def setUp(self):
        self.check = ResourceEvidence().recovery
        self.pods = []
        for role, component in (("backend", "be"), ("frontend", "fe")):
            for index, suffix in enumerate(("worker", "worker2", "worker3")):
                name = f"orders-{component}-{index}"
                self.pods.append(
                    {
                        "metadata": {
                            "name": name,
                            "namespace": "doris-lab",
                            "uid": f"pod-{name}",
                            "labels": {"lab.example/role": role},
                        },
                        "spec": {"nodeName": f"doris-kubernetes-operator-{suffix}"},
                        "status": {
                            "containerStatuses": [
                                {
                                    "name": component,
                                    "containerID": f"containerd://{len(self.pods):064x}",
                                    "ready": True,
                                    "restartCount": 0,
                                    "state": {
                                        "running": {"startedAt": "2026-11-27T03:15:15Z"}
                                    },
                                }
                            ]
                        },
                    }
                )
        self.claims = [
            {
                "metadata": {
                    "name": f"claim-{n}",
                    "uid": f"store-{n}",
                    "namespace": "doris-lab",
                }
            }
            for n in range(6)
        ]
        self.plan = self.check("plan", pods=self.pods, claims=self.claims)
        self.target = self.plan["selected"]

    def restarted_pod(self):
        pod = deepcopy(self.pods[0])
        backend_status(pod).update(
            containerID="containerd://" + "f" * 64,
            restartCount=1,
            lastState={
                "terminated": {
                    "containerID": self.target["container"],
                    "exitCode": 137,
                    "reason": "Error",
                    "startedAt": self.target["start"],
                }
            },
            state={"running": {"startedAt": "2026-11-27T03:18:17Z"}},
        )
        return pod

    def retained(self, pods, claims=None, restarted=None):
        return self.check(
            "retained",
            before=self.plan["before"],
            before_claims=self.plan["claims"],
            pods=pods,
            claims=self.claims if claims is None else claims,
            restarted=restarted,
        )

    def test_ready_restarted_backend_binds_previous_runtime_id(self):
        self.assertIsNone(
            self.check("restarted", selected=self.target, pod=self.pods[0])
        )
        pod = self.restarted_pod()
        backend_status(pod)["ready"] = False
        self.assertIsNone(self.check("restarted", selected=self.target, pod=pod))
        backend_status(pod)["ready"] = True
        proof = self.check("restarted", selected=self.target, pod=pod)
        self.assertEqual(proof["status"], backend_status(pod))
        self.assertTrue(self.retained([pod, *self.pods[1:]], restarted=proof["member"]))

    def test_forged_oom_or_previous_exit_cannot_prove_the_injected_kill(self):
        for field, bad in (
            ("reason", "OOMKilled"),
            ("containerID", "containerd://" + "1" * 64),
            ("exitCode", 137.0),
            ("startedAt", "2026-11-27T03:14:15Z"),
        ):
            with self.subTest(field=field), self.assertRaisesRegex(
                ValueError, "no SIGKILL"
            ):
                pod = self.restarted_pod()
                backend_status(pod)["lastState"]["terminated"][field] = bad
                self.check("restarted", selected=self.target, pod=pod)

    def test_extra_restart_or_pod_replacement_refuses(self):
        pod = self.restarted_pod()
        backend_status(pod)["restartCount"] = 2
        with self.assertRaisesRegex(ValueError, "restart counter"):
            self.check("restarted", selected=self.target, pod=pod)
        pod["metadata"]["uid"] = "replacement"
        with self.assertRaisesRegex(ValueError, "replaced or moved"):
            self.check("restarted", selected=self.target, pod=pod)

    def test_stale_cri_cannot_authorize_fault(self):
        status = {
            "id": self.target["id"],
            "state": "CONTAINER_RUNNING",
            "metadata": {"name": "be", "attempt": 0},
            "labels": {
                "io.kubernetes.pod.uid": self.target["uid"],
                "io.kubernetes.pod.name": self.target["name"],
                "io.kubernetes.pod.namespace": "doris-lab",
                "io.kubernetes.container.name": "be",
            },
        }
        self.assertTrue(self.check("cri", selected=self.target, status=status))
        for replaced in (
            {"id": "5" * 64},
            {"state": "CONTAINER_EXITED"},
            {"metadata": {"name": "be", "attempt": 1}},
        ):
            with self.subTest(replaced=replaced), self.assertRaisesRegex(
                ValueError, "does not match"
            ):
                self.check("cri", selected=self.target, status=status | replaced)

    def test_controller_restart_rejects_database_process_or_pvc_changes(self):
        self.assertTrue(self.retained(self.pods))
        with self.assertRaisesRegex(ValueError, "identity changed"):
            self.retained([self.restarted_pod(), *self.pods[1:]])
        claims = deepcopy(self.claims)
        claims[0]["metadata"]["uid"] = "new-pvc"
        with self.assertRaisesRegex(ValueError, "identity changed"):
            self.retained(self.pods, claims)

    def test_duplicate_runtime_or_claim_cannot_complete_roster(self):
        pods = deepcopy(self.pods)
        backend_status(pods[1])["containerID"] = self.target["container"]
        with self.assertRaisesRegex(ValueError, "duplicate Doris"):
            self.check("plan", pods=pods, claims=self.claims)
        claims = deepcopy(self.claims)
        claims[1]["metadata"]["uid"] = claims[0]["metadata"]["uid"]
        with self.assertRaisesRegex(ValueError, "duplicate retained PVC"):
            self.check("plan", pods=self.pods, claims=claims)
