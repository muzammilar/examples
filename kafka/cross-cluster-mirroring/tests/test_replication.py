import copy
import gzip
import json
from pathlib import Path
import tempfile
import unittest
from unittest.mock import patch

import order_history

import replication_control as control
import replication_lab as lab
import replication_report as report
import replication_resources as resources


def healthy_fixture():
    ids = {}
    workers = [lab.CLUSTER + suffix for suffix in ("-worker", "-worker2", "-worker3")]
    for side in ("east", "west"):
        for role, members in [("controllers", range(3)), ("brokers", range(3, 6))]:
            for index, member in enumerate(members):
                pod = f"{side}-{side}-{role}-{member}"
                ids[pod + "/kafka"] = {
                    "pod": pod,
                    "node": workers[index],
                    "ready": True,
                }
    for member in range(2):
        pod = f"replication-mirrormaker2-{member}"
        ids[pod + "/connect"] = {"pod": pod, "node": workers[member], "ready": True}
    partitions = [
        {
            "topic": "orders-1",
            "partition": p,
            "leader": 3,
            "replicas": [3, 4, 5],
            "isr": [3, 4, 5],
        }
        for p in range(6)
    ]
    side = {
        "partitions": partitions,
        "quorum": 'LeaderId: 0\nCurrentVoters: [{"id":0},{"id":1},{"id":2}]\nMaxFollowerLag: 0\n',
        "logs": {
            "brokers": [
                {
                    "broker": b,
                    "logDirs": [
                        {
                            "error": None,
                            "logDir": "/var/lib/kafka/data/kafka-log0",
                            "partitions": [
                                {
                                    "partition": f"orders-1-{p}",
                                    "offsetLag": 0,
                                    "isFuture": False,
                                }
                                for p in range(6)
                            ],
                        }
                    ],
                }
                for b in range(3, 6)
            ]
        },
    }
    east = copy.deepcopy(side)
    west = copy.deepcopy(side)
    east["quorum"] = "ClusterId: east-id\n" + east["quorum"]
    west["quorum"] = "ClusterId: west-id\n" + west["quorum"]
    return {
        "identities": ids,
        "sides": {"east": east, "west": west},
        "connect": {
            "east->west.MirrorSourceConnector": {
                "status": {
                    "connector": {"state": "RUNNING"},
                    "tasks": [{"id": i, "state": "RUNNING"} for i in range(3)],
                }
            },
            "east->west.MirrorCheckpointConnector": {
                "status": {"connector": {"state": "RUNNING"}, "tasks": []}
            },
        },
    }


class NativeTests(unittest.TestCase):
    def test_unqualified_operation_is_rejected_before_setup(self):
        with self.assertRaises(ValueError):
            control.Experiment("unsupported-operation")

    def test_requires_replicas_log_repair_quorum_and_tasks(self):
        original = healthy_fixture()
        self.assertTrue(control.healthy(original, {"orders-1"}))
        mutations = [
            lambda s: s["sides"]["west"]["partitions"][0].update(isr=[3, 4]),
            lambda s: s["sides"]["west"]["logs"]["brokers"][0]["logDirs"][0][
                "partitions"
            ][0].update(offsetLag=1),
            lambda s: s["sides"]["west"].update(
                quorum='LeaderId: 0\nCurrentVoters: [{"id":0}]\nMaxFollowerLag: 0\n'
            ),
            lambda s: s["connect"]["east->west.MirrorSourceConnector"]["status"][
                "tasks"
            ][0].update(state="FAILED"),
            lambda s: s["identities"].pop("replication-mirrormaker2-1/connect"),
            lambda s: s["identities"]["west-west-brokers-4/kafka"].update(
                node=lab.CLUSTER + "-worker"
            ),
        ]
        for mutate in mutations:
            sample = copy.deepcopy(original)
            mutate(sample)
            self.assertFalse(control.healthy(sample, {"orders-1"}))

    def test_topology_requires_current_local_reporter(self):
        with patch.object(
            order_history, "source_hashes", return_value={"topology.cpp": "0" * 64}
        ):
            with self.assertRaisesRegex(RuntimeError, "stale"):
                control.healthy(healthy_fixture(), {"orders-1"})
        with tempfile.TemporaryDirectory() as directory:
            with patch.object(order_history, "EXAMPLE", Path(directory)):
                with self.assertRaisesRegex(RuntimeError, "check-order-history-report"):
                    control.embedded_json('{"brokers": []}')

    def test_reconcile_refuses_missing_reporter_before_owner_or_case_work(self):
        with patch.object(control.report, "require_reporter", side_effect=RuntimeError("missing")):
            with patch.object(lab, "owner") as owner:
                with self.assertRaisesRegex(RuntimeError, "missing"):
                    control.reconcile_history()
                owner.assert_not_called()

    def test_duplicate_native_topology_cannot_qualify(self):
        mutations = [
            lambda s: s["sides"]["west"]["partitions"].append(
                copy.deepcopy(s["sides"]["west"]["partitions"][0])
            ),
            lambda s: s["sides"]["west"]["logs"]["brokers"].append(
                copy.deepcopy(s["sides"]["west"]["logs"]["brokers"][0])
            ),
            lambda s: s["sides"]["west"]["partitions"][0].update(
                replicas=[3, 4, 5, 5]
            ),
            lambda s: s["sides"]["west"]["logs"]["brokers"][0]["logDirs"][0][
                "partitions"
            ].append({"partition": "orders-1-0", "offsetLag": 0}),
            lambda s: s["connect"]["east->west.MirrorSourceConnector"]["status"][
                "tasks"
            ][1].update(id=0),
            lambda s: s["sides"].pop("west"),
        ]
        for mutate in mutations:
            sample = healthy_fixture()
            mutate(sample)
            self.assertFalse(control.healthy(sample, {"orders-1"}))

    def test_contradictory_quorum_directory_and_worker_receipts_fail(self):
        for duplicate in ("LeaderId: -1\n", "LeaderId:\n"):
            sample = healthy_fixture()
            sample["sides"]["east"]["quorum"] += duplicate
            self.assertFalse(control.healthy(sample, {"orders-1"}))

        sample = healthy_fixture()
        directories = sample["sides"]["east"]["logs"]["brokers"][0]["logDirs"]
        other = copy.deepcopy(directories[0])
        other["partitions"] = directories[0]["partitions"][3:]
        directories[0]["partitions"] = directories[0]["partitions"][:3]
        directories.append(other)
        self.assertFalse(control.healthy(sample, {"orders-1"}))

        sample = healthy_fixture()
        sample["identities"]["replication-mirrormaker2-1/connect"]["pod"] = (
            "replication-mirrormaker2-0"
        )
        self.assertFalse(control.healthy(sample, {"orders-1"}))

    def test_native_cli_parsers_preserve_values_and_reject_duplicate_rows(self):
        row = "Topic: orders-1 Partition: 0 Leader: 3 Replicas: 3,4,5 Isr: 3,4,5"
        self.assertEqual(
            control.partitions(row),
            [{"topic": "orders-1", "partition": 0, "leader": 3,
              "replicas": [3, 4, 5], "isr": [3, 4, 5]}],
        )
        for invalid in (row + "\n" + row, row + " Leader: 4",
                        row.replace("Leader: 3", "Leader: +-1")):
            with self.assertRaises(ValueError):
                control.partitions(invalid)
        empty_isr = row.replace("Isr: 3,4,5", "Isr:  Elr: N/A LastKnownElr: N/A")
        self.assertEqual(control.partitions(empty_isr)[0]["isr"], [])
        self.assertEqual(
            control.embedded_json('warning\n{"brokers": []}\n'), {"brokers": []}
        )
        with self.assertRaises(ValueError):
            control.embedded_json("warning only")

    def test_rejects_missing_native_partition_metadata(self):
        with self.assertRaises(ValueError):
            control.partitions("nothing to inspect")

    def test_data_volume_must_be_writable_and_owned_by_exact_pod_uid(self):
        original = {
            "info": {
                "runtimeSpec": {
                    "mounts": [
                        {
                            "destination": "/var/lib/kafka/data",
                            "source": "/var/lib/kubelet/pods/owned/volumes/kubernetes.io~empty-dir/data",
                            "type": "bind",
                            "options": ["rw"],
                        }
                    ]
                }
            }
        }
        self.assertTrue(control.data_volume(original, "owned").endswith("/data"))
        with self.assertRaises(RuntimeError):
            control.data_volume(original, "other")
        changed = copy.deepcopy(original)
        changed["info"]["runtimeSpec"]["mounts"][0]["options"] = ["ro"]
        with self.assertRaises(RuntimeError):
            control.data_volume(changed, "owned")


class ReportTests(unittest.TestCase):
    def test_mirrored_offsets_differ_but_partition_and_uniqueness_must_hold(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            intent = {
                "stage": "intent",
                "seq": 0,
                "id": "run-order-0",
                "sha256": "ab" * 32,
                "time": 1,
            }
            ack = intent | {
                "stage": "ack",
                "time": 2,
                "seconds": 0.01,
                "partition": 0,
                "offset": 5,
            }
            observed = intent | {
                "stage": "message",
                "time": 3,
                "seconds": 0.01,
                "created_ms": 1000,
                "partition": 0,
                "offset": 50,
            }
            with gzip.open(root / "producer.jsonl.gz", "wt") as stream:
                stream.write(json.dumps(intent) + "\n" + json.dumps(ack) + "\n")

            def write(*records):
                with gzip.open(root / "reader.jsonl.gz", "wt") as stream:
                    for record in records:
                        stream.write(json.dumps(record) + "\n")

            phases = [
                {"phase": "baseline", "time": 0},
                {"phase": "complete", "time": 4},
            ]
            plan = {"run_id": "run", "minimum_messages": 100, "mirrored": True}
            write(observed)
            self.assertEqual(
                report.reconcile(root, plan, phases)["acknowledged_loss"], 0
            )
            for records in [
                (observed, observed | {"offset": 51}),
                (observed | {"partition": 1},),
                (observed | {"sha256": "00" * 32},),
            ]:
                write(*records)
                with self.assertRaises(ValueError):
                    report.reconcile(root, plan, phases)
            write(observed)
            with self.assertRaises(ValueError):
                report.reconcile(root, plan | {"mirrored": False}, phases)


class CleanupTests(unittest.TestCase):
    def test_image_recording_rejects_foreign_labels(self):
        from unittest.mock import patch

        with tempfile.TemporaryDirectory() as temporary:
            state = Path(temporary)
            response = json.dumps([{"Id": "image-a", "Config": {"Labels": {}}}])
            with (
                patch.object(lab, "STATE", state),
                patch.object(lab, "call", return_value=response),
            ):
                with self.assertRaises(RuntimeError):
                    lab.record_images(lab.PRODUCER)
            self.assertFalse((state / "image-ownership.json").exists())

    def test_changed_image_blocks_cleanup_before_deletion(self):
        with tempfile.TemporaryDirectory() as temporary:
            state = Path(temporary).resolve()
            data = state / "production"
            data.mkdir()
            receipt = {"owner": "a" * 32}
            config = state / "kubeconfig"
            config.write_text("private configuration")
            (state / "replication-owner.json").write_text(json.dumps(receipt))
            (state / "image-ownership.json").write_text(
                json.dumps({lab.PRODUCER: "expected"})
            )
            response = json.dumps(
                [
                    {
                        "Id": "changed",
                        "Config": {"Labels": {"lab.example.system": lab.CLUSTER}},
                    }
                ]
            )
            with (
                patch.object(lab, "STATE", state),
                patch.object(lab, "DATA", data),
                patch.object(lab, "CONFIG", config),
                patch.object(lab, "owner", return_value=receipt),
                patch.object(lab, "kube", return_value={"items": []}),
                patch.object(lab, "call", return_value=response) as command,
            ):
                with self.assertRaisesRegex(RuntimeError, "changed/unowned image"):
                    lab.kind_down()
            self.assertTrue(config.exists())
            self.assertEqual(command.call_count, 1)
            self.assertEqual(
                command.call_args.args[0][:3], ["docker", "image", "inspect"]
            )

    def test_cleanup_preserves_witness_and_removes_only_recorded_images(self):
        with tempfile.TemporaryDirectory() as temporary:
            state = Path(temporary).resolve()
            data = state / "production"
            data.mkdir()
            (data / "journal").write_text("preserved")
            (data / "empty-directory").mkdir()
            receipt = {"owner": "a" * 32}
            config = state / "kubeconfig"
            config.write_text("private configuration")
            (state / "replication-owner.json").write_text(json.dumps(receipt))
            (state / "image-ownership.json").write_text(
                json.dumps({lab.PRODUCER: "expected"})
            )

            def respond(arguments, **kwargs):
                if arguments[:3] == ["docker", "image", "inspect"]:
                    return json.dumps(
                        [
                            {
                                "Id": "expected",
                                "Config": {
                                    "Labels": {"lab.example.system": lab.CLUSTER}
                                },
                            }
                        ]
                    )
                return ""

            with (
                patch.object(lab, "STATE", state),
                patch.object(lab, "DATA", data),
                patch.object(lab, "CONFIG", config),
                patch.object(lab, "owner", return_value=receipt),
                patch.object(lab, "kube", return_value={"items": []}),
                patch.object(lab, "call", side_effect=respond) as command,
            ):
                lab.kind_down()
            archive = data / "archives" / receipt["owner"]
            self.assertEqual((archive / "journal").read_text(), "preserved")
            self.assertTrue((archive / "empty-directory").is_dir())
            self.assertEqual(
                json.loads((archive / "manifest.json").read_text()),
                {"owner": receipt, "sha256": {
                    "journal": control.witness_digest(archive / "journal")
                }},
            )
            self.assertFalse(config.exists())
            calls = [entry.args[0] for entry in command.call_args_list]
            self.assertEqual(
                [entry for entry in calls if entry[:3] == ["docker", "image", "rm"]],
                [["docker", "image", "rm", lab.PRODUCER]],
            )

    def test_cleanup_refuses_nested_symlink_before_runtime_mutations(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary).resolve()
            data = root / "production"
            evidence = data / "case" / "nested"
            evidence.mkdir(parents=True)
            witness = root / "outside"
            witness.write_text("preserved")
            (evidence / "journal").symlink_to(witness)
            config = root / "kubeconfig"
            config.write_text("private configuration")
            with (
                patch.object(lab, "DATA", data),
                patch.object(lab, "CONFIG", config),
                patch.object(lab, "owner", return_value={"owner": "a" * 32}),
                patch.object(lab, "kube", return_value={"items": []}),
                patch.object(lab, "call") as command,
            ):
                with self.assertRaisesRegex(RuntimeError, "unsupported history entry"):
                    lab.kind_down()
            command.assert_not_called()
            self.assertFalse((data / "archives").exists())
            self.assertEqual(witness.read_text(), "preserved")

    def test_linked_private_kubeconfig_refuses_before_runtime_contact(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary).resolve()
            sentinel = root / "foreign-kubeconfig"
            sentinel.write_text("preserved")
            config = root / "kubeconfig"
            config.symlink_to(sentinel)
            with (
                patch.object(lab, "CONFIG", config),
                patch.object(lab, "owner") as owned,
                patch.object(lab, "call") as command,
            ):
                with self.assertRaisesRegex(RuntimeError, "linked history evidence"):
                    lab.kind_down()
            owned.assert_not_called()
            command.assert_not_called()
            self.assertEqual(sentinel.read_text(), "preserved")

    def test_changed_archive_does_not_publish_manifest(self):
        with tempfile.TemporaryDirectory() as temporary:
            data = Path(temporary).resolve()
            evidence = data / "journal"
            evidence.write_text("original")
            receipt = {"owner": "b" * 32}
            _, pin = lab.require_reporter()
            plan = lab.archive_plan(data, owner=receipt["owner"], expected_sha=pin)
            evidence.write_text("changed")
            with patch.object(lab, "DATA", data):
                with self.assertRaisesRegex(RuntimeError, "changed during archival"):
                    lab.archive_data(receipt, plan, expected_sha=pin)
            archive = data / "archives" / receipt["owner"]
            self.assertEqual((archive / "journal").read_text(), "changed")
            self.assertFalse((archive / "manifest.json").exists())

    def test_archive_refuses_destination_redirected_after_preflight(self):
        with tempfile.TemporaryDirectory() as temporary:
            data = Path(temporary).resolve()
            witness = data / "journal"
            witness.write_text("preserved")
            receipt = {"owner": "b" * 32}
            _, pin = lab.require_reporter()
            plan = lab.archive_plan(data, owner=receipt["owner"], expected_sha=pin)
            outside = data / "redirected"
            outside.mkdir()
            (data / "archives").symlink_to(outside, target_is_directory=True)
            with patch.object(lab, "DATA", data):
                with self.assertRaisesRegex(RuntimeError, "destination became linked"):
                    lab.archive_data(receipt, plan, expected_sha=pin)
            self.assertEqual(witness.read_text(), "preserved")
            self.assertEqual(list(outside.iterdir()), [])


class MountOwnershipTests(unittest.TestCase):
    def test_desktop_translation_keeps_exact_bind_ownership(self):
        from unittest.mock import patch

        with tempfile.TemporaryDirectory() as temporary:
            state = Path(temporary)
            data = state / "production"
            (state / "replication-owner.json").write_text(
                json.dumps(
                    {
                        "owner": "test",
                        "nodes": {lab.CLUSTER + "-control-plane": "node-id"},
                    }
                )
            )
            mount = {
                "Type": "bind",
                "Source": "/host_mnt" + str(data.resolve()),
                "Destination": "/var/lab/mirroring",
                "RW": True,
            }
            node = {"Id": "node-id", "Mounts": [mount]}
            with (
                patch.object(lab, "STATE", state),
                patch.object(lab, "DATA", data),
                patch.object(lab, "node", return_value=node),
                patch.object(lab.sys, "platform", "darwin"),
            ):
                self.assertEqual(lab.owner()["owner"], "test")
                for field, wrong in [
                    ("Source", str(data.resolve()) + "-other"),
                    ("Type", "volume"),
                    ("RW", False),
                ]:
                    old = mount[field]
                    mount[field] = wrong
                    with self.assertRaises(RuntimeError):
                        lab.owner()
                    mount[field] = old
                with patch.object(lab.sys, "platform", "linux"):
                    with self.assertRaises(RuntimeError):
                        lab.owner()


class CutoverLockTests(unittest.TestCase):
    def test_active_cutover_rejects_second_test_and_teardown(self):
        import fcntl
        from unittest.mock import patch

        with tempfile.TemporaryDirectory() as temporary:
            state = Path(temporary)
            with (state / "cutover.lock").open("a") as held:
                fcntl.flock(held, fcntl.LOCK_EX | fcntl.LOCK_NB)
                for action in ("cutover", "down"):
                    with (
                        patch.object(lab, "STATE", state),
                        patch.object(control.sys, "argv", ["control", action]),
                        patch.object(control.subprocess, "run") as execute,
                        patch.object(control, "teardown") as teardown,
                    ):
                        with self.assertRaises(BlockingIOError):
                            control.main()
                        execute.assert_not_called()
                        teardown.assert_not_called()


class ResourceTests(unittest.TestCase):
    def test_missing_cpu_is_unknown_and_counters_cover_all_threads(self):
        with tempfile.TemporaryDirectory() as temporary:
            path = Path(temporary) / "resources.jsonl.gz"

            def event(timestamp, counters):
                return {
                    "time": timestamp,
                    "node": "owned-worker",
                    "stats": {"stats": counters},
                }

            def counter(identity, cpu):
                return {
                    "attributes": {
                        "id": identity,
                        "metadata": {"name": "kafka"},
                        "labels": {},
                    },
                    "cpu": {"usageCoreNanoSeconds": {"value": cpu}},
                    "memory": {
                        "rssBytes": {"value": 1024},
                        "usageBytes": {"value": 2048},
                    },
                }

            missing = {
                "attributes": {"id": "stopped", "metadata": {"name": "kafka"}},
                "writableLayer": {},
            }
            with gzip.open(path, "wt") as stream:
                for row in (
                    event(1, [counter("existing", 1_000_000_000)]),
                    event(
                        6,
                        [
                            counter("existing", 3_000_000_000),
                            counter("new", 500_000_000),
                            missing,
                        ],
                    ),
                ):
                    stream.write(json.dumps(row) + "\n")
            summary = resources.summarize(path)
            self.assertEqual(summary["observed_total_cpu_core_seconds"], 2.5)
            self.assertEqual(
                summary["samples_without_cpu_by_container"], {"stopped": 1}
            )
            self.assertEqual(
                summary["containers"]["existing"]["sampled_max_rssBytes"], 1024
            )


class EmptyHistoryTests(unittest.TestCase):
    def test_requires_six_unique_canonical_zero_offsets_for_topic(self):
        topic = "orders-123"
        rows = [f"{topic}:{partition}:0" for partition in range(6)]
        accepted = ["\n".join(rows), "\r\n".join(reversed(rows)) + "\r\n"]
        rejected = [
            rows[:-1],
            rows[:-1] + rows[:1],
            rows[:-1] + [f"{topic}:6:0"],
            rows[:-1] + [f"{topic}:5:1"],
            rows[:-1] + [f"{topic}:5:0:0"],
            rows[:-1] + [f"{topic}:5:0\x00"],
            rows[:-1] + [f"{topic}:5"],
            rows[:-1] + ["orders-321:5:0"],
            rows + [""],
        ]
        for stdout in accepted:
            with self.subTest(stdout=stdout):
                self.assertIs(
                    order_history.native_topology(
                        "mirror-zero-offsets", text=stdout, topic=topic
                    ),
                    True,
                )
        for lines in rejected:
            stdout = "\n".join(lines) + "\n"
            with self.subTest(stdout=stdout):
                self.assertIs(
                    order_history.native_topology(
                        "mirror-zero-offsets", text=stdout, topic=topic
                    ),
                    False,
                )

    def test_rechecks_all_boundaries_and_never_seals_a_failed_probe(self):
        case = "b" * 32
        topic = "orders-123"
        zero = "".join(f"{topic}:{partition}:0\n" for partition in range(6))
        with tempfile.TemporaryDirectory() as temporary:
            data = Path(temporary).resolve()
            root = data / "cases" / case
            root.mkdir(parents=True)
            receipt = root / "no-workload-started.json"
            (root / "experiment.json").write_text(
                json.dumps({"id": case, "topic": topic})
            )
            failure = root / "failure.json"
            failure.write_text('{"passed":false}')
            with (
                patch.object(lab, "DATA", data),
                patch.object(lab, "owner"),
                patch.object(lab, "kube", return_value={"items": []}) as jobs,
                patch.object(
                    control, "cli", side_effect=[zero, zero, zero, "short"]
                ) as cli,
            ):
                with self.assertRaisesRegex(RuntimeError, "not provably empty on west"):
                    control.empty_history(case, record=True)
                self.assertFalse(receipt.exists())
                cli.side_effect = None
                cli.return_value = zero
                saved = control.empty_history(case, record=True)
                self.assertEqual(json.loads(receipt.read_text()), saved)
                expected = [
                    ("east", "earliest"), ("east", "latest"),
                    ("west", "earliest"), ("west", "latest"),
                ]
                self.assertEqual(
                    [(call.args[0], call.args[-1]) for call in cli.call_args_list],
                    expected * 2,
                )
                self.assertFalse(json.loads(failure.read_text())["passed"])
                jobs.return_value = {"items": [{"metadata": {"name": "a-reader"}}]}
                with self.assertRaisesRegex(RuntimeError, "workload Jobs exist"):
                    control.empty_history(case)
                jobs.return_value = {"items": []}
                east = root / "east"
                east.mkdir()
                (east / "start-producer").symlink_to(root / "missing")
                with self.assertRaisesRegex(RuntimeError, "workload state exists"):
                    control.empty_history(case)
                self.assertEqual(cli.call_count, 8)


class RecoveryReceiptTests(unittest.TestCase):
    def test_requires_matching_owner_strict_proofs_and_unchanged_witness(self):
        import hashlib

        original_witness = gzip.compress(b"immutable-witness", mtime=0)
        with tempfile.TemporaryDirectory() as temporary:
            state = Path(temporary).resolve()
            data = state / "production"
            case = "a" * 32
            root = data / "cases" / case
            (root / "east").mkdir(parents=True)
            witness = root / "east" / "producer.jsonl.gz"
            witness.write_bytes(original_witness)
            (root / "failure.json").write_text('{"passed":false}')
            (state / "replication-owner.json").write_text('{"owner":"owned-cluster"}')
            proofs = {
                side: {
                    "result": {
                        "strict_verification": True,
                        "acknowledged_loss": 0,
                        "corruption": 0,
                        "observed_acknowledged": 1,
                        "acknowledged": 1,
                        "run_id": case,
                        "mirrored_offset_policy": side == "west",
                    }
                }
                for side in ("east", "west")
            }
            recovery = data / "recoveries" / "readback"
            recovery.mkdir(parents=True)
            result = {"owner": "owned-cluster", "proofs": {case: proofs}}
            receipt = {
                "original_status": "failed",
                "recovery": "recoveries/readback",
                "proofs": proofs,
                "producer_witness_sha256": hashlib.sha256(
                    witness.read_bytes()
                ).hexdigest(),
            }
            result_path = recovery / "result.json"
            receipt_path = root / "post-crash-reconciliation.json"

            def save_proofs(current):
                receipt_path.write_text(json.dumps(receipt | {"proofs": current}))
                result_path.write_text(json.dumps(result | {"proofs": {case: current}}))

            save_proofs(proofs)
            with patch.object(lab, "DATA", data), patch.object(lab, "STATE", state):
                self.assertTrue(control.recovered_failure(root))
                witness.write_bytes(b"changed")
                with self.assertRaisesRegex(
                    RuntimeError, "recovered producer witness changed"
                ):
                    control.recovered_failure(root)
                witness.unlink()
                with self.assertRaises(FileNotFoundError):
                    control.recovered_failure(root)
                moved = witness.with_name("outside-witness")
                moved.write_bytes(original_witness)
                witness.symlink_to(moved)
                with self.assertRaisesRegex(
                    RuntimeError, "linked history evidence refused"
                ):
                    control.recovered_failure(root)
                witness.unlink()
                moved.rename(witness)
                result["owner"] = "different-cluster"
                result_path.write_text(json.dumps(result))
                with self.assertRaisesRegex(
                    RuntimeError, "does not match its sealed proof"
                ):
                    control.recovered_failure(root)
                result["owner"] = "owned-cluster"
                result_path.write_text(json.dumps(result))
                for field, value in (
                    ("strict_verification", 1),
                    ("mirrored_offset_policy", 1),
                    ("acknowledged_loss", False),
                    ("corruption", 0.0),
                    ("run_id", "c" * 32),
                ):
                    with self.subTest(field=field):
                        altered = copy.deepcopy(proofs)
                        altered["west"]["result"][field] = value
                        save_proofs(altered)
                        with self.assertRaisesRegex(
                            RuntimeError, "strict preserved-data baseline"
                        ):
                            control.recovered_failure(root)
                altered = copy.deepcopy(proofs)
                altered["west"]["result"].update(
                    acknowledged=2, observed_acknowledged=2
                )
                save_proofs(altered)
                with self.assertRaisesRegex(
                    RuntimeError, "strict preserved-data baseline"
                ):
                    control.recovered_failure(root)
                receipt_path.write_text(
                    json.dumps(receipt | {"recovery": "recoveries/../readback"})
                )
                with self.assertRaisesRegex(
                    RuntimeError, "outside owned recovery evidence"
                ):
                    control.recovered_failure(root)


if __name__ == "__main__":
    unittest.main()
