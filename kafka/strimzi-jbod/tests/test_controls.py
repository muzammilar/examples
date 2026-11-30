"""Fail-closed native recovery parsing; no Kubernetes dependencies."""

import copy
import gzip
import hashlib
import json
from pathlib import Path
import tempfile
import unittest
from unittest.mock import patch

import control
import report


class PhysicalCaptureTests(unittest.TestCase):
    def test_binary_frames_and_contract_negatives(self):
        case = "a" * 32
        payloads = [(7, b"binary\x00\xff\tvalue\n"), (7, b"binary\x00\xff\tvalue\n"), (8, b"")]
        raw = b""
        digest = hashlib.sha256()
        expected = {}
        for offset, (sequence, payload) in enumerate(payloads):
            identity = f"{case}-order-{sequence}"
            body_hash = hashlib.sha256(payload).hexdigest()
            expected[identity] = body_hash
            raw += f"Offset:{offset}\t{identity}\t".encode() + payload + b"__KAFKA_RECORD_END__"
            digest.update(offset.to_bytes(8, "big", signed=True))
            digest.update(sequence.to_bytes(8, "big"))
            digest.update(body_hash.encode())
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory).resolve()
            path = root / "partition.raw"
            path.write_bytes(raw)
            journal = root / "producer.jsonl.gz"

            def write_intents(values):
                rows = [dict(stage="intent", id=key, sha256=value)
                        for key, value in values.items()]
                journal.write_bytes(gzip.compress(
                    b"".join(json.dumps(row).encode() + b"\n" for row in rows)
                ))

            write_intents(expected)
            intent_proof = report.validate_capture_intents(root, journal, case)
            arguments = (
                root, path, case, 3, digest.hexdigest(), journal,
                intent_proof["intent_sha256"],
            )
            result = report.physical_capture(*arguments)
            self.assertEqual(result, dict(
                records=3, physical_sha256=digest.hexdigest(),
                raw_bytes=len(raw), raw_sha256=hashlib.sha256(raw).hexdigest(),
            ))
            for changed in (
                raw[:-1], raw.replace(b"Offset:1", b"Offset:9"),
                raw.replace(b"-order-7", b"-order-0"),
                raw.replace(b"binary", b"broken", 1), raw + b"trailing",
            ):
                with self.subTest(changed=changed[:60]):
                    path.write_bytes(changed)
                    with self.assertRaises(ValueError):
                        report.physical_capture(*arguments)
            path.write_bytes(raw)
            for count, proof, intents in (
                (2, digest.hexdigest(), expected), (3.0, digest.hexdigest(), expected),
                (3, "0" * 64, expected), (3, digest.hexdigest(), {}),
                (3, digest.hexdigest(), None),
            ):
                with self.subTest(count=count, proof=proof, intents=intents):
                    if intents is None:
                        journal.unlink()
                    else:
                        write_intents(intents)
                    with self.assertRaises(ValueError):
                        report.physical_capture(
                            root, path, case, count, proof, journal,
                            intent_proof["intent_sha256"],
                        )
            write_intents(expected)
            linked = root / "linked.raw"
            linked.symlink_to(path)
            with self.assertRaises(ValueError):
                report.physical_capture(
                    root, linked, case, 3, digest.hexdigest(), journal,
                    intent_proof["intent_sha256"],
                )
            complete = journal.read_bytes()
            journal.write_bytes(complete[:-3])
            with self.assertRaises(ValueError):
                report.validate_capture_intents(root, journal, case)
            write_intents({})
            with self.assertRaisesRegex(ValueError, "journal is empty"):
                report.validate_capture_intents(root, journal, case)
            write_intents({case + "-order-7": "0" * 64})
            with gzip.open(journal, "ab") as stream:
                stream.write(json.dumps(dict(
                    stage="intent", id=case + "-order-7", sha256="1" * 64,
                )).encode() + b"\n")
            with self.assertRaisesRegex(ValueError, "conflicting"):
                report.validate_capture_intents(root, journal, case)

    def test_capture_preflight_precedes_runtime(self):
        import capture_failed_topic as capture
        with (
            patch.object(
                capture.report, "require_reporter", side_effect=RuntimeError("stale")
            ),
            patch.object(capture.lab, "owner") as owner,
        ):
            with self.assertRaisesRegex(RuntimeError, "stale"):
                capture.main()
            owner.assert_not_called()


class ProcessAdmissionTests(unittest.TestCase):
    def setUp(self):
        self.experiment = control.Experiment.__new__(control.Experiment)
        _, self.experiment.reporter_sha = report.require_reporter()
        self.target = "kafka-brokers-3"
        roles = [f"kafka-controllers-{i}" for i in range(3)] + [
            f"kafka-brokers-{i}" for i in range(3, 6)
        ]
        self.before = {
            role: {
                "uid": f"pod-{i}",
                "node": "worker",
                "container": format(i, "064x"),
                "restarts": 0,
                "ready": True,
            }
            for i, role in enumerate(roles, 1)
        }
        old = self.before[self.target]
        self.identifier = old["container"]
        self.inspection = {
            "info": {"pid": 90},
            "status": {
                "id": self.identifier,
                "state": "CONTAINER_RUNNING",
                "labels": {
                    "io.kubernetes.container.name": "kafka",
                    "io.kubernetes.pod.uid": old["uid"],
                    "io.kubernetes.pod.name": self.target,
                    "io.kubernetes.pod.namespace": "kafka",
                },
            },
        }

    def evidence(self, mode, **facts):
        return self.experiment.process_evidence(
            mode, target=self.target, before=self.before, **facts
        )

    def test_cri_pid_requires_exact_running_pod_and_integral_pid(self):
        self.assertEqual(self.evidence("pid", inspection=self.inspection), 90)
        for pid in (1, 90.0, "90", 2**63):
            with self.subTest(pid=pid), self.assertRaises(ValueError):
                self.evidence(
                    "pid", inspection=self.inspection | {"info": {"pid": pid}}
                )
        self.before["kafka-brokers-4"]["ready"] = False
        with self.assertRaisesRegex(ValueError, "all Kafka roles must be ready"):
            self.evidence("pid", inspection=self.inspection)
        self.before["kafka-brokers-4"]["ready"] = True
        self.inspection["status"]["labels"]["io.kubernetes.pod.namespace"] = "foreign"
        with self.assertRaises(ValueError):
            self.evidence("pid", inspection=self.inspection)

    def test_cgroup_requires_exact_container_scope(self):
        for name in (self.identifier, f"cri-containerd-{self.identifier}.scope"):
            self.assertTrue(self.evidence("cgroup", cgroup=f"0::/kubepods/{name}\n"))
        for malformed in (
            f"0::/kubepods/prefix-{self.identifier}\n",
            f"/kubepods/{self.identifier}\n",
            f"0::/kubepods/{self.identifier}\ninvalid",
        ):
            with self.assertRaises(ValueError):
                self.evidence("cgroup", cgroup=malformed)

    def test_cri_exit_rejects_duplicate_and_running_target(self):
        row = {"id": self.identifier, "state": "CONTAINER_RUNNING"}
        self.assertFalse(self.evidence("exited", records={"containers": [row]}))
        row["state"] = "CONTAINER_EXITED"
        self.assertTrue(self.evidence("exited", records={"containers": [row]}))
        for invalid in (
            [row, row],
            [{"id": 42}],
            [{"id": "f" * 64, "state": "invalid"}],
        ):
            with self.assertRaises(ValueError):
                self.evidence("exited", records={"containers": invalid})

    def test_fault_sends_signal_to_the_owned_task(self):
        old = self.before[self.target]
        after = self.before | {
            self.target: old | {"container": "f" * 64, "restarts": 1}
        }
        cgroup = f"0::/kubepods/cri-containerd-{self.identifier}.scope\n"
        exits = {"containers": [{"id": self.identifier, "state": "CONTAINER_EXITED"}]}
        with (
            tempfile.TemporaryDirectory() as directory,
            patch.object(control, "identities", side_effect=[self.before, after]),
            patch.object(control.lab, "docker_node", return_value={"Id": "owned-node"}),
            patch.object(
                control.lab,
                "call",
                side_effect=[
                    json.dumps(self.inspection),
                    cgroup,
                    "",
                    json.dumps(exits),
                ],
            ) as commands,
        ):
            self.experiment.root = Path(directory)
            self.experiment.phases = []
            self.experiment.crash(self.target)
            self.assertEqual(
                commands.call_args_list[2].args[0],
                [
                    "docker",
                    "exec",
                    "owned-node",
                    "ctr",
                    "--namespace",
                    "k8s.io",
                    "tasks",
                    "kill",
                    "--signal",
                    "SIGKILL",
                    self.identifier,
                ],
            )
            self.assertEqual((Path(directory) / "crash-cgroup.txt").read_text(), cgroup)

    def test_restart_requires_retained_pod_and_survivors(self):
        self.assertFalse(self.evidence("restarted", after=self.before))
        original = self.before[self.target]
        restarted = original | {"container": "f" * 64, "restarts": 1}
        after = self.before | {self.target: restarted}
        self.assertTrue(self.evidence("restarted", after=after))
        for invalid in (
            after | {self.target: restarted | {"uid": "new"}},
            after | {self.target: restarted | {"restarts": 2}},
            after | {"kafka-brokers-4": after["kafka-brokers-4"] | {"node": "other"}},
        ):
            with self.assertRaises(ValueError):
                self.evidence("restarted", after=invalid)

    def test_live_progress_rejects_stale_foreign_or_stopping_actors(self):
        run = "a" * 32
        identity = {"run_id": run, "topic": "orders-" + run, "time": 50}
        writer = identity | {
            "acknowledged": 8,
            "enqueued": 10,
            "finish_requested": False,
        }
        reader = identity | {
            "unique_messages": 7,
            "deliveries": 8,
            "stopped_by_controller": False,
        }
        native = self.experiment.process_evidence
        self.assertTrue(native("progress", after=[writer, reader], run_id=run, now=51))
        for invalid in (
            writer | {"time": 20},
            writer | {"time": 55},
            writer | {"topic": "foreign"},
            writer | {"finish_requested": True},
            writer | {"aborted": True},
            writer | {"aborted": False},
            writer | {"acknowledged": 11},
            writer | {"acknowledged": 8.0},
        ):
            with self.assertRaises(ValueError):
                native("progress", after=[invalid, reader], run_id=run, now=51)
        after = [
            writer | {"acknowledged": 10, "time": 60},
            reader | {"unique_messages": 8, "time": 60},
        ]
        self.assertEqual(
            native("window", before=[writer, reader], after=after, run_id=run),
            {"ack_delta": 2, "read_delta": 1},
        )
        with self.assertRaisesRegex(ValueError, "counter moved backwards"):
            native(
                "window",
                before=[writer | {"enqueued": 100}, reader],
                after=after,
                run_id=run,
            )
        with self.assertRaises(ValueError):
            native(
                "window", before=[writer, reader], after=[after[0], reader], run_id=run
            )


class DiskAdmissionTests(unittest.TestCase):
    def setUp(self):
        self.experiment = control.Experiment.__new__(control.Experiment)
        _, self.experiment.reporter_sha = report.require_reporter()
        self.topic = "orders-" + "a" * 32
        self.directory = "/var/lib/kafka/data-1/kafka-log4"
        self.disk = {
            "logDir": self.directory,
            "error": None,
            "partitions": [
                {"partition": f"{self.topic}-{i}", "size": 100, "offsetLag": 0}
                for i in range(6)
            ],
        }
        self.snapshot = {
            "partitions": [
                {
                    "topic": self.topic,
                    "partition": i,
                    "leader": 4,
                    "replicas": [4, 3, 5],
                    "isr": [3, 4, 5],
                }
                for i in range(6)
            ],
            "log_dirs": {"brokers": [{"broker": 4, "logDirs": [self.disk]}]},
        }

    def disk_evidence(self, mode, **fields):
        return self.experiment.disk_evidence(mode, **fields)

    def test_plan_selects_partition_zero_owner_and_all_six_replicas(self):
        plan = self.disk_evidence("plan", snapshot=self.snapshot, topic=self.topic)
        self.assertEqual(
            (plan["broker"], plan["pod"], plan["directory"]),
            (4, "kafka-brokers-4", self.directory),
        )
        self.assertEqual([row["partition"] for row in plan["entries"]], list(range(6)))
        self.assertTrue(
            all(
                row["log_dirs"] == [self.directory, "any", "any"]
                for row in plan["entries"]
            )
        )
        self.snapshot["partitions"][0]["replicas"] = [4, 3, 3]
        with self.assertRaisesRegex(ValueError, "duplicate JBOD replica"):
            self.disk_evidence("plan", snapshot=self.snapshot, topic=self.topic)

    def test_movement_and_native_offline_are_independent_predicates(self):
        fields = {"snapshot": self.snapshot, "broker": 4, "topic": self.topic}
        self.assertTrue(self.disk_evidence("moved", **fields))
        self.assertFalse(self.disk_evidence("offline", **fields))
        self.disk["partitions"][0]["isFuture"] = True
        self.assertFalse(self.disk_evidence("moved", **fields))
        self.disk["partitions"][0]["isFuture"] = False
        self.disk["partitions"][-1] = self.disk["partitions"][0]
        with self.assertRaisesRegex(ValueError, "duplicate migrated partition"):
            self.disk_evidence("moved", **fields)
        self.disk["error"] = "KafkaStorageException"
        self.assertFalse(self.disk_evidence("offline", **fields))
        self.snapshot["partitions"][0]["isr"] = [3, 5]
        self.assertTrue(self.disk_evidence("offline", **fields))
        self.assertFalse(
            self.disk_evidence(
                "offline", **(fields | {"snapshot": {"transitional": True}})
            )
        )

    def test_metadata_and_restore_argv_stay_on_different_owned_disks(self):
        metadata = "/var/lib/kafka/data-0/kafka-log4"
        prop = f"metadata.log.dir={metadata}\n"
        self.assertEqual(self.disk_evidence("metadata", text=prop), metadata)
        for text in (
            prop + prop,
            prop.replace("data-0", "data-1"),
            prop.replace("kafka-log4", "../data-1/kafka-log4"),
        ):
            with self.subTest(text=text), self.assertRaises(ValueError):
                self.disk_evidence("metadata", text=text)
        good = f"755 {self.directory}\r\n700 {self.directory}/partition\r\n"
        self.assertEqual(
            self.disk_evidence("restore-modes", text=good, broker=4),
            [["755", self.directory], ["700", self.directory + "/partition"]],
        )
        for text in (
            good + good,
            f"755 {self.directory}/../foreign\n",
            f"755 {self.directory}/sub\n",
        ):
            with self.subTest(text=text), self.assertRaises(ValueError):
                self.disk_evidence("restore-modes", text=text, broker=4)

    def test_metadata_uses_java_property_boundaries_and_rejects_hidden_overrides(self):
        metadata = "/var/lib/kafka/data-0/kafka-log4"
        safe = "metadata.log.dir=" + metadata + "\n"
        for text in (
            " \tmetadata.log.dir : \t" + metadata + "\r\n",
            "metadata.log.dir " + metadata + "\n",
            "! ignored comment\\\r\nmetadata.log.dir=" + metadata + "\r",
            "# comment\nother.key=value\n" + safe,
        ):
            with self.subTest(text=text):
                self.assertEqual(self.disk_evidence("metadata", text=text), metadata)
        for text in (
            safe + "metadata.log.dir:/var/lib/kafka/data-1/kafka-log4\n",
            safe + " metadata.log.dir=/var/lib/kafka/data-1/kafka-log4\n",
            safe + "\fmetadata.log.dir /var/lib/kafka/data-1/kafka-log4\n",
            safe.rstrip("\n") + "\rmetadata.log.dir:/var/lib/kafka/data-1/kafka-log4\r",
            "metadata.log.dir=/var/lib/kafka/data-0/\\u002e\\u002e/data-1/kafka-log4\n",
            safe + "metadata\\.log\\.dir=/var/lib/kafka/data-1/kafka-log4\n",
            "other.key=value\\\n" + safe,
            safe.rstrip("\n") + "\\\r\n /../../data-1/kafka-log4\n",
            safe + "other\\u002ekey=value\n",
        ):
            with self.subTest(text=text), self.assertRaises(ValueError):
                self.disk_evidence("metadata", text=text)

    def test_repaired_leadership_requires_the_exact_election_roster(self):
        preferred = self.disk_evidence("preferred", snapshot=self.snapshot, broker=3)
        self.assertEqual(preferred["partitions"][0]["replicas"], [3, 4, 5])
        fields = {"broker": 3, "election": preferred["election"]}
        self.assertFalse(
            self.disk_evidence("leaders", snapshot=self.snapshot, **fields)
        )
        for partition in self.snapshot["partitions"]:
            partition["leader"] = 3
        self.assertTrue(self.disk_evidence("leaders", snapshot=self.snapshot, **fields))
        self.snapshot["partitions"].pop()
        self.assertFalse(
            self.disk_evidence("leaders", snapshot=self.snapshot, **fields)
        )
        self.snapshot["partitions"].clear()
        self.assertFalse(
            self.disk_evidence("leaders", snapshot=self.snapshot, **fields)
        )


class NativeTests(unittest.TestCase):
    def test_description(self):
        text = "Topic: orders-x Partition: 0 Leader: 3 Replicas: 3,4,5 Isr: 3,4,5"
        row = control.partitions(text)[0]
        self.assertEqual(row["leader"], 3)
        self.assertEqual(row["isr"], [3, 4, 5])
        with self.assertRaises(ValueError):
            control.partitions(text + "\n" + text)
        with self.assertRaises(ValueError):
            control.partitions("transport failure")

    def test_json_rejects_transport_error(self):
        with self.assertRaises(ValueError):
            control.embedded_json("connection refused")
        self.assertEqual(
            control.embedded_json('diagnostic\n{"brokers":[]}'), {"brokers": []}
        )

    @patch.object(control, "topics", return_value=["orders-x"])
    def test_full_replica_health(self, _):
        snapshot = {
            "partitions": [
                {
                    "topic": "orders-x",
                    "partition": p,
                    "leader": 3,
                    "replicas": [3, 4, 5],
                    "isr": [3, 4, 5],
                }
                for p in range(6)
            ],
            "identities": {
                f"kafka-{role}-{first + index}": {
                    "ready": True,
                    "node": f"kafka-strimzi-jbod-worker{number}",
                }
                for role, first in (("controllers", 0), ("brokers", 3))
                for index, number in enumerate(("", "2", "3"))
            },
            "quorum": 'LeaderId: 0\nCurrentVoters: [{"id":0},{"id":1},{"id":2}]\nMaxFollowerLag: 0',
            "log_dirs": {
                "brokers": [
                    {
                        "broker": b,
                        "logDirs": [
                            {
                                "logDir": f"/var/lib/kafka/data-0/kafka-log{b}",
                                "error": None,
                                "partitions": [
                                    {
                                        "partition": "orders-x-" + str(p),
                                        "offsetLag": 0,
                                        "isFuture": False,
                                    }
                                    for p in range(6)
                                ],
                            }
                        ],
                    }
                    for b in [3, 4, 5]
                ]
            },
        }
        self.assertTrue(control.healthy(snapshot))
        changes = [("partitions", 0, "isr", [3, 4]), ("partitions", 0, "leader", -1)]
        for key, index, field, value in changes:
            broken = copy.deepcopy(snapshot)
            broken[key][index][field] = value
            self.assertFalse(control.healthy(broken))
        for field, value in [("offsetLag", 1), ("isFuture", True)]:
            broken = copy.deepcopy(snapshot)
            broken["log_dirs"]["brokers"][1]["logDirs"][0]["partitions"][0][field] = (
                value
            )
            self.assertFalse(control.healthy(broken))
        broken = copy.deepcopy(snapshot)
        broken["log_dirs"]["brokers"][1]["logDirs"][0]["error"] = (
            "KafkaStorageException"
        )
        self.assertFalse(control.healthy(broken))
        broken = copy.deepcopy(snapshot)
        broken["partitions"].pop()
        self.assertFalse(control.healthy(broken))

        broken = copy.deepcopy(snapshot)
        broken["partitions"].append(broken["partitions"][0])
        self.assertFalse(control.healthy(broken))
        broken = copy.deepcopy(snapshot)
        brokers = broken["log_dirs"]["brokers"]
        brokers.append(brokers[0])
        self.assertFalse(control.healthy(broken))
        broken = copy.deepcopy(snapshot)
        directories = broken["log_dirs"]["brokers"][0]["logDirs"]
        directories.append(directories[0])
        self.assertFalse(control.healthy(broken))

        broken = copy.deepcopy(snapshot)
        broken["identities"]["kafka-brokers-4"]["node"] = (
            broken["identities"]["kafka-brokers-3"]["node"]
        )
        self.assertFalse(control.healthy(broken))
        broken = copy.deepcopy(snapshot)
        broken["quorum"] += "\nLeaderId: 1"
        self.assertFalse(control.healthy(broken))
        broken = copy.deepcopy(snapshot)
        broken["quorum"] = (
            'LeaderId: 0\nCurrentVoters: {"a":{"id":0},"b":{"id":1},"c":{"id":2}}'
            '\nMaxFollowerLag: 0'
        )
        self.assertFalse(control.healthy(broken))

        broken = copy.deepcopy(snapshot)
        broken["partitions"] = dict(enumerate(broken["partitions"]))
        self.assertFalse(control.healthy(broken))
        broken = copy.deepcopy(snapshot)
        broken["log_dirs"]["brokers"] = dict(enumerate(broken["log_dirs"]["brokers"]))
        self.assertFalse(control.healthy(broken))

        for broker in snapshot["log_dirs"]["brokers"]:
            broker["logDirs"][0]["partitions"].append(
                {"partition": "orders-x-other-0", "offsetLag": 1, "isFuture": True}
            )
        self.assertTrue(control.healthy(snapshot))


class LiveWitnessTests(unittest.TestCase):
    def setUp(self):
        import tempfile
        from pathlib import Path

        self.directory = tempfile.TemporaryDirectory()
        self.root = Path(self.directory.name)
        self.plan = {"minimum_messages": 2, "run_id": "run"}
        self.phases = [
            {"phase": "baseline", "time": 1},
            {"phase": "complete", "time": 9},
        ]
        self.intent = {
            "stage": "intent",
            "time": 2,
            "seq": 0,
            "id": "run-order-0",
            "sha256": "ab" * 32,
            "created_ms": 2000,
            "bytes": 42,
        }
        self.ack = self.intent | {
            "stage": "ack",
            "time": 3,
            "seconds": 0.1,
            "partition": 0,
            "offset": 0,
        }
        self.message = self.intent | {
            "stage": "message",
            "time": 4,
            "seconds": 0.01,
            "partition": 0,
            "offset": 0,
        }

    def tearDown(self):
        self.directory.cleanup()

    def write(self, producer, reader):
        import gzip
        import json

        for name, rows in [("producer", producer), ("reader", reader)]:
            with gzip.open(self.root / (name + ".jsonl.gz"), "wt") as stream:
                for row in rows:
                    stream.write(json.dumps(row) + "\n")

    def run_report(self):
        import report

        return report.reconcile(self.root, self.plan, self.phases)

    def test_complete_body_and_position(self):
        self.write([self.intent, self.ack], [self.message])
        result = self.run_report()
        self.assertEqual(result["live_observed_acknowledged"], 1)
        self.assertEqual(result["acknowledged_loss"], 0)
        self.assertEqual(result["phases"]["baseline"]["write_ack"]["p99_ms"], 100)
        for change in [{"sha256": "ba" * 32}, {"offset": 1}, {"id": "foreign-order-0"}]:
            self.write([self.intent, self.ack], [self.message | change])
            with self.assertRaises(ValueError):
                self.run_report()

    def test_persisted_ack_with_unknown_offset(self):
        ack = self.ack | {
            "offset": None,
            "offset_known": False,
            "persistence_status": 2,
        }
        self.write([self.intent, ack], [self.message])
        result = self.run_report()
        self.assertEqual(result["acknowledged_without_native_offset"], 1)
        self.assertEqual(result["live_observed_acknowledged"], 1)
        self.write([self.intent, ack], [self.message, self.message | {"offset": 1}])
        with self.assertRaises(ValueError):
            self.run_report()
        self.write([self.intent, ack | {"persistence_status": 1}], [self.message])
        with self.assertRaises(ValueError):
            self.run_report()

    def test_missing_acknowledged_is_failure(self):
        self.write([self.intent, self.ack], [])
        with self.assertRaises(ValueError):
            self.run_report()

    def test_ambiguous_visibility_stays_nonacknowledged(self):
        self.write([self.intent, self.ack | {"stage": "ambiguous"}], [self.message])
        result = self.run_report()
        self.assertEqual(result["acknowledged"], 0)
        self.assertEqual(result["ambiguous"], 1)
        self.assertEqual(result["live_visible_nonack"], 1)

    def test_rejected_and_duplicate_logical_writes_fail(self):
        self.write([self.intent, self.ack | {"stage": "rejected"}], [self.message])
        with self.assertRaises(ValueError):
            self.run_report()
        self.write(
            [self.intent, self.ack], [self.message, self.message | {"offset": 1}]
        )
        with self.assertRaises(ValueError):
            self.run_report()
        self.write([self.intent, self.ack], [self.message, self.message])
        self.assertEqual(self.run_report()["duplicate_live_deliveries"], 1)

    def test_truncated_journal_fails(self):
        self.write([self.intent, self.ack], [self.message])
        path = self.root / "producer.jsonl.gz"
        path.write_bytes(path.read_bytes()[:-5])
        with self.assertRaisesRegex(ValueError, "incomplete or corrupt gzip journal"):
            self.run_report()


class ResourceTests(unittest.TestCase):
    def test_native_cpu_and_sampled_memory(self):
        import tempfile
        import gzip
        import json
        from pathlib import Path
        import resources

        with tempfile.TemporaryDirectory() as directory:
            path = Path(directory) / "stats.gz"

            def event(cpu, memory):
                return {
                    "time": cpu,
                    "node": "worker",
                    "stats": {
                        "stats": [
                            {
                                "attributes": {
                                    "id": "a",
                                    "metadata": {"name": "kafka"},
                                    "labels": {},
                                },
                                "cpu": {"usageCoreNanoSeconds": {"value": str(cpu)}},
                                "memory": {"rssBytes": {"value": str(memory)}},
                            }
                        ]
                    },
                }

            with gzip.open(path, "wt") as stream:
                stopped = {
                    "time": 30,
                    "node": "worker",
                    "stats": {
                        "stats": [
                            {
                                "attributes": {
                                    "id": "stopped",
                                    "metadata": {"name": "verify"},
                                }
                            }
                        ]
                    },
                }
                for row in [event(10, 20), event(20, 10), stopped]:
                    stream.write(json.dumps(row) + "\n")
            result = resources.summarize(path)
            self.assertEqual(result["containers"]["a"]["sampled_max_rssBytes"], 20)
            self.assertEqual(result["observed_total_cpu_core_seconds"], 10e-9)
            self.assertEqual(result["samples_without_cpu_by_container"], {"stopped": 1})
            with gzip.open(path, "at") as stream:
                stream.write(json.dumps(event(1, 20)) + "\n")
            with self.assertRaises(ValueError):
                resources.summarize(path)
            foreign = event(20, 20) | {"node": "another-worker"}
            with gzip.open(path, "wt") as stream:
                for row in [event(10, 20), foreign]:
                    stream.write(json.dumps(row) + "\n")
            with self.assertRaisesRegex(ValueError, "multiple kind nodes"):
                resources.summarize(path)
            malformed = event(10, 20)
            malformed["stats"]["stats"][0]["cpu"]["usageCoreNanoSeconds"]["value"] = "10junk"
            with gzip.open(path, "wt") as stream:
                stream.write(json.dumps(malformed) + "\n")
            with self.assertRaisesRegex(ValueError, "invalid native CRI counter"):
                resources.summarize(path)


class FailedStateTests(unittest.TestCase):
    def test_diagnostic_cannot_be_mistaken_for_a_strict_pass(self):
        run = "a" * 32
        offsets = {str(partition): 3 for partition in range(6)}
        proof = {
            "diagnostic_only": True,
            "strict_verification": False,
            "run_id": run,
            "topic": f"orders-{run}",
            "acknowledged": 1,
            "observed_acknowledged": 1,
            "start_offsets": dict.fromkeys(offsets, 0),
            "positions": offsets,
            "end_offsets": offsets,
            "partition_sha256": ["0" * 64] * 6,
            "poll_errors": 0,
            "acknowledged_loss": 0,
            "corruption": 0,
            "duplicate_acknowledged_records": 0,
            "duplicate_logical_records": 1,
            "unique_messages": 2,
            "observed_nonack": 1,
            "ambiguous_intents": 1,
            "physical_records": 3,
            "diagnostic_order_errors": 1,
        }
        state = control.diagnostic_state(proof, run)
        self.assertEqual(state["acknowledged"], 1)
        self.assertEqual(state["duplicate_logical_records"], 1)
        for change in [
            {"strict_verification": True},
            {"diagnostic_only": False},
            {"acknowledged_loss": 1},
            {"corruption": 1},
            {"duplicate_acknowledged_records": 1},
            {"poll_errors": 1},
            {"positions": offsets | {"0": 2}},
            {"positions": offsets | {"0": 3.0}},
            {"start_offsets": dict.fromkeys(offsets, 4)},
            {"partition_sha256": ["0" * 64] * 5 + ["torn"]},
            {"observed_acknowledged": 0},
            {"observed_acknowledged": True},
            {"duplicate_logical_records": -1},
            {"run_id": "b" * 32},
            {"topic": "foreign"},
        ]:
            with self.assertRaises(RuntimeError):
                control.diagnostic_state(proof | change, run)


if __name__ == "__main__":
    unittest.main()
