"""Native Job policy and isolated host transport controls; no live cluster/image use."""

import contextlib
import copy
import hashlib
import json
import os
import subprocess
from pathlib import Path
import sys
import tempfile
import types
import unittest
from unittest.mock import patch

import replication_lab as lab
from order_history import native_topology, require_reporter

RUN = "a" * 32
CONTROL = "kafka-cross-cluster-mirroring-control-plane"
NODES = {CONTROL: "c" * 64, "kafka-cross-cluster-mirroring-worker": "d" * 64}
OWNER = {"owner": "b" * 32, "nodes": NODES}


class MakeContext(unittest.TestCase):
    def test_operator_keeps_private_namespace_and_context_under_overrides(self):
        command = ["make", "-n", "operator"]
        original = subprocess.check_output(command, cwd=lab.ROOT, text=True)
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
            ],
            cwd=lab.ROOT,
            text=True,
        )
        self.assertEqual(changed, original)
        config = lab.ROOT / "results/kubeconfig"
        self.assertIn(
            f'kubectl --kubeconfig "{config}" --context {lab.CONTEXT} -n kafka create namespace kafka',
            changed,
        )
        self.assertIn(
            f'helm --kubeconfig "{config}" --kube-context {lab.CONTEXT} upgrade', changed
        )


def request(profile="actor", role="producer", side="east"):
    if profile == "retained":
        return {
            "profile": profile,
            "side": side,
            "job_name": "retained-" + side + "-" + "1" * 16,
            "run_id": "lifecycle-v3",
            "topic": "orders-123",
            "count": 2_000_000,
            "second_run": None,
            **OWNER,
        }
    topic = "orders-123"
    return {
        "profile": profile,
        "role": role,
        "side": side,
        "run_id": RUN,
        "job_name": f"{role}-{side}-{RUN[:12]}-12345678",
        "owner": OWNER["owner"],
        "nodes": NODES,
        "uid": 1000,
        "gid": 1000,
        "verification_mode": "verify",
        "output_relative": f"cases/{RUN}/{side}/verifications/check",
        "experiment": {"id": RUN, "topic": topic},
        "plan": {
            "run_id": RUN,
            "topic": topic,
            "bootstrap_servers": side + "-kafka-bootstrap:9092",
            "group_id": "live-" + side + "-" + RUN,
            "partitions": 6,
            "minimum_messages": 1_000_000,
            "duration_seconds": 1800,
            "mirrored": side == "west",
        },
    }


def evidence(mode, req, **values):
    return native_topology("mirror-job-" + mode, **req, **values)


def objects(manifest):
    job = copy.deepcopy(manifest)
    name = job["metadata"]["name"]
    uid = hashlib.sha256(name.encode()).hexdigest()
    job["metadata"].update(uid=uid, namespace="kafka")
    job["spec"].update(
        parallelism=1, completions=1, suspend=False, completionMode="NonIndexed"
    )
    spec = job["spec"]["template"]["spec"]
    spec.update(
        dnsPolicy="ClusterFirst",
        schedulerName="default-scheduler",
        terminationGracePeriodSeconds=30,
    )
    for c in spec["containers"]:
        for m in c.get("volumeMounts", []):
            if m.get("readOnly") is False:
                del m["readOnly"]
    pod = {
        "apiVersion": "v1",
        "kind": "Pod",
        "metadata": {
            "name": name + "-abcde",
            "namespace": "kafka",
            "uid": "pod-" + uid,
            "labels": copy.deepcopy(job["spec"]["template"]["metadata"]["labels"]),
            "ownerReferences": [
                {
                    "apiVersion": "batch/v1",
                    "kind": "Job",
                    "name": name,
                    "uid": uid,
                    "controller": True,
                }
            ],
        },
        "spec": copy.deepcopy(spec),
        "status": {
            "phase": "Running",
            "containerStatuses": [
                {
                    "name": spec["containers"][0]["name"],
                    "ready": True,
                    "restartCount": 0,
                    "containerID": "containerd://" + uid,
                    "state": {"running": {"startedAt": "now"}},
                }
            ],
        },
    }
    pod["spec"].setdefault("nodeName", next(iter(NODES)))
    pod["spec"].setdefault("tolerations", [])
    pod["spec"]["tolerations"] += [
        {
            "key": "node.kubernetes.io/" + kind,
            "operator": "Exists",
            "effect": "NoExecute",
            "tolerationSeconds": 300,
        }
        for kind in ("not-ready", "unreachable")
    ]
    return job, pod


def terminal(job, pod, failed=False):
    job["status"] = {
        "failed" if failed else "succeeded": 1,
        "conditions": [{"type": "Failed" if failed else "Complete", "status": "True"}],
    }
    pod["status"]["phase"] = "Failed" if failed else "Succeeded"
    status = pod["status"]["containerStatuses"][0]
    status.update(ready=False, state={"terminated": {"exitCode": 1 if failed else 0}})


class Policy(unittest.TestCase):
    def test_profiles_and_native_effective_defaults(self):
        for profile, role in (
            ("actor", "producer"),
            ("actor", "reader"),
            ("actor", "verify"),
            ("retained", "consumer"),
        ):
            r = request(profile, role)
            job, pod = objects(evidence("manifest", r))
            first = evidence("identity", r, job=job, pod=pod, require_ready=False)
            terminal(job, pod)
            self.assertEqual(
                evidence("completion", r, job=job, pod=pod, expected_identity=first)[
                    "state"
                ],
                "succeeded",
            )

    def test_case_endpoint_side_and_group_binding(self):
        for field, value in (
            ("bootstrap_servers", "real.example:9092"),
            ("group_id", "foreign"),
            ("run_id", "f" * 32),
            ("topic", "other"),
            ("mirrored", True),
        ):
            r = request()
            r["plan"][field] = value
            with self.subTest(field=field), self.assertRaises(ValueError):
                evidence("manifest", r)

    def test_replaced_owner_container_and_spec_refuse_completion(self):
        r = request()
        job, pod = objects(evidence("manifest", r))
        original = evidence("identity", r, job=job, pod=pod, require_ready=True)
        terminal(job, pod)
        for target, field in (("job", "uid"), ("pod", "uid")):
            j, p = copy.deepcopy(job), copy.deepcopy(pod)
            (j if target == "job" else p)["metadata"][field] = "replacement"
            with self.assertRaises(ValueError):
                evidence("completion", r, job=j, pod=p, expected_identity=original)
        p = copy.deepcopy(pod)
        p["status"]["containerStatuses"][0]["containerID"] = "containerd://" + "e" * 64
        with self.assertRaises(ValueError):
            evidence("completion", r, job=job, pod=p, expected_identity=original)
        p = copy.deepcopy(pod)
        p["spec"]["containers"][0]["readinessProbe"] = {
            "exec": {"command": ["unwanted"]}
        }
        with self.assertRaises(ValueError):
            evidence("completion", r, job=job, pod=p, expected_identity=original)

    def test_native_failure_is_retained_and_success_requires_exact_terminal_state(self):
        r = request("retained")
        job, pod = objects(evidence("manifest", r))
        original = evidence("identity", r, job=job, pod=pod, require_ready=False)
        self.assertEqual(
            evidence("completion", r, job=job, pod=pod, expected_identity=original)[
                "state"
            ],
            "pending",
        )
        terminal(job, pod, True)
        self.assertEqual(
            evidence("completion", r, job=job, pod=pod, expected_identity=original)[
                "state"
            ],
            "failed",
        )
        terminal(job, pod)
        for change in ({"succeeded": True}, {"succeeded": 1.0}, {"active": 1}):
            j = copy.deepcopy(job)
            j["status"].update(change)
            with self.assertRaises(ValueError):
                evidence("completion", r, job=j, pod=pod, expected_identity=original)
        pod["status"]["containerStatuses"][0]["state"]["running"] = {}
        with self.assertRaises(ValueError):
            evidence("completion", r, job=job, pod=pod, expected_identity=original)

    def test_security_overrides_are_refused_in_job_and_pod(self):
        r = request()
        job, pod = objects(evidence("manifest", r))
        job["spec"]["template"]["spec"]["containers"][0]["securityContext"][
            "privileged"
        ] = False
        pod["spec"]["containers"][0]["securityContext"]["capabilities"]["add"] = []
        evidence("identity", r, job=job, pod=pod, require_ready=True)
        for field, value in (
            ("runAsUser", 0),
            ("runAsGroup", 0),
            ("runAsNonRoot", False),
            ("seccompProfile", {"type": "Unconfined"}),
        ):
            for scope in ("job", "pod"):
                j, p = copy.deepcopy(job), copy.deepcopy(pod)
                spec = j["spec"]["template"]["spec"] if scope == "job" else p["spec"]
                spec["containers"][0]["securityContext"][field] = value
                with self.subTest(field=field, scope=scope), self.assertRaisesRegex(
                    ValueError, "container security override"
                ):
                    evidence("identity", r, job=j, pod=p, require_ready=True)

    def test_default_token_projection_only_accepts_local_standard_sources(self):
        r = request("retained")
        job, pod = objects(evidence("manifest", r))
        volume = {
            "name": "kube-api-access-abcde",
            "projected": {
                "defaultMode": 420,
                "sources": [
                    {
                        "serviceAccountToken": {
                            "expirationSeconds": 3607,
                            "path": "token",
                        }
                    },
                    {
                        "configMap": {
                            "name": "kube-root-ca.crt",
                            "items": [{"key": "ca.crt", "path": "ca.crt"}],
                        }
                    },
                    {
                        "downwardAPI": {
                            "items": [
                                {
                                    "path": "namespace",
                                    "fieldRef": {
                                        "apiVersion": "v1",
                                        "fieldPath": "metadata.namespace",
                                    },
                                }
                            ]
                        }
                    },
                ],
            },
        }
        pod["spec"]["volumes"] = [volume]
        pod["spec"]["containers"][0]["volumeMounts"] = [
            {
                "name": volume["name"],
                "mountPath": "/var/run/secrets/kubernetes.io/serviceaccount",
                "readOnly": True,
            }
        ]
        evidence("identity", r, job=job, pod=pod, require_ready=False)
        volume["projected"]["sources"][1]["configMap"]["name"] = "foreign-config"
        with self.assertRaises(ValueError):
            evidence("identity", r, job=job, pod=pod, require_ready=False)


class FakeAPI:
    def __init__(self):
        self.jobs = {}
        self.pods = {}
        self.calls = []
        self.replace_after_logs = False
        self.log_code = 0
        self.create_code = 0
        self.create_timeout = False

    def __call__(self, args, **kwargs):
        self.calls.append((args, kwargs))
        out = ""
        code = 0
        if args[0] == "create":
            manifest = json.loads(kwargs["stdin"])
            job, pod = objects(manifest)
            name = job["metadata"]["name"]
            self.jobs[name] = job
            self.pods[pod["metadata"]["name"]] = pod
            out = json.dumps(job)
            code = self.create_code
            if self.create_timeout:
                raise subprocess.TimeoutExpired(args, 35)
        elif args[:2] == ["get", "pods"]:
            name = args[args.index("-l") + 1].removeprefix("job-name=")
            out = json.dumps(
                {
                    "items": [
                        p
                        for p in self.pods.values()
                        if p["metadata"]["ownerReferences"][0]["name"] == name
                    ]
                }
            )
        elif args[:2] == ["get", "job"]:
            out = json.dumps(self.jobs[args[2]])
        elif args[:2] == ["get", "pod"]:
            out = json.dumps(self.pods[args[2]])
        elif args[0] == "exec":
            out = "a" * 64 + "  binary\n"
        elif args[0] == "logs":
            out = "original complete stream\n"
            code = self.log_code
            if self.replace_after_logs:
                self.pods[args[1]]["metadata"]["uid"] = "replacement"
        return types.SimpleNamespace(
            stdout=out, stderr="capture failed" if code else "", returncode=code
        )


class Transport(unittest.TestCase):
    def setUp(self):
        self.directory = tempfile.TemporaryDirectory()
        self.root = Path(self.directory.name).resolve()
        self.data = self.root / "production"
        self.data.mkdir()
        self.pin = require_reporter()[1]
        self.api = FakeAPI()

        @contextlib.contextmanager
        def client(expected_sha=None):
            if expected_sha is not None and expected_sha != self.pin:
                raise RuntimeError("stale outer reporter pin")
            yield self.api, self.pin, copy.deepcopy(OWNER)

        self.patches = [
            patch.object(lab, "STATE", self.root),
            patch.object(lab, "DATA", self.data),
            patch.object(lab, "_job_client", client),
            patch.object(lab, "call", return_value="a" * 64 + "  binary\n"),
            patch.object(lab.os, "getuid", return_value=1000),
            patch.object(lab.os, "getgid", return_value=1000),
        ]
        for p in self.patches:
            p.start()
        self.addCleanup(self.directory.cleanup)
        for p in self.patches:
            self.addCleanup(p.stop)
        self.case = self.data / "cases" / RUN
        self.actor = self.case / "east"
        self.actor.mkdir(parents=True)
        r = request()
        (self.actor / "case.json").write_text(json.dumps(r["plan"]))
        (self.case / "experiment.json").write_text(json.dumps(r["experiment"]))

    def test_actor_gate_and_immutable_receipt_then_completion(self):
        name = lab.job(RUN, "east", "producer", expected_sha=self.pin)
        self.assertTrue((self.actor / "start-producer").is_file())
        record = json.loads((self.case / (name + "-job.json")).read_text())
        self.assertIn("container_id", record["identity"])
        terminal(self.api.jobs[name], self.api.pods[record["pod"]])
        self.assertTrue(lab.completed(name, self.case, expected_sha=self.pin))
        self.assertTrue((self.case / ("completed-job-" + name + ".json")).is_file())

    def test_ambiguous_create_keeps_intent_and_same_role_cannot_retry(self):
        self.api.create_code = 1
        with self.assertRaisesRegex(RuntimeError, "ambiguous"):
            lab.job(RUN, "east", "producer")
        self.assertFalse((self.actor / "start-producer").exists())
        with self.assertRaisesRegex(RuntimeError, "intent"):
            lab.job(RUN, "east", "producer")
        self.assertEqual(sum(args[0] == "create" for args, _ in self.api.calls), 1)

    def test_create_timeout_retains_unknown_job_and_blocks_gate_retry(self):
        self.api.create_timeout = True
        with self.assertRaises(subprocess.TimeoutExpired):
            lab.job(RUN, "east", "producer")
        self.assertEqual(len(self.api.jobs), 1)
        self.assertTrue((self.actor / "intent-producer.json").is_file())
        self.assertFalse((self.actor / "start-producer").exists())
        with self.assertRaisesRegex(RuntimeError, "intent"):
            lab.job(RUN, "east", "producer")
        self.assertEqual(sum(args[0] == "create" for args, _ in self.api.calls), 1)

    def test_concurrent_intent_publication_cannot_launch_second_job(self):
        original = lab._write_job_log
        intent = self.actor / "intent-producer.json"

        def competing_writer(path, text):
            if path == intent:
                path.write_text("first controller owns this intent\n")
            return original(path, text)

        with patch.object(lab, "_write_job_log", side_effect=competing_writer):
            with self.assertRaises(FileExistsError):
                lab.job(RUN, "east", "producer")
        self.assertFalse(self.api.calls)
        self.assertEqual(intent.read_text(), "first controller owns this intent\n")
        self.assertFalse((self.actor / "start-producer").exists())

    def test_old_gate_or_outer_pin_prevents_creation(self):
        (self.actor / "start-producer").touch()
        with self.assertRaises(RuntimeError):
            lab.job(RUN, "east", "producer")
        self.assertFalse(self.api.calls)
        (self.actor / "start-producer").unlink()
        with self.assertRaises(RuntimeError):
            lab.job(RUN, "east", "producer", expected_sha="0" * 64)
        self.assertFalse(self.api.calls)

    def launch_retained(self):
        evidence = self.data / "lifecycle" / "readback"
        name = lab.retained_job("east", "orders-123", "lifecycle-v3", 1000, evidence)
        record = json.loads((evidence / (name + "-job.json")).read_text())
        terminal(self.api.jobs[name], self.api.pods[record["pod"]])
        return name, evidence

    def test_retained_request_completion_and_pending(self):
        name, evidence = self.launch_retained()
        self.api.jobs[name].pop("status")
        self.assertFalse(lab.completed(name, evidence))
        terminal(self.api.jobs[name], next(iter(self.api.pods.values())))
        self.assertTrue(lab.completed(name, evidence))

    def test_failed_job_stays_failed_even_when_log_capture_fails(self):
        name, evidence = self.launch_retained()
        terminal(self.api.jobs[name], next(iter(self.api.pods.values())), True)
        self.api.log_code = 1
        with self.assertRaisesRegex(RuntimeError, "workload failed"):
            lab.completed(name, evidence)
        self.assertTrue((evidence / ("failed-job-" + name + ".json")).is_file())
        self.assertFalse((evidence / ("completed-job-" + name + ".json")).exists())

    def test_log_failure_or_replacement_cannot_publish_completion(self):
        for replaced in (False, True):
            name, evidence = self.launch_retained()
            self.api.log_code = 0 if replaced else 1
            self.api.replace_after_logs = replaced
            with self.assertRaises((RuntimeError, ValueError)):
                lab.completed(name, evidence)
            self.assertFalse((evidence / ("completed-job-" + name + ".json")).exists())
            self.assertTrue(list(evidence.glob(name + "-capture-*.stdout")))

    def test_missing_or_moved_receipt_refuses_before_api(self):
        with self.assertRaises(FileNotFoundError):
            lab.completed("retained-east-" + "1" * 16, self.case)
        self.assertFalse(self.api.calls)
        name, evidence = self.launch_retained()
        target = self.case / (name + "-job.json")
        target.write_bytes((evidence / target.name).read_bytes())
        self.api.calls.clear()
        with self.assertRaisesRegex(RuntimeError, "another evidence"):
            lab.completed(name, self.case)
        self.assertFalse(self.api.calls)


class JobCommand(unittest.TestCase):
    def execute(self, script, *, timeout=5, stdin=None):
        return lab._run_job_command(
            [sys.executable, "-c", script], stdin=stdin, timeout=timeout
        )

    def test_duplex_input_and_output(self):
        data = "é" * 40_000
        result = self.execute(
            "import sys\nsys.stderr.write('a' * 80_000)\n"
            "sys.stdout.buffer.write(sys.stdin.buffer.read())\n",
            stdin=data,
        )
        self.assertEqual((result.returncode, result.stdout), (0, data))
        self.assertEqual(result.stderr, "a" * 80_000)

    def test_each_output_is_capped_even_when_the_child_keeps_writing(self):
        for fd in (1, 2):
            with self.subTest(fd=fd), self.assertRaisesRegex(
                RuntimeError, "output exceeds 4 MiB"
            ):
                self.execute(f"import os\nwhile True: os.write({fd}, b'x' * 65536)")

    def test_stalled_child_times_out_even_with_pending_input(self):
        with self.assertRaises(subprocess.TimeoutExpired):
            self.execute(
                "import time; time.sleep(60)", timeout=0.1, stdin="x" * 100_000
            )


class PrivateClient(unittest.TestCase):
    def setUp(self):
        self.directory = tempfile.TemporaryDirectory()
        self.root = Path(self.directory.name).resolve()
        self.config = self.root / "kubeconfig"
        self.view = {
            "apiVersion": "v1",
            "kind": "Config",
            "current-context": lab.CONTEXT,
            "contexts": [
                {"name": lab.CONTEXT, "context": {"cluster": "owned", "user": "owned"}}
            ],
            "clusters": [
                {
                    "name": "owned",
                    "cluster": {
                        "server": "https://127.0.0.1:4443",
                        "certificate-authority-data": "local-inline-ca",
                    },
                }
            ],
            "users": [
                {
                    "name": "owned",
                    "user": {
                        "client-certificate-data": "local-inline-cert",
                        "client-key-data": "local-inline-key",
                    },
                }
            ],
        }
        self.config.write_text(json.dumps(self.view))
        self.config.chmod(0o600)
        self.owner = copy.deepcopy(OWNER)
        self.calls = []
        self.private_config = None
        self.stall = False

        def command(argv, **kwargs):
            self.calls.append(argv)
            descriptor_path = argv[argv.index("--kubeconfig") + 1]
            self.private_config = Path(descriptor_path)
            self.assertEqual(self.private_config.stat().st_mode & 0o777, 0o600)
            self.assertEqual(self.private_config.parent.stat().st_mode & 0o777, 0o700)
            raw = self.private_config.read_bytes()
            self.assertEqual(self.private_config.read_bytes(), raw)
            value = json.loads(raw)
            if "config" not in argv and self.stall:
                raise subprocess.TimeoutExpired(argv, kwargs["timeout"])
            return subprocess.CompletedProcess(
                argv, 0, json.dumps(value if "config" in argv else {"items": []}), ""
            )

        self.patches = [
            patch.object(lab, "STATE", self.root),
            patch.object(lab, "CONFIG", self.config),
            patch.object(
                lab, "require_reporter", return_value=(Path("/fake/reporter"), "f" * 64)
            ),
            patch.object(lab, "owner", side_effect=lambda: copy.deepcopy(self.owner)),
            patch.object(
                lab,
                "node",
                return_value={
                    "Id": NODES[CONTROL],
                    "NetworkSettings": {"Ports": {"6443/tcp": [{"HostPort": "4443"}]}},
                },
            ),
            patch.object(lab.shutil, "which", return_value="/fake/kubectl"),
            patch.object(lab, "_run_job_command", side_effect=command),
        ]
        for p in self.patches:
            p.start()
        self.addCleanup(self.directory.cleanup)
        for p in self.patches:
            self.addCleanup(p.stop)

    def no_named_credentials(self):
        self.assertEqual(
            [p.name for p in self.root.rglob("*") if p.is_file()], ["kubeconfig"]
        )
        self.assertFalse(self.private_config.exists())

    def test_private_regular_config_explicit_context_and_cleanup(self):
        with lab._job_client("f" * 64) as (api, pin, owner):
            self.assertEqual(pin, "f" * 64)
            self.assertEqual(owner, OWNER)
            self.assertEqual(
                json.loads(api(["get", "pods", "-o", "json"]).stdout), {"items": []}
            )
            self.assertTrue(
                all(
                    lab.CONTEXT in args and "--cache-dir" in args for args in self.calls
                )
            )
        self.no_named_credentials()

    def test_foreign_endpoint_plugins_proxies_or_external_cert_refuse_before_api(self):
        for kind in ("server", "plugin", "proxy", "external-cert"):
            view = copy.deepcopy(self.view)
            if kind == "server":
                view["clusters"][0]["cluster"][
                    "server"
                ] = "https://foreign.invalid:4443"
            elif kind == "plugin":
                view["users"][0]["user"] = {"exec": {"command": "foreign-helper"}}
            elif kind == "proxy":
                view["clusters"][0]["cluster"]["proxy-url"] = "https://foreign.invalid"
            else:
                view["users"][0]["user"] = {
                    "client-certificate": "/foreign/cert",
                    "client-key": "/foreign/key",
                }
            self.config.write_text(json.dumps(view))
            self.calls.clear()
            with self.subTest(kind=kind), self.assertRaises(RuntimeError):
                with lab._job_client():
                    self.fail("foreign context was admitted")
            self.assertEqual(len(self.calls), 1)
            self.assertIn("config", self.calls[0])
            self.no_named_credentials()

    def test_changed_config_or_owner_refuses_before_request(self):
        for kind in ("config", "owner"):
            self.config.write_text(json.dumps(self.view))
            self.owner = copy.deepcopy(OWNER)
            self.calls.clear()
            with lab._job_client() as (api, _, _):
                if kind == "config":
                    self.config.write_text("changed")
                else:
                    self.owner["nodes"][CONTROL] = "replacement"
                with self.assertRaises(RuntimeError):
                    api(["get", "pods", "-o", "json"])
            self.assertEqual(len(self.calls), 1)
            self.no_named_credentials()

    def test_replaced_private_config_refuses_before_api(self):
        with lab._job_client() as (api, _, _):
            self.private_config.write_text("foreign")
            with self.assertRaisesRegex(RuntimeError, "private Job configuration"):
                api(["get", "pods", "-o", "json"])
        self.assertEqual(len(self.calls), 1)
        self.no_named_credentials()

    def test_stalled_request_closes_private_descriptors(self):
        with self.assertRaises(subprocess.TimeoutExpired):
            with lab._job_client() as (api, _, _):
                self.stall = True
                api(["get", "pods", "-o", "json"], timeout=1)
        self.no_named_credentials()

    def test_fifo_or_linked_job_file_cannot_block_or_read_foreign_state(self):
        fifo = self.root / "fifo"
        os.mkfifo(fifo)
        with self.assertRaises(RuntimeError):
            lab._job_file(fifo)
        foreign = self.root.parent / ("foreign-" + self.root.name)
        foreign.write_text("not read")
        self.addCleanup(foreign.unlink)
        linked = self.root / "linked"
        linked.symlink_to(foreign)
        with self.assertRaises(RuntimeError):
            lab._job_file(linked)
        self.assertFalse(self.calls)


if __name__ == "__main__":
    unittest.main()
