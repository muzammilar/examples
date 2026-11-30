"""Projected Docker/Kubernetes controls; retained owner replay is a separate proof."""

import copy
import hashlib
import json
from pathlib import Path
import tempfile
import unittest
from unittest.mock import patch

import cluster
import report


def owner_record():
    names = [
        cluster.CLUSTER + suffix
        for suffix in ("-control-plane", "-worker", "-worker2", "-worker3")
    ]
    return {
        "owner": "a" * 32,
        "cluster": cluster.CLUSTER,
        "context": cluster.CONTEXT,
        "nodes": {name: f"{i:064x}" for i, name in enumerate(names, 1)},
        "api_server": "https://127.0.0.1:54321",
        "kube_system_uid": "owned-system-uid",
    }


def inspections(record):
    return {
        name: {
            "Id": identity,
            "Name": "/" + name,
            "State": {"Running": True},
            "Config": {
                "Labels": {
                    "io.x-k8s.kind.cluster": cluster.CLUSTER,
                    "io.x-k8s.kind.role": (
                        "control-plane" if name.endswith("-control-plane") else "worker"
                    ),
                }
            },
            "NetworkSettings": {
                "Ports": {"6443/tcp": [{"HostIp": "127.0.0.1", "HostPort": "54321"}]}
            },
        }
        for name, identity in record["nodes"].items()
    }


class OwnerTests(unittest.TestCase):
    def setUp(self):
        temporary = tempfile.TemporaryDirectory()
        self.addCleanup(temporary.cleanup)
        self.state = Path(temporary.name).resolve()
        self.record = owner_record()
        self.rows = inspections(self.record)
        for name, value in [
            ("STATE", self.state),
            ("WITNESS", self.state / "witness"),
            ("RESULTS", self.state / "production"),
        ]:
            change = patch.object(cluster, name, value)
            change.start()
            self.addCleanup(change.stop)
        cluster.WITNESS.mkdir()
        cluster.RESULTS.mkdir()
        self.owner_path = self.state / "owner.json"
        self.owner_path.write_text(json.dumps(self.record))
        self.commands = []

    def call(self, args, **kwargs):
        self.commands.append(args)
        if args[:2] == ["docker", "inspect"]:
            return json.dumps([self.rows[args[2]]])
        if args[:3] == ["kind", "get", "clusters"]:
            return cluster.CLUSTER + "\n"
        if args[:2] == ["docker", "exec"]:
            self.assertEqual(
                args[2:],
                [
                    self.record["nodes"][cluster.CLUSTER + "-control-plane"],
                    "cat",
                    "/var/lab/witness/.owner",
                ],
            )
            return self.record["owner"] + "\n"
        self.assertEqual(
            args,
            cluster.KUBE
            + [
                "config",
                "view",
                "--minify",
                "-o",
                "jsonpath={.clusters[0].cluster.server}",
            ],
        )
        return self.record["api_server"]

    def run_owner(self):
        with patch.object(cluster, "call", side_effect=self.call), patch.object(
            cluster,
            "json_kube",
            return_value={"metadata": {"uid": self.record["kube_system_uid"]}},
        ):
            return cluster.owner()

    def test_complete_owner_matches_and_fixed_context_is_retained(self):
        self.assertEqual(self.run_owner(), self.record)
        self.assertEqual(
            len([c for c in self.commands if c[:2] == ["docker", "inspect"]]), 5
        )
        self.assertIn("--context", cluster.KUBE)
        self.assertEqual(
            cluster.KUBE[cluster.KUBE.index("--context") + 1], cluster.CONTEXT
        )

    def test_empty_partial_extra_and_aliased_rosters_refuse_before_tools(self):
        variants = [
            {},
            dict(list(self.record["nodes"].items())[:1]),
            self.record["nodes"] | {"foreign": "f" * 64},
            dict.fromkeys(self.record["nodes"], "1" * 64),
        ]
        for nodes in variants:
            self.owner_path.write_text(json.dumps(self.record | {"nodes": nodes}))
            with patch.object(cluster, "call") as call, self.assertRaises(RuntimeError):
                cluster.owner()
            call.assert_not_called()

    def test_foreign_stopped_replaced_wrong_role_and_ambiguous_nodes_refuse(self):
        name = cluster.CLUSTER + "-worker"
        original = copy.deepcopy(self.rows[name])
        for mutate in [
            lambda row: row.update(Id="f" * 64),
            lambda row: row["State"].update(Running=False),
            lambda row: row["Config"]["Labels"].update(
                {"io.x-k8s.kind.cluster": "foreign"}
            ),
            lambda row: row["Config"]["Labels"].update(
                {"io.x-k8s.kind.role": "control-plane"}
            ),
            lambda row: row.update(Name="/foreign"),
        ]:
            self.rows[name] = copy.deepcopy(original)
            mutate(self.rows[name])
            with self.assertRaises(RuntimeError):
                self.run_owner()
        for rows in [[], [original, original]]:
            with self.assertRaises(ValueError):
                report.native_topology("jbod-kind-node", name=name, rows=rows)

    def test_endpoint_must_match_pinned_loopback_before_namespace_request(self):
        self.record["api_server"] = "https://remote.example:54321"
        self.owner_path.write_text(json.dumps(self.record))
        with patch.object(cluster, "call", side_effect=self.call), patch.object(
            cluster, "json_kube"
        ) as network, self.assertRaisesRegex(RuntimeError, "endpoint"):
            cluster.owner()
        network.assert_not_called()
        self.assertFalse(any(c[:2] == ["docker", "exec"] for c in self.commands))

    def test_fresh_control_plane_reinspection_cannot_change_identity(self):
        original_call = self.call
        control = cluster.CLUSTER + "-control-plane"
        count = 0

        def changed(args, **kwargs):
            nonlocal count
            if args == ["docker", "inspect", control]:
                count += 1
                if count == 2:
                    return json.dumps([self.rows[control] | {"Id": "f" * 64}])
            return original_call(args, **kwargs)

        with patch.object(cluster, "call", side_effect=changed), patch.object(
            cluster, "json_kube"
        ) as network, self.assertRaisesRegex(RuntimeError, "missing/stopped"):
            cluster.owner()
        network.assert_not_called()

    def test_namespace_uid_and_external_marker_are_independent(self):
        with patch.object(cluster, "call", side_effect=self.call), patch.object(
            cluster, "json_kube", return_value={"metadata": {"uid": "changed"}}
        ), self.assertRaisesRegex(RuntimeError, "cluster identity"):
            cluster.owner()
        self.assertFalse(any(c[:2] == ["docker", "exec"] for c in self.commands))
        original = self.call

        def wrong_marker(args, **kwargs):
            return (
                "wrong" if args[:2] == ["docker", "exec"] else original(args, **kwargs)
            )

        with patch.object(cluster, "call", side_effect=wrong_marker), patch.object(
            cluster,
            "json_kube",
            return_value={"metadata": {"uid": self.record["kube_system_uid"]}},
        ), self.assertRaisesRegex(RuntimeError, "witness mount"):
            cluster.owner()

    def test_kind_admission_preserves_reuse_and_all_creation_refusals(self):
        request = dict(
            clusters=[], owner_exists=False, histories_exist=False, marker_exists=False
        )
        self.assertEqual(
            report.native_topology("jbod-kind-admission", **request), "create"
        )
        self.assertEqual(
            report.native_topology(
                "jbod-kind-admission",
                **(
                    request
                    | {
                        "clusters": [cluster.CLUSTER],
                        "owner_exists": True,
                        "histories_exist": True,
                        "marker_exists": True,
                    }
                ),
            ),
            "reuse",
        )
        for changes in [
            {"clusters": [cluster.CLUSTER]},
            {"owner_exists": True},
            {"histories_exist": True},
            {"marker_exists": True},
            {"clusters": [cluster.CLUSTER, cluster.CLUSTER]},
        ]:
            with self.subTest(changes=changes), self.assertRaises(ValueError):
                report.native_topology("jbod-kind-admission", **(request | changes))

    def test_retained_kind_up_proof_works_without_kind_docker_or_kubectl(self):
        marker = cluster.WITNESS / ".owner"
        marker.write_text(self.record["owner"] + "\n")
        case = cluster.WITNESS / ("b" * 32)
        case.mkdir()
        (case / "case.json").write_text("retained ACK history")
        before = {
            str(p): hashlib.sha256(p.read_bytes()).hexdigest()
            for p in self.state.rglob("*")
            if p.is_file()
        }
        with patch.object(cluster, "call", side_effect=self.call), patch.object(
            cluster,
            "json_kube",
            return_value={"metadata": {"uid": self.record["kube_system_uid"]}},
        ), patch.object(cluster, "save") as save:
            cluster.kind_up()
        save.assert_not_called()
        self.assertFalse(any(c[:2] == ["kind", "create"] for c in self.commands))
        self.assertEqual(
            before,
            {
                str(p): hashlib.sha256(p.read_bytes()).hexdigest()
                for p in self.state.rglob("*")
                if p.is_file()
            },
        )

    def test_missing_reporter_refuses_before_state_or_tools(self):
        target = self.state / "not-created"
        with patch.object(cluster, "STATE", target), patch.object(
            report, "require_reporter", side_effect=RuntimeError("missing reporter")
        ), patch.object(cluster, "call") as call, self.assertRaisesRegex(
            RuntimeError, "missing reporter"
        ):
            cluster.kind_up()
        call.assert_not_called()
        self.assertFalse(target.exists())

    def test_namespace_creation_remains_python_and_foreign_namespace_refuses(self):
        with patch.object(cluster, "owner", return_value=self.record), patch.object(
            cluster,
            "call",
            return_value=json.dumps(
                {"metadata": {"labels": {cluster.LABEL: "foreign"}}}
            ),
        ) as call, self.assertRaisesRegex(RuntimeError, "namespace"):
            cluster.namespace()
        self.assertEqual(call.call_count, 1)
        with patch.object(cluster, "owner", return_value=self.record), patch.object(
            cluster, "call", side_effect=["", ""]
        ) as call:
            cluster.namespace()
        created = json.loads(call.call_args.kwargs["input_text"])
        self.assertEqual(
            created["metadata"]["labels"][cluster.LABEL], self.record["owner"]
        )


class OwnerMakeOrder(unittest.TestCase):
    def test_compiler_preflight_precedes_direct_ownership_and_kind_creation(self):
        import subprocess

        for target, script, action in [
            ("kind-up", "cluster.py", "build-images"),
            ("images", "cluster.py", "build-images"),
            ("namespace", "cluster.py", "namespace"),
            ("cluster", "cluster.py", "configure-kafka"),
            ("status", "cluster.py", "assert-owned"),
            ("kind-down", "control.py", "kind-down"),
        ]:
            result = subprocess.check_output(
                ["make", "-n", target], cwd=cluster.ROOT, text=True
            )
            self.assertLess(
                result.index("ctest --test-dir"),
                result.index(f'"{cluster.ROOT}/scripts/{script}" {action}'),
                target,
            )

    def test_cli_overrides_cannot_redirect_context_or_ownership_wrappers(self):
        import subprocess

        overrides = [
            "CLUSTER_NAME=foreign",
            "NAMESPACE=foreign",
            "KUBECTL=echo foreign-kubectl",
            "HELM=echo foreign-helm",
            "KUBECONFIG=/foreign/kubeconfig",
            "CURDIR=/foreign",
            "PROJECT_DIR=/foreign",
            "CLUSTER=echo foreign-cluster",
            "CONTROL=echo foreign-control",
            "PYTHONPATH=/foreign",
            "HELM_CONFIG_HOME=/foreign",
            "HELM_CACHE_HOME=/foreign",
            "HELM_DATA_HOME=/foreign",
        ]
        for target in (
            "kind-up",
            "operator",
            "images",
            "status",
            "disk-approve",
            "down",
            "kind-down",
        ):
            normal = subprocess.check_output(
                ["make", "-n", target], cwd=cluster.ROOT, text=True
            )
            attempted = subprocess.check_output(
                ["make", "-n", target, *overrides], cwd=cluster.ROOT, text=True
            )
            self.assertEqual(normal, attempted, target)
            self.assertNotIn("foreign", attempted)
            if target == "status":
                self.assertIn(f'--kubeconfig "{cluster.CONFIG}"', attempted)
                self.assertIn(f"--context {cluster.CONTEXT} -n kafka", attempted)
            if target == "operator":
                self.assertIn(f"--kube-context {cluster.CONTEXT}", attempted)
