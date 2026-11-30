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
            patch.object(capture.report, "require_reporter",
                         side_effect=RuntimeError("stale")),
            patch.object(capture.lab, "owner") as owner,
        ):
            with self.assertRaisesRegex(RuntimeError, "stale"):
                capture.main()
            owner.assert_not_called()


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
        proof = {key: 0 for key in control.DIAGNOSTIC_STATE_FIELDS}
        proof.update(
            {
                "diagnostic_only": True,
                "strict_verification": False,
                "acknowledged": 1,
                "observed_acknowledged": 1,
                "positions": {"0": 3},
                "end_offsets": {"0": 3},
                "poll_errors": 0,
            }
        )
        state = control.diagnostic_state(proof)
        self.assertEqual(state["acknowledged"], 1)
        for change in [
            {"strict_verification": True},
            {"diagnostic_only": False},
            {"acknowledged_loss": 1},
            {"corruption": 1},
            {"duplicate_acknowledged_records": 1},
            {"poll_errors": 1},
            {"positions": {"0": 2}},
            {"observed_acknowledged": 0},
        ]:
            with self.assertRaises(RuntimeError):
                control.diagnostic_state(proof | change)


if __name__ == "__main__":
    unittest.main()
