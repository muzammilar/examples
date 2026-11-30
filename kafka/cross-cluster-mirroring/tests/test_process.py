"""Pure fault admission and fake native transport; no Kubernetes or Docker calls."""

import copy
import json
from pathlib import Path
import tempfile
import unittest
from unittest.mock import Mock, patch

import replication_control as control
from order_history import require_reporter


def members():
    pods = [
        f"{side}-{side}-{role}-{i}"
        for side in ("east", "west")
        for role, numbers in (("controllers", range(3)), ("brokers", range(3, 6)))
        for i in numbers
    ]
    pods += [f"replication-mirrormaker2-{i}" for i in range(2)]
    return {
        pod
        + "/"
        + (
            "kafka"
            if not pod.startswith("replication-")
            else "replication-mirrormaker2"
        ): {
            "pod": pod,
            "name": (
                "kafka"
                if not pod.startswith("replication-")
                else "replication-mirrormaker2"
            ),
            "uid": f"pod-{i}",
            "node": "owned-worker",
            "container": format(i + 1, "064x"),
            "ready": True,
            "restarts": 0,
        }
        for i, pod in enumerate(pods)
    }


def inspect(member):
    return {
        "status": {
            "id": member["container"],
            "state": "CONTAINER_RUNNING",
            "labels": {
                "io.kubernetes.container.name": member["name"],
                "io.kubernetes.pod.name": member["pod"],
                "io.kubernetes.pod.uid": member["uid"],
                "io.kubernetes.pod.namespace": "kafka",
            },
        },
        "info": {
            "pid": 100,
            "runtimeSpec": {
                "mounts": [
                    {
                        "destination": "/var/lib/kafka/data",
                        "type": "bind",
                        "source": "/var/lib/kubelet/pods/"
                        + member["uid"]
                        + "/volumes/kubernetes.io~empty-dir/data",
                        "options": ["rw", "rbind", "rprivate"],
                    }
                ]
            },
        },
    }


class ProcessTests(unittest.TestCase):
    def setUp(self):
        self.experiment = control.Experiment.__new__(control.Experiment)
        self.experiment.reporter_sha = require_reporter()[1]
        self.before = members()
        self.target = "west-west-brokers-5/kafka"
        self.old = self.before[self.target]
        self.inspection = inspect(self.old)
        self.partitions = [{"topic": "orders-123", "partition": 0, "leader": 5}]

    def evidence(self, mode, **fields):
        request = {"before": self.before, "target": self.target, **fields}
        return self.experiment.process_evidence(mode, **request)

    def target_admission(self, **fields):
        return self.evidence(
            "target",
            operation="west-broker-crash",
            topic="orders-123",
            partitions=self.partitions,
            inspection=self.inspection,
            **fields,
        )

    def pod(self):
        return {
            "apiVersion": "v1",
            "kind": "Pod",
            "metadata": {
                "name": self.old["pod"],
                "uid": self.old["uid"],
                "namespace": "kafka",
            },
            "spec": {
                "nodeName": self.old["node"],
                "volumes": [{"name": "data", "emptyDir": {}}],
            },
        }

    def test_target_native_pid_and_exact_leader(self):
        admitted = self.target_admission()
        self.assertEqual(admitted["pid"], 100)
        self.assertTrue(admitted["old_volume"].endswith("/data"))
        for field, value in (
            ("io.kubernetes.pod.namespace", "foreign"),
            ("io.kubernetes.pod.name", "foreign"),
            ("io.kubernetes.container.name", "foreign"),
            ("io.kubernetes.pod.uid", "foreign"),
        ):
            changed = copy.deepcopy(self.inspection)
            changed["status"]["labels"][field] = value
            with self.assertRaises(RuntimeError):
                self.evidence(
                    "target",
                    operation="west-broker-crash",
                    topic="orders-123",
                    partitions=self.partitions,
                    inspection=changed,
                )
        for pid in (1, 100.0, "100", True, 2**63):
            changed = copy.deepcopy(self.inspection)
            changed["info"]["pid"] = pid
            with self.assertRaises(RuntimeError):
                self.evidence(
                    "target",
                    operation="west-broker-crash",
                    topic="orders-123",
                    partitions=self.partitions,
                    inspection=changed,
                )
        self.partitions[0]["leader"] = 4
        with self.assertRaises(RuntimeError):
            self.target_admission()

    def test_worker_must_own_a_running_source_task(self):
        target = "replication-mirrormaker2-0/replication-mirrormaker2"
        worker = self.before[target]
        status = {
            "east->west.MirrorSourceConnector": {
                "status": {
                    "tasks": [
                        {
                            "id": 0,
                            "state": "RUNNING",
                            "worker_id": worker["pod"]
                            + ".replication-mirrormaker2.kafka.svc:8083",
                        }
                    ]
                }
            }
        }

        def check():
            return self.experiment.process_evidence(
                "target",
                before=self.before,
                target=target,
                operation="mm2-worker-crash",
                connect=status,
                inspection=inspect(worker),
            )

        self.assertIsNone(check()["old_volume"])
        status["east->west.MirrorSourceConnector"]["status"]["tasks"][0][
            "worker_id"
        ] = "other.replication-mirrormaker2.kafka.svc:8083"
        with self.assertRaises(RuntimeError):
            check()

    def test_full_role_roster_and_no_aliased_containers(self):
        del self.before["east-east-controllers-0/kafka"]
        with self.assertRaises(RuntimeError):
            self.target_admission()
        self.before = members()
        self.before["east-east-controllers-0/kafka"]["container"] = self.old[
            "container"
        ]
        with self.assertRaises(RuntimeError):
            self.target_admission()

    def test_volume_is_one_writable_uid_owned_emptydir(self):
        original = self.inspection
        uid = self.old["uid"]
        self.assertTrue(control.data_volume(original, uid).endswith("/data"))
        for source in (
            f"/var/lib/kubelet/pods/{uid}/volumes/kubernetes.io~empty-dir/data/../../foreign",
            f"/var/lib/kubelet/pods/{uid}-suffix/volumes/kubernetes.io~empty-dir/data",
            f"/var/lib/kubelet/pods/{uid}/volumes/kubernetes.io~empty-dir/",
        ):
            changed = copy.deepcopy(original)
            changed["info"]["runtimeSpec"]["mounts"][0]["source"] = source
            with self.assertRaises(RuntimeError):
                control.data_volume(changed, uid)
        changed = copy.deepcopy(original)
        changed["info"]["runtimeSpec"]["mounts"][0]["options"] = ["rw", "ro"]
        with self.assertRaises(RuntimeError):
            control.data_volume(changed, uid)
        changed = copy.deepcopy(original)
        changed["info"]["runtimeSpec"]["mounts"] *= 2
        with self.assertRaises(RuntimeError):
            control.data_volume(changed, uid)

    def test_exact_cgroup_and_unambiguous_native_fence(self):
        identifier = self.old["container"]
        for leaf in (identifier, f"cri-containerd-{identifier}.scope"):
            self.assertTrue(self.evidence("cgroup", cgroup=f"0::/kubepods/{leaf}\n"))
        for leaf in ("prefix-" + identifier, identifier + "-suffix"):
            with self.assertRaises(RuntimeError):
                self.evidence("cgroup", cgroup=f"0::/kubepods/{leaf}\n")
        running = {"id": identifier, "state": "CONTAINER_RUNNING"}
        self.assertFalse(self.evidence("exited", records={"containers": [running]}))
        with self.assertRaises(RuntimeError):
            self.evidence("exited", records={"containers": [running, running]})
        with self.assertRaises(RuntimeError):
            self.evidence("pod-fenced", records={"containers": [running]})
        for state in ("CONTAINER_UNKNOWN", "not-a-native-state"):
            unknown = running | {"state": state}
            with self.assertRaises(RuntimeError):
                self.evidence("pod-fenced", records={"containers": [unknown]})
        self.assertTrue(self.evidence("exited", records={"containers": []}))

    def test_restart_and_survivors_keep_original_native_owners(self):
        self.assertFalse(
            self.evidence("restarted", after=self.before, empty_disk=False)
        )
        after = copy.deepcopy(self.before)
        after[self.target].update(container="f" * 64, restarts=1)
        self.assertTrue(self.evidence("restarted", after=after, empty_disk=False))
        after[self.target]["uid"] = "new-pod"
        with self.assertRaises(RuntimeError):
            self.evidence("restarted", after=after, empty_disk=False)
        self.assertTrue(self.evidence("restarted", after=after, empty_disk=True))
        after["east-east-controllers-0/kafka"]["node"] = "other-node"
        with self.assertRaises(RuntimeError):
            self.evidence("restarted", after=after, empty_disk=True)
        with self.assertRaises(RuntimeError):
            self.experiment.process_evidence(
                "survivors", before=self.before, after=after, allowed=[self.target]
            )

    def test_pod_and_volume_replacement_are_bound_to_both_uids(self):
        source = control.data_volume(self.inspection, self.old["uid"])
        deletion = self.evidence(
            "pod", pod=self.pod(), old_volume=source, inspection=self.inspection
        )
        self.assertEqual(deletion["options"]["preconditions"], {"uid": self.old["uid"]})
        changed = self.pod()
        changed["metadata"]["uid"] = "replacement"
        with self.assertRaises(RuntimeError):
            self.evidence(
                "pod", pod=changed, old_volume=source, inspection=self.inspection
            )
        changed = self.pod()
        changed["metadata"]["namespace"] = "foreign"
        with self.assertRaises(RuntimeError):
            self.evidence(
                "pod", pod=changed, old_volume=source, inspection=self.inspection
            )
        changed = self.pod()
        changed["spec"]["volumes"][0]["emptyDir"]["medium"] = "Memory"
        with self.assertRaises(RuntimeError):
            self.evidence(
                "pod", pod=changed, old_volume=source, inspection=self.inspection
            )
        after = copy.deepcopy(self.before)
        after[self.target].update(container="f" * 64, uid="replacement")
        new = inspect(after[self.target])
        self.assertNotEqual(
            self.evidence(
                "volume-after",
                after=after,
                inspection=new,
                old_inspection=self.inspection,
                old_volume=source,
                empty_disk=True,
            ),
            source,
        )
        with self.assertRaises(RuntimeError):
            self.evidence(
                "volume-after",
                after=after,
                inspection=new,
                old_inspection=self.inspection,
                old_volume=source,
                empty_disk=False,
            )

    def test_partial_cleanup_observation_is_not_authorization(self):
        self.assertTrue(self.evidence("deleting", pods={"items": []}))
        with self.assertRaises(RuntimeError):
            self.evidence(
                "deleting", pods={"items": [], "metadata": {"continue": "more"}}
            )
        with self.assertRaises(RuntimeError):
            self.evidence("deleting", pods={"items": [self.pod()]})
        self.assertFalse(self.evidence("directory-removed", entries=[self.old["uid"]]))
        self.assertTrue(self.evidence("directory-removed", entries=["replacement"]))

    def exercise_crash(
        self, conflict=False, stop_failure=False, node_replaced=None, refuse=None
    ):
        before, target, old = self.before, self.target, self.old
        after = copy.deepcopy(before)
        after[target].update(uid="replacement", container="f" * 64, restarts=0)
        active = {"kubelet": True}
        commands = []
        node_lookups = 0
        cri_lists = 0

        def node_lookup(name):
            nonlocal node_lookups
            node_lookups += 1
            replaced = (node_replaced == "initial" and node_lookups == 1) or (
                node_replaced == "after" and node_lookups == 2
            )
            return {"Id": "replacement-node" if replaced else "immutable-node"}

        def call(argv, **kwargs):
            nonlocal cri_lists
            commands.append((argv, kwargs))
            if "inspect" in argv:
                replacement = argv[-1] != old["container"]
                value = inspect(after[target] if replacement else old)
                if replacement and refuse == "replacement":
                    value["status"]["labels"]["io.kubernetes.pod.namespace"] = "foreign"
                return json.dumps(value)
            if "cat" in argv:
                return f"0::/kubepods/cri-containerd-{old['container']}.scope\n"
            if "systemctl" in argv:
                if "stop" in argv:
                    active["kubelet"] = False
                    if stop_failure:
                        raise RuntimeError("stop response lost")
                if "start" in argv:
                    active["kubelet"] = True
                return "active\n" if active["kubelet"] else "inactive\n"
            if "ps" in argv:
                cri_lists += 1
                return json.dumps(
                    {
                        "containers": [
                            {
                                "id": old["container"],
                                "state": (
                                    "CONTAINER_RUNNING"
                                    if refuse == "fence" and cri_lists == 2
                                    else "CONTAINER_EXITED"
                                ),
                                "labels": {"io.kubernetes.pod.uid": old["uid"]},
                            }
                        ]
                    }
                )
            if "delete" in argv:
                self.assertEqual(
                    json.loads(kwargs["stdin"])["preconditions"]["uid"], old["uid"]
                )
                self.assertIn("--raw", argv)
                if conflict:
                    raise RuntimeError("Conflict: Pod UID was replaced")
                return '{"status":"Success"}'
            if "ls" in argv:
                return "replacement\n"
            return ""

        with tempfile.TemporaryDirectory() as directory:
            e = self.experiment
            e.root = Path(directory)
            e.operation = "west-empty-disk"
            e.topic = "orders-123"
            e.allowed_replacements = set()
            e.alive = Mock()
            e.phase = Mock()
            with patch.object(
                control, "identities", side_effect=[before, after]
            ), patch.object(control, "cli", return_value=self.partitions), patch.object(
                control, "partitions", side_effect=lambda x: x
            ), patch.object(
                control.lab, "node", side_effect=node_lookup
            ), patch.object(
                control.lab,
                "owner",
                return_value={"nodes": {"owned-worker": "immutable-node"}},
            ), patch.object(
                control.lab, "call", side_effect=call
            ), patch.object(
                control.lab,
                "kube",
                side_effect=[
                    self.pod(),
                    {"items": [self.pod()] if refuse == "deleting" else []},
                ],
            ):
                if conflict or stop_failure or node_replaced or refuse:
                    with self.assertRaises(RuntimeError):
                        e.crash(target, True)
                    self.assertFalse((e.root / "fault-after.json").exists())
                    if conflict:
                        self.assertTrue(
                            (
                                e.root / "volume-replacement-delete-request.json"
                            ).is_file()
                        )
                        self.assertTrue(
                            (
                                e.root / "volume-replacement-delete-failure.json"
                            ).is_file()
                        )
                    if refuse:
                        names = {
                            "fence": "volume-replacement-containers.json",
                            "deleting": "volume-replacement-pods.json",
                            "replacement": "replacement-cri.json",
                        }
                        raw = json.loads((e.root / names[refuse]).read_text())
                        if refuse == "fence":
                            self.assertEqual(
                                raw["containers"][0]["state"], "CONTAINER_RUNNING"
                            )
                        elif refuse == "deleting":
                            self.assertEqual(
                                raw["items"][0]["metadata"]["uid"], old["uid"]
                            )
                        else:
                            self.assertEqual(
                                raw["status"]["labels"]["io.kubernetes.pod.namespace"],
                                "foreign",
                            )
                else:
                    e.crash(target, True)
                    self.assertTrue((e.root / "fault-after.json").is_file())
            self.assertTrue(
                active["kubelet"], "owned kubelet must resume on every attempted stop"
            )
            signals = [argv for argv, _ in commands if "kill" in argv]
            if stop_failure or node_replaced == "initial":
                self.assertFalse(signals)
            else:
                self.assertEqual(
                    signals,
                    [
                        [
                            "docker",
                            "exec",
                            "immutable-node",
                            "ctr",
                            "--namespace",
                            "k8s.io",
                            "tasks",
                            "kill",
                            "--signal",
                            "SIGKILL",
                            old["container"],
                        ]
                    ],
                )
            deletes = [argv for argv, _ in commands if "delete" in argv]
            self.assertEqual(
                len(deletes),
                (
                    0
                    if stop_failure or node_replaced == "initial" or refuse == "fence"
                    else 1
                ),
            )
            if node_replaced == "initial":
                self.assertFalse(
                    commands, "foreign node must be refused before any exec"
                )
            if node_replaced == "after":
                self.assertFalse(
                    any("replacement-node" in argv for argv, _ in commands)
                )

    def test_thin_transport_signals_task_and_uses_uid_precondition(self):
        self.exercise_crash()

    def test_replaced_pod_conflict_keeps_failure_and_resumes_kubelet(self):
        self.exercise_crash(conflict=True)

    def test_interrupted_stop_attempt_still_resumes_kubelet(self):
        self.exercise_crash(stop_failure=True)

    def test_same_name_node_replacement_is_refused_before_both_exec_points(self):
        for when in ("initial", "after"):
            with self.subTest(when=when):
                self.exercise_crash(node_replaced=when)

    def test_refused_native_observations_remain_raw_evidence(self):
        for stage in ("fence", "deleting", "replacement"):
            with self.subTest(stage=stage):
                self.exercise_crash(refuse=stage)


if __name__ == "__main__":
    unittest.main()
