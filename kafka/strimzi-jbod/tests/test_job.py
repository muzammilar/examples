"""Workload manifest parity and synthetic Kubernetes startup ownership controls."""

import copy
import json
from pathlib import Path
import tempfile
import unittest
from unittest.mock import patch


def native(request):
    import report

    return report.native_topology(
        request["mode"], **{k: v for k, v in request.items() if k != "mode"}
    )


def request(role="producer"):
    run = "a" * 32
    return {
        "mode": "jbod-job-manifest",
        "role": role,
        "run_id": run,
        "job_name": role + "-" + run[:16] + ("-12345678" if role == "verify" else ""),
        "owner": "owned",
        "uid": 1000,
        "gid": 1000,
        "verification_mode": "verify",
        "output_relative": "cases/" + run + "/replays/test",
        "plan": {"run_id": run, "minimum_messages": 1000000, "duration_seconds": 1800},
    }


class JobTests(unittest.TestCase):
    def envelope(self):
        r = request()
        job = native(r)
        job["metadata"]["uid"] = "job-uid"
        pod = {
            "apiVersion": "v1",
            "kind": "Pod",
            "metadata": {
                "name": r["job_name"] + "-abcde",
                "uid": "pod-uid",
                "namespace": "kafka",
                "labels": copy.deepcopy(job["metadata"]["labels"]),
                "ownerReferences": [
                    {
                        "apiVersion": "batch/v1",
                        "kind": "Job",
                        "name": r["job_name"],
                        "uid": "job-uid",
                        "controller": True,
                    }
                ],
            },
            "spec": copy.deepcopy(job["spec"]["template"]["spec"]),
            "status": {
                "phase": "Running",
                "containerStatuses": [
                    {
                        "name": "producer",
                        "ready": True,
                        "restartCount": 0,
                        "state": {"running": {"startedAt": "now"}},
                    }
                ],
            },
        }
        return r | {
            "mode": "jbod-job-identity",
            "job": job,
            "pod": pod,
            "require_ready": True,
        }

    def test_all_roles_and_large_verifier(self):
        high_uid = native(request() | {"uid": 3000000000, "gid": 3000000000})
        self.assertEqual(
            high_uid["spec"]["template"]["spec"]["securityContext"]["runAsUser"],
            3000000000,
        )
        for role in ("producer", "reader", "verify"):
            r = request(role)
            m = native(r)
            c = m["spec"]["template"]["spec"]["containers"][0]
            self.assertEqual(c["name"], role)
            self.assertEqual(m["spec"]["activeDeadlineSeconds"], 2100)
            if role == "verify":
                r["plan"]["minimum_messages"] = 1000001
                self.assertEqual(
                    native(r)["spec"]["template"]["spec"]["containers"][0]["resources"][
                        "limits"
                    ]["memory"],
                    "2Gi",
                )

    def test_created_identity_and_api_defaults(self):
        r = self.envelope()
        receipt = native(r)
        r["expected_identity"] = receipt
        r["pod"]["spec"]["tolerations"] += [
            {
                "key": "node.kubernetes.io/" + kind,
                "operator": "Exists",
                "effect": "NoExecute",
                "tolerationSeconds": 300,
            }
            for kind in ("not-ready", "unreachable")
        ]
        r["job"]["spec"]["template"]["spec"]["dnsPolicy"] = "ClusterFirst"
        self.assertEqual(native(r), receipt)

    def test_replacement_and_owner_mismatch(self):
        r = self.envelope()
        r["expected_identity"] = native(r)
        for field in ("job", "pod"):
            changed = copy.deepcopy(r)
            changed[field]["metadata"]["uid"] = "replaced"
            with self.assertRaises(ValueError):
                native(changed)
        r["pod"]["metadata"]["ownerReferences"][0]["uid"] = "foreign"
        with self.assertRaises(ValueError):
            native(r)

    def test_mount_subpath_or_added_capabilities(self):
        r = self.envelope()
        c = r["pod"]["spec"]["containers"][0]
        c["volumeMounts"][0]["subPath"] = "other-run"
        with self.assertRaises(ValueError):
            native(r)

        r = self.envelope()
        r["pod"]["spec"]["containers"][0]["securityContext"]["capabilities"]["add"] = [
            "SYS_ADMIN"
        ]
        with self.assertRaises(ValueError):
            native(r)

    def test_effective_single_worker_job_defaults(self):
        r = self.envelope()
        r["job"]["spec"].update(
            parallelism=1, completions=1, suspend=False, completionMode="NonIndexed"
        )
        native(r)
        for field, value in (
            ("parallelism", 2),
            ("completions", 2),
            ("suspend", True),
            ("completionMode", "Indexed"),
        ):
            changed = copy.deepcopy(r)
            changed["job"]["spec"][field] = value
            with self.subTest(field=field), self.assertRaises(ValueError):
                native(changed)

    def test_terminal_conditions_and_mount_readonly_override(self):
        for condition in ("Complete", "Failed"):
            r = self.envelope()
            r["job"]["status"] = {"conditions": [{"type": condition, "status": "True"}]}
            with self.assertRaises(ValueError):
                native(r)
        for object_type in ("job", "pod"):
            r = self.envelope()
            spec = (
                r["job"]["spec"]["template"]["spec"]
                if object_type == "job"
                else r["pod"]["spec"]
            )
            spec["containers"][0]["volumeMounts"][0]["readOnly"] = True
            with self.subTest(object_type=object_type), self.assertRaises(ValueError):
                native(r)

    def test_spec_and_executable_changes(self):
        for field, value in (
            ("command", ["malicious"]),
            ("envFrom", [{"secretRef": {"name": "foreign"}}]),
            ("workingDir", "/tmp"),
            ("args", ["unexpected"]),
            ("lifecycle", {"postStart": {"exec": {"command": ["bad"]}}}),
        ):
            r = self.envelope()
            r["pod"]["spec"]["containers"][0][field] = value
            with self.subTest(field=field), self.assertRaises(ValueError):
                native(r)
        r = self.envelope()
        r["pod"]["spec"]["initContainers"] = [{"name": "bad", "image": "bad"}]
        with self.assertRaises(ValueError):
            native(r)

    def test_not_ready_restarted_or_deleting(self):
        for field, value in (
            ("ready", False),
            ("restartCount", 1),
            ("state", {"terminated": {"exitCode": 0}}),
            ("state", {"running": None}),
            ("state", {"running": "not-an-object"}),
            ("state", {"running": {}, "terminated": {"exitCode": 0}}),
            ("state", {"running": {}, "waiting": {"reason": "Pending"}}),
        ):
            r = self.envelope()
            r["pod"]["status"]["containerStatuses"][0][field] = value
            with self.assertRaises(ValueError):
                native(r)
        r = self.envelope()
        r["job"]["metadata"]["deletionTimestamp"] = "now"
        with self.assertRaises(ValueError):
            native(r)

    def test_invalid_request_paths_and_ids(self):
        for fields in (
            {"uid": 0},
            {"uid": True},
            {"job_name": "foreign"},
            {"output_relative": "cases/" + "a" * 32 + "/../foreign"},
        ):
            with self.assertRaises(ValueError):
                native(request("verify") | fields)


class StartupGateTests(unittest.TestCase):
    def test_existing_or_linked_gate_refuses_job_creation(self):
        import cluster

        for linked in (False, True):
            with self.subTest(
                linked=linked
            ), tempfile.TemporaryDirectory() as directory:
                witness = Path(directory) / "witness"
                case = witness / ("a" * 32)
                case.mkdir(parents=True)
                (case / "case.json").write_text(json.dumps(request()["plan"]))
                gate = case / "start-producer"
                if linked:
                    gate.symlink_to(case / "missing")
                else:
                    gate.touch()
                with patch.object(cluster, "WITNESS", witness), patch.object(
                    cluster, "owner", return_value={"owner": "owned"}
                ), patch.object(cluster.os, "getuid", return_value=1000), patch.object(
                    cluster.os, "getgid", return_value=1000
                ), patch.object(
                    cluster, "call"
                ) as transport:
                    with self.assertRaisesRegex(RuntimeError, "gate already exists"):
                        cluster.job("producer", "a" * 32)
                    transport.assert_not_called()

    def test_stale_outer_reporter_pin_precedes_live_transport(self):
        import cluster

        with patch.object(cluster, "owner") as owner, patch.object(
            cluster, "call"
        ) as transport:
            with self.assertRaisesRegex(RuntimeError, "changed during"):
                cluster.job("producer", "a" * 32, expected_sha="0" * 64)
            owner.assert_not_called()
            transport.assert_not_called()

    def test_native_preflight_precedes_native_inventory_or_creation(self):
        import cluster
        import report

        with patch.object(
            report, "require_reporter", side_effect=RuntimeError("stale")
        ), patch.object(cluster, "owner") as owner:
            with self.assertRaisesRegex(RuntimeError, "stale"):
                cluster.job("producer", "a" * 32)
            owner.assert_not_called()

    def run_job(self, root, *, replace=None, stale_binary=False):
        import cluster

        run = "a" * 32
        witness = root / "witness"
        case = witness / run
        case.mkdir(parents=True)
        (case / "case.json").write_text(json.dumps(request()["plan"]))
        events = []
        created = {}

        def pod():
            return {
                "apiVersion": "v1",
                "kind": "Pod",
                "metadata": {
                    "uid": "pod-uid",
                    "name": "owned-pod",
                    "namespace": "kafka",
                    "labels": created["metadata"]["labels"],
                    "ownerReferences": [
                        {
                            "apiVersion": "batch/v1",
                            "kind": "Job",
                            "name": created["metadata"]["name"],
                            "uid": "job-uid",
                            "controller": True,
                        }
                    ],
                },
                "spec": copy.deepcopy(created["spec"]["template"]["spec"]),
                "status": {
                    "phase": "Running",
                    "containerStatuses": [
                        {
                            "name": "producer",
                            "ready": True,
                            "restartCount": 0,
                            "state": {"running": {"startedAt": "now"}},
                        }
                    ],
                },
            }

        def call(arguments, **kwargs):
            events.append(arguments)
            if "create" in arguments:
                created.update(json.loads(kwargs["input_text"]))
                created["metadata"]["uid"] = "job-uid"
                return json.dumps(created)
            if "sha256sum" in arguments:
                return (
                    "b" if stale_binary and "exec" in arguments else "a"
                ) * 64 + "  binary\n"
            return ""

        def get(*arguments):
            events.append(list(arguments))
            if arguments[1] == "pods":
                return {"items": [pod()]}
            value = copy.deepcopy(created) if arguments[1] == "job" else pod()
            if arguments[1] == replace:
                value["metadata"]["uid"] = "replacement"
            if replace == "command" and arguments[1] == "pod":
                value["spec"]["containers"][0]["command"] = ["changed"]
            return value

        with (
            patch.object(cluster, "WITNESS", witness),
            patch.object(cluster, "owner", return_value={"owner": "owned"}),
            patch.object(cluster.os, "getuid", return_value=1000),
            patch.object(cluster.os, "getgid", return_value=1000),
            patch.object(cluster, "call", side_effect=call),
            patch.object(cluster, "json_kube", side_effect=get),
        ):
            if replace or stale_binary:
                with self.assertRaises((ValueError, RuntimeError)):
                    cluster.job("producer", run)
                self.assertFalse((case / "start-producer").exists())
            else:
                actor = cluster.job("producer", run)
                self.assertEqual(actor["job_uid"], "job-uid")
                self.assertEqual(actor["pod_uid"], "pod-uid")
                self.assertTrue((case / "start-producer").is_file())
                helper = next(
                    arguments
                    for arguments in events
                    if arguments[:2] == ["docker", "run"]
                )
                self.assertEqual(
                    helper,
                    [
                        "docker",
                        "run",
                        "--rm",
                        "--pull=never",
                        "--network",
                        "none",
                        "--entrypoint",
                        "sha256sum",
                        "kafka-strimzi-producer:dev",
                        "/usr/local/bin/order-producer",
                    ],
                )
                self.assertEqual(events[-2][:2], ["get", "job"])
                self.assertEqual(events[-1][:2], ["get", "pod"])

    def test_gate_release_and_replacement_after_binary_capture(self):
        for replacement in (None, "job", "pod", "command"):
            with self.subTest(
                replacement=replacement
            ), tempfile.TemporaryDirectory() as directory:
                self.run_job(Path(directory), replace=replacement)

    def test_stale_binary_leaves_gate_closed(self):
        with tempfile.TemporaryDirectory() as directory:
            self.run_job(Path(directory), stale_binary=True)


if __name__ == "__main__":
    unittest.main()
