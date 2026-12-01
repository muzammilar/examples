"""Small projected report cohorts, independent of retained ignored evidence."""

import copy
import json
import os
from pathlib import Path
import tempfile
import unittest
from unittest.mock import patch

import resource_evidence
from test_topology import topology


def save(path, value):
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(json.dumps(value))


def fixture(root):
    results = root / "results"
    native = results / "native-1"
    native.mkdir(parents=True)
    snapshot = topology()
    pods = []
    for kind, prefix, field in (
        ("frontend", "fe", "frontends"),
        ("backend", "be", "backends"),
    ):
        for index in range(3):
            member = snapshot[field][index]
            member["Host"] = f"10.0.{0 if kind == 'frontend' else 1}.{index+1}"
            if kind == "frontend":
                member.update(ClusterId="123", Version="4.0.8")
            pod = next(
                p for p in snapshot["pods"] if p["name"] == f"orders-{prefix}-{index}"
            )
            pods.append(
                {
                    "metadata": {
                        "name": pod["name"],
                        "namespace": "doris-lab",
                        "labels": {"lab.example/role": kind},
                    },
                    "spec": {
                        "nodeName": pod["worker"],
                        "volumes": [
                            {"persistentVolumeClaim": {"claimName": p}}
                            for p in pod["claims"]
                        ],
                    },
                    "status": {"podIP": member["Host"]},
                }
            )
            (native / (pod["name"] + "-disk.txt")).write_text("123 /owned\n2 /owned\n")
            (native / (pod["name"] + "-cgroup.txt")).write_text(
                "cpu.stat\nusage_usec 1000000\nmemory.peak\n1234\nio.stat\n"
            )
            if kind == "backend":
                save(
                    native / (pod["name"] + "-effective-config.json"),
                    [["num_cores", "int", "1"], ["mem_limit", "str", "2G"]],
                )
    del snapshot["pods"]
    save(results / "native-topology-1.json", snapshot)
    save(native / "pods.json", {"items": pods})
    for name in ("versions.json",):
        save(native / name, {})
    for name in ("version.tsv", "data.tsv", "table.tsv"):
        (native / name).write_text("raw\n")
    for mode in ("backend", "operator"):
        save(
            results / f"{mode}-recovery-1/result.json",
            {
                "passed": True,
                "mode": mode,
                "input_reloaded": False,
                "database_pod_and_pvc_uids_unchanged": True,
            },
        )
    for revision in (1, 2):
        for replica in range(3):
            directory = results / f"verify-{revision}-{replica}"
            name = f"orders-verify-{revision}-{replica}"
            job = {
                "kind": "Job",
                "metadata": {"namespace": "doris-lab", "name": name, "uid": name},
                "status": {"succeeded": 1},
                "spec": {
                    "template": {
                        "spec": {
                            "containers": [
                                {
                                    "name": "orders-workload",
                                    "image": "examples/doris-operator-orders:4.0.8",
                                    "args": ["verify"],
                                    "env": [
                                        {"name": k, "value": v}
                                        for k, v in {
                                            "EXPECTED_REVISION": str(revision),
                                            "REPLICA_INDEX": str(replica),
                                            "DORIS_ADDRESS": "orders-fe-service:9030",
                                        }.items()
                                    ],
                                }
                            ]
                        }
                    }
                },
            }
            save(
                directory / "receipt.json",
                {
                    "mode": "verify",
                    "revision": revision,
                    "replica_index": replica,
                    "elapsed_s": 1.25,
                    "job": job,
                },
            )
            body = {
                "orders": 1000000,
                "amount_cents": 599500000 + 1000000000 * (revision - 1),
                "missing": 0,
                "wrong": 0,
                "expected_revision": revision,
                "fixed_replica_index": replica,
            }
            (directory / "job.log").write_text(json.dumps(body) + "\n")
    for name in (
        "results/docker-environment.json",
        "config/upstream.json",
        ".build/source-inventory.json",
    ):
        save(root / name, {})
    (results / "resources-test.jsonl").write_text("")


class Curation(unittest.TestCase):
    def setUp(self):
        self.root = Path(self.enterContext(tempfile.TemporaryDirectory())).resolve()
        fixture(self.root)
        self.oracle = resource_evidence.ResourceEvidence()

    def collect(self):
        return self.oracle.curate("2026-11-30T00:00:00Z", self.root)

    def edit(self, name, function):
        path = self.root / name
        value = json.loads(path.read_text())
        function(value)
        save(path, value)

    def test_complete_cohort_assembles_without_inventing_qualification(self):
        report = self.collect()
        self.assertEqual(len(report["full_body_verifications"]), 6)
        self.assertEqual(len(report["native_storage_directories"]), 6)
        self.assertEqual(report["tested_at_utc"], "2026-11-30T00:00:00Z")
        self.assertIsNone(report["compression_ratio"]["value"])

    def test_body_revision_replica_counts_and_wrong_rows_are_bound(self):
        path = self.root / "results/verify-1-0/job.log"
        original = path.read_text()
        for key, value in (
            ("expected_revision", 2),
            ("fixed_replica_index", 1),
            ("orders", True),
            ("orders", 999999),
            ("amount_cents", 0),
            ("missing", 1),
            ("wrong", 1),
        ):
            body = json.loads(original)
            body[key] = value
            path.write_text(json.dumps(body) + "\n")
            with self.subTest(key=key), self.assertRaises(RuntimeError):
                self.collect()
        path.write_text(original + original)
        with self.assertRaisesRegex(RuntimeError, "one body"):
            self.collect()

    def test_duplicate_job_identity_and_wrong_job_environment_are_rejected(self):
        source = json.loads((self.root / "results/verify-1-0/receipt.json").read_text())
        path = self.root / "results/verify-1-1/receipt.json"
        original = path.read_text()
        for field in ("name", "uid"):
            value = json.loads(original)
            value["job"]["metadata"][field] = source["job"]["metadata"][field]
            save(path, value)
            with self.assertRaisesRegex(RuntimeError, "Duplicate"):
                self.collect()
        value = json.loads(original)
        value["job"]["spec"]["template"]["spec"]["containers"][0]["env"][0][
            "value"
        ] = "2"
        save(path, value)
        with self.assertRaises(RuntimeError):
            self.collect()

    def test_stale_ring_and_mixed_cluster_ids_do_not_qualify(self):
        path = self.root / "results/native-topology-1.json"
        original = path.read_text()
        for field, key, value in (
            ("frontends", "Host", "foreign"),
            ("frontends", "ClusterId", "456"),
            ("replicas", "BackendId", "999"),
        ):
            topology = json.loads(original)
            topology[field][0][key] = value
            save(path, topology)
            with self.subTest(key=key), self.assertRaises(RuntimeError):
                self.collect()

    def test_recorded_statefulset_fqdn_shape_uses_owned_pod_aliases(self):
        pods_path = self.root / "results/native-1/pods.json"
        ring_path = self.root / "results/native-topology-1.json"
        pods = json.loads(pods_path.read_text())
        ring = json.loads(ring_path.read_text())
        for pod in pods["items"]:
            if pod["metadata"]["labels"]["lab.example/role"] == "backend":
                name = pod["metadata"]["name"]
                pod["spec"].update(hostname=name, subdomain="orders-be-internal")
                index = int(name[-1])
                ring["backends"][index]["Host"] = (
                    name + ".orders-be-internal.doris-lab.svc.cluster.local"
                )
        save(pods_path, pods)
        save(ring_path, ring)
        self.assertEqual(len(self.collect()["full_body_verifications"]), 6)

    def test_failed_newest_recovery_and_missing_replica_never_fall_back(self):
        save(self.root / "results/backend-recovery-2/result.json", {"passed": False})
        with self.assertRaisesRegex(
            RuntimeError, "backend recovery receipt did not pass"
        ):
            self.collect()
        (self.root / "results/backend-recovery-2/result.json").unlink()
        (self.root / "results/verify-2-2/receipt.json").unlink()
        with self.assertRaisesRegex(RuntimeError, "Incomplete"):
            self.collect()

    def test_duplicate_config_and_linked_input_refuse(self):
        path = self.root / "results/native-1/orders-be-0-effective-config.json"
        value = json.loads(path.read_text())
        save(path, value + value[:1])
        with self.assertRaisesRegex(RuntimeError, "Duplicate"):
            self.collect()
        save(path, value)
        path.unlink()
        path.symlink_to(self.root / "config/upstream.json")
        with self.assertRaises(RuntimeError):
            self.collect()

    def test_equal_latest_receipt_mtimes_are_ambiguous(self):
        first = self.root / "results/backend-recovery-1/result.json"
        second = self.root / "results/backend-recovery-2/result.json"
        save(second, {"passed": False})
        for path in (first, second):
            os.utime(path, ns=(1000000000, 1000000000))
        with self.assertRaisesRegex(RuntimeError, "Ambiguous latest"):
            self.collect()

    def test_raw_text_keeps_python_universal_newline_values(self):
        native = self.root / "results/native-1"
        for name in ("version.tsv", "data.tsv", "table.tsv", "orders-be-0-kernel.txt"):
            (native / name).write_bytes(b"one\r\ntwo\rthree\n")
        report = self.collect()
        for field in (
            "mysql_compatibility_version",
            "show_data_raw",
            "show_create_table_raw",
        ):
            self.assertEqual(report[field], "one\ntwo\nthree\n")
        self.assertEqual(
            report["kernel_limits"]["orders-be-0-kernel.txt"], "one\ntwo\nthree\n"
        )

    def test_change_during_subprocess_is_detected(self):
        original = resource_evidence.subprocess.run

        def change(*args, **kwargs):
            result = original(*args, **kwargs)
            path = self.root / "results/docker-environment.json"
            path.write_text('{"changed":true}')
            return result

        with patch.object(resource_evidence.subprocess, "run", side_effect=change):
            with self.assertRaisesRegex(RuntimeError, "changed during"):
                self.collect()


if __name__ == "__main__":
    unittest.main()
