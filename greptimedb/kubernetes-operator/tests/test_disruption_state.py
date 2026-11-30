"""Pure native disruption guards; no Kubernetes, Docker or process injection."""

import ast
import copy
import json
import subprocess
import time
from types import SimpleNamespace
from urllib.parse import quote
from pathlib import Path
import unittest

from operator_state import disruption_state as check


def pod(name, ordinal, node="greptime-operator-worker2"):
    return {
        "metadata": {"name": name, "uid": f"00000000-0000-0000-0000-{ordinal:012x}"},
        "spec": {
            "nodeName": node,
            "containers": [
                {
                    "name": "datanode",
                    "image": "greptime/greptimedb:v1.3.1",
                    "resources": {"limits": {"memory": "1Gi"}},
                }
            ],
        },
        "status": {
            "containerStatuses": [
                {
                    "name": "datanode",
                    "containerID": "containerd://" + f"{ordinal:064x}",
                    "restartCount": 0,
                }
            ]
        },
    }


def cpu(ordinal=1):
    uid = f"00000000-0000-0000-0000-{ordinal:012x}"
    cid = f"{ordinal:064x}"
    path = (
        "/kubelet.slice/kubelet-kubepods.slice/kubelet-kubepods-burstable.slice/kubelet-kubepods-burstable-pod"
        + uid.replace("-", "_")
        + ".slice/cri-containerd-"
        + cid
        + ".scope"
    )
    return dict(
        uid=uid,
        cid=cid,
        membership="0::" + path,
        stat="usage_usec 100\nnr_throttled 1\n",
        quota="10000 100000\n",
    )


class DisruptionState(unittest.TestCase):
    def setUp(self):
        self.pods = [
            pod(
                "telemetry-datanode-" + str(i),
                i + 1,
                "greptime-operator-worker" + str(i + 1),
            )
            for i in range(3)
        ]
        self.pods += [
            pod(
                "telemetry-meta-hash-" + str(i),
                i + 4,
                "greptime-operator-worker" + str(i + 1),
            )
            for i in range(3)
        ]
        self.pods += [
            pod(
                "telemetry-frontend-hash-" + str(i),
                i + 7,
                "greptime-operator-worker" + str(i + 1),
            )
            for i in range(2)
        ]
        self.pods.append(pod("client", 9, "greptime-operator-worker1"))
        self.pods.append(
            pod("greptime-operator-hash", 10, "greptime-operator-control-plane")
        )

    def test_identity_and_survivors_preserve_exact_container_generation(self):
        identities = check("identity", pods=self.pods)
        self.assertEqual(len(identities), 10)
        self.assertEqual(
            check("survivors", before=identities, after=identities, excluded=[]),
            identities,
        )
        for key, value in (("uid", "other"), ("containers", [])):
            after = copy.deepcopy(identities)
            after["client"][key] = value
            with self.assertRaisesRegex(RuntimeError, "survivor restarted"):
                check("survivors", before=identities, after=after, excluded=[])
        with self.assertRaisesRegex(RuntimeError, "duplicate"):
            check("identity", pods=[*self.pods, self.pods[0]])
        with self.assertRaises(RuntimeError):
            check("survivors", before={}, after={}, excluded=[])

    def test_cpu_identity_quota_and_counter_parsing(self):
        request = cpu()
        path = check("cpu-path", **request)
        value = check("cpu-record", **request)
        self.assertEqual(
            value,
            {
                "container_id": request["cid"],
                "cgroup": path,
                "cpu_max": ["10000", "100000"],
                "cpu_stat": {"usage_usec": 100, "nr_throttled": 1},
            },
        )
        for changes in (
            {"uid": "different"},
            {"uid": request["uid"][:-1]},
            {"uid": request["uid"] + "a"},
            {"cid": "short"},
            {"membership": "1:cpu:/x"},
            {"quota": "max 100000"},
            {"quota": "10000 0"},
            {"quota": "20000 100000"},
            {"stat": "nr_throttled -1"},
            {"stat": "nr_throttled 1\nnr_throttled 2\n"},
            {"stat": "nr_throttled 1oops"},
        ):
            with self.subTest(changes=changes), self.assertRaises(RuntimeError):
                check("cpu-record", **dict(request, **changes))
        normalized = request["uid"].replace("-", "_")
        for bad in ("x" + normalized, normalized + "a"):
            with self.assertRaises(RuntimeError):
                check(
                    "cpu-path",
                    **dict(
                        request,
                        membership=request["membership"].replace(
                            "pod" + normalized + ".slice", "pod" + bad + ".slice"
                        ),
                    ),
                )
        with self.assertRaises(RuntimeError):
            check(
                "cpu-path",
                **dict(
                    request,
                    membership=request["membership"].replace(
                        ".slice/cri-containerd-", ".slice/../cri-containerd-"
                    ),
                ),
            )

    def test_live_cpu_wrapper_checks_path_before_reading_cgroup_files(self):
        source = Path(__file__).resolve().parents[1] / "scripts/resilience.py"
        function = next(
            n
            for n in ast.parse(source.read_text()).body
            if isinstance(n, ast.FunctionDef) and n.name == "cpu_stat"
        )
        calls = []

        def run(*args, **kwargs):
            calls.append(args)
            if "crictl" in args:
                return json.dumps({"info": {"pid": 123}})
            return "0::/foreign/workload"

        environment = {
            "owned_node": lambda _: None,
            "run": run,
            "json": json,
            "disruption_state": check,
        }
        exec(
            compile(ast.Module(body=[function], type_ignores=[]), str(source), "exec"),
            environment,
        )
        with self.assertRaisesRegex(RuntimeError, "cgroup v2 identity"):
            environment["cpu_stat"](self.pods[0])
        self.assertFalse(
            any(str(arg).startswith("/sys/fs/cgroup") for args in calls for arg in args)
        )

    def test_cpu_proof_requires_real_throttling_on_all_three_stable_members(self):
        before = {
            "telemetry-datanode-" + str(i): check("cpu-record", **cpu(i + 1))
            for i in range(3)
        }
        after = copy.deepcopy(before)
        after["telemetry-datanode-1"]["cpu_stat"]["nr_throttled"] += 1
        reads = [{"outcome": "ok", "seconds": 1.25}]
        self.assertTrue(check("cpu-complete", before=before, after=after, reads=reads))
        for invalid in (
            before,
            {k: v for k, v in after.items() if k != "telemetry-datanode-0"},
        ):
            with self.assertRaises(RuntimeError):
                check("cpu-complete", before=before, after=invalid, reads=reads)
        replaced = copy.deepcopy(after)
        replaced["telemetry-datanode-0"] = check("cpu-record", **cpu(55))
        with self.assertRaisesRegex(RuntimeError, "stable containers"):
            check("cpu-complete", before=before, after=replaced, reads=reads)
        with self.assertRaisesRegex(RuntimeError, "never completed"):
            check("analytics", reads=[{"outcome": "error", "seconds": 1.0}])

    def test_oom_and_rollback_require_resource_limited_replacement_uid(self):
        before = check("identity", pods=self.pods)
        victim = self.pods[0]
        injected = victim["spec"]["containers"][0]["resources"]
        victim["status"]["containerStatuses"][0]["lastState"] = {
            "terminated": {"reason": "OOMKilled", "exitCode": 137}
        }
        # Old lastState does not qualify before the resource-limited rollout.
        self.assertEqual(
            check("oom", pods=self.pods, before=before, resources=injected), []
        )
        victim["metadata"]["uid"] = "replacement-uid"
        records = check("oom", pods=self.pods, before=before, resources=injected)
        self.assertEqual(
            records,
            [
                {
                    "pod": victim["metadata"]["name"],
                    "uid": victim["metadata"]["uid"],
                    "status": victim["status"]["containerStatuses"][0],
                }
            ],
        )
        self.assertEqual(
            check(
                "oom",
                pods=self.pods,
                before=before,
                resources={"limits": {"memory": "different"}},
            ),
            [],
        )
        expected = {"limits": {"memory": "2Gi"}}
        for other in self.pods[1:]:
            other["spec"]["containers"][0]["resources"] = expected
        kwargs = dict(
            pods=self.pods,
            resources=expected,
            before=before,
            injected_resources=injected,
        )
        self.assertEqual(
            check("rollback", **kwargs),
            [{"pod": victim["metadata"]["name"], "old_uid": victim["metadata"]["uid"]}],
        )
        victim["metadata"]["uid"] = before[victim["metadata"]["name"]]["uid"]
        with self.assertRaisesRegex(RuntimeError, "refusing blind"):
            check("rollback", **kwargs)
        victim["metadata"]["uid"] = "replacement-uid"
        victim["status"]["containerStatuses"][0]["lastState"]["terminated"][
            "reason"
        ] = "Error"
        self.assertEqual(
            check("oom", pods=self.pods, before=before, resources=injected), []
        )
        with self.assertRaisesRegex(RuntimeError, "refusing blind"):
            check("rollback", **kwargs)

    def test_oom_sidecar_cannot_supply_main_termination(self):
        before = check("identity", pods=self.pods)
        victim = self.pods[0]
        victim["metadata"]["uid"] = "replacement-uid"
        resources = victim["spec"]["containers"][0]["resources"]
        victim["spec"]["containers"].append({"name": "sidecar", "resources": resources})
        victim["status"]["containerStatuses"].append(
            {"name": "sidecar", "lastState": {"terminated": {"reason": "OOMKilled"}}}
        )
        self.assertEqual(
            check("oom", pods=self.pods, before=before, resources=resources), []
        )
        with self.assertRaisesRegex(RuntimeError, "refusing blind"):
            check(
                "rollback",
                pods=self.pods,
                before=before,
                resources={"restored": True},
                injected_resources=resources,
            )

    def test_drain_keeps_witness_and_role_quorums(self):
        result = check("drain", pods=self.pods)
        self.assertEqual(result["node"], "greptime-operator-worker2")
        self.assertNotIn("client", result["affected"])
        self.assertEqual(
            set(result["affected"]),
            {
                "telemetry-datanode-1",
                "telemetry-meta-hash-1",
                "telemetry-frontend-hash-1",
            },
        )
        for missing in ("meta", "frontend"):
            partial = [
                p
                for p in self.pods
                if not p["metadata"]["name"].startswith("telemetry-" + missing + "-")
            ]
            with self.assertRaisesRegex(RuntimeError, "complete.*snapshot"):
                check("drain", pods=partial)
        for current in self.pods:
            current["spec"]["nodeName"] = "greptime-operator-worker1"
        with self.assertRaisesRegex(RuntimeError, "no safe drain"):
            check("drain", pods=self.pods)

    def test_pdb_refusal_and_protected_uid(self):
        self.assertTrue(check("budget", pdb={"status": {"disruptionsAllowed": 0}}))
        for count in (1, "0", None, False):
            with self.assertRaises(RuntimeError):
                check("budget", pdb={"status": {"disruptionsAllowed": count}})
        self.assertTrue(
            check("eviction", returncode=1, stderr="TooManyRequests: disruption budget")
        )
        for code, stderr in (
            (0, "TooManyRequests"),
            (1, "Forbidden"),
            (1, "TooManyRequests: rate limited"),
            (-9, "disruption budget"),
        ):
            with self.assertRaises(RuntimeError):
                check("eviction", returncode=code, stderr=stderr)
        self.assertTrue(
            check("protected-survivor", before="original", after="original")
        )
        for after in ("replacement", ""):
            with self.assertRaises(RuntimeError):
                check("protected-survivor", before="original", after=after)

    def test_partition_requires_nonzero_actual_drop_target(self):
        self.assertTrue(
            check(
                "partition",
                counters=" pkts bytes target prot\n 17 512 DROP tcp -- * * 1.2.3.4 0.0.0.0/0\n",
            )
        )
        for raw in (
            "0 0 DROP tcp",
            "1 100 ACCEPT tcp /* DROP */",
            "packets DROP 100",
            "",
        ):
            with self.assertRaises(RuntimeError):
                check("partition", counters=raw)

    def test_upgrade_checks_exact_role_roster_repository_and_identity(self):
        expected = check("identity", pods=self.pods[:-2])
        self.assertEqual(check("upgrade", pods=self.pods), expected)
        wrong = copy.deepcopy(self.pods)
        wrong[0]["spec"]["containers"][0]["image"] = "foreign/greptimedb:v1.3.1"
        with self.assertRaises(RuntimeError):
            check("upgrade", pods=wrong)
        with self.assertRaises(RuntimeError):
            check("upgrade", pods=self.pods[1:])


class OomDeletion(unittest.TestCase):
    def function(self, delete, get):
        source = Path(__file__).resolve().parents[1] / "scripts/resilience.py"
        node = next(
            n
            for n in ast.parse(source.read_text()).body
            if isinstance(n, ast.FunctionDef) and n.name == "delete_oom_victim"
        )
        environment = {
            "KUBE": [
                "kubectl",
                "--context",
                "kind-greptime-operator",
                "--namespace",
                "greptime-lab",
            ],
            "json": json,
            "quote": quote,
            "time": time,
            "subprocess": SimpleNamespace(
                run=delete, TimeoutExpired=subprocess.TimeoutExpired
            ),
            "kubectl": get,
        }
        exec(
            compile(ast.Module(body=[node], type_ignores=[]), str(source), "exec"),
            environment,
        )
        return environment["delete_oom_victim"]

    def test_replacement_race_uses_api_uid_precondition_without_name_fallback(self):
        live = {"uid": "healthy-replacement", "deleted": []}
        requests, reads = [], []

        def delete(args, **kwargs):
            options = json.loads(kwargs["input"])
            requests.append((args, options))
            self.assertEqual(
                args[1:5],
                ["--context", "kind-greptime-operator", "--namespace", "greptime-lab"],
            )
            self.assertEqual(
                args[5:],
                [
                    "delete",
                    "--raw",
                    "/api/v1/namespaces/greptime-lab/pods/telemetry-datanode-0",
                    "-f",
                    "-",
                ],
            )
            self.assertEqual(options["preconditions"]["uid"], "admitted-oom")
            requested_uid = options.get("preconditions", {}).get("uid")
            if requested_uid is not None and requested_uid != live["uid"]:
                return SimpleNamespace(
                    returncode=1, stdout="", stderr="Conflict: UID precondition failed"
                )
            live["deleted"].append(live["uid"])
            live["uid"] = None
            return SimpleNamespace(
                returncode=0, stdout='{"status":"Success"}', stderr=""
            )

        evidence = {}
        with self.assertRaisesRegex(RuntimeError, "UID-bound OOM deletion failed"):
            self.function(delete, lambda *a, **k: reads.append(a))(
                {"pod": "telemetry-datanode-0", "old_uid": "admitted-oom"}, evidence
            )
        self.assertEqual(live["uid"], "healthy-replacement")
        self.assertEqual(live["deleted"], [])
        self.assertEqual(len(requests), 1)
        self.assertEqual(reads, [])
        self.assertEqual(evidence["state"], "refused-or-ambiguous")
        self.assertIn("Conflict", evidence["response"]["stderr"])

    def test_rapid_replacement_finishes_old_uid_wait_without_deleting_new_pod(self):
        requests = []

        def delete(args, **kwargs):
            requests.append(json.loads(kwargs["input"]))
            return SimpleNamespace(
                returncode=0, stdout='{"status":"Success"}', stderr=""
            )

        evidence = {}
        self.function(
            delete, lambda *a, **k: json.dumps({"metadata": {"uid": "new-healthy"}})
        )({"pod": "telemetry-datanode-0", "old_uid": "old-oom"}, evidence)
        self.assertEqual(len(requests), 1)
        self.assertEqual(evidence["state"], "old-uid-absent")
        self.assertEqual(evidence["replacement_uid"], "new-healthy")

    def test_timeout_remains_ambiguous_and_never_retries(self):
        requests = []

        def delete(args, **kwargs):
            requests.append(args)
            raise subprocess.TimeoutExpired(args, 120)

        evidence = {}
        with self.assertRaises(subprocess.TimeoutExpired):
            self.function(
                delete, lambda *a, **k: self.fail("read after ambiguous delete")
            )({"pod": "telemetry-datanode-0", "old_uid": "old-oom"}, evidence)
        self.assertEqual(len(requests), 1)
        self.assertEqual(evidence["state"], "ambiguous-timeout")


if __name__ == "__main__":
    unittest.main()
