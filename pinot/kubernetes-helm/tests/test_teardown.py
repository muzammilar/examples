"""Crash-boundary coverage using an isolated filesystem and fake external tools."""

import hashlib
import importlib.util
import json
from pathlib import Path
import subprocess
import sys
import tempfile
import types
import unittest
from unittest.mock import patch


class Crash(RuntimeError):
    pass


class Teardown(unittest.TestCase):
    def setUp(self):
        self.temporary = tempfile.TemporaryDirectory()
        self.addCleanup(self.temporary.cleanup)
        self.results = Path(self.temporary.name)
        self.nodes = {
            "pinot-helm-control-plane": "cp-id",
            "pinot-helm-worker": "worker-id",
        }
        self.present = dict(self.nodes)
        self.volumes = {
            "cp-data": {"Name": "cp-data", "CreatedAt": "old"},
            "worker-data": {"Name": "worker-data", "CreatedAt": "old"},
        }
        self.namespace = "namespace-id"
        self.crash_namespace = self.crash_kind = False
        self.replace_namespace_at_delete = False
        self.calls = []
        self.verify_calls = 0
        self.results.joinpath("cluster-owner.json").write_text(json.dumps(self.nodes))
        self.results.joinpath("control-case").write_text("123")
        self.results.joinpath("kubeconfig").write_text("private")
        case = self.results / "cases/123"
        case.mkdir(parents=True)
        for name in ("fixture.json", "producer.jsonl", "case-status.json"):
            (case / name).write_text('{"passed":true}\n')
        digest = hashlib.sha256()
        for path in sorted(case.iterdir()):
            digest.update(str(path.relative_to(self.results)).encode())
            digest.update(path.read_bytes())
        self.proof = digest.hexdigest()
        pods = types.SimpleNamespace(
            CLUSTER="pinot-helm",
            KUBECONFIG=self.results / "kubeconfig",
            RESULTS=self.results,
            kube=self.kube,
            owner=self.owner,
            run=self.run_command,
        )
        source = Path(__file__).resolve().parents[1] / "scripts/teardown.py"
        spec = importlib.util.spec_from_file_location("isolated_teardown", source)
        self.module = importlib.util.module_from_spec(spec)
        with patch.dict(sys.modules, {"pods": pods}):
            spec.loader.exec_module(self.module)
        self.scenarios = patch.dict(
            sys.modules,
            {"scenarios": types.SimpleNamespace(verify_all=self.verify_all)},
        )
        self.scenarios.start()
        self.addCleanup(self.scenarios.stop)

    def owner(self):
        if self.present != self.nodes:
            raise RuntimeError("owner mismatch")

    def verify_all(self):
        self.verify_calls += 1
        return self.proof

    def result(self, value=""):
        if not isinstance(value, str):
            value = json.dumps(value)
        return subprocess.CompletedProcess([], 0, value, "")

    def kube(self, *args, **kwargs):
        self.calls.append(args)
        if args[:2] == ("get", "namespace"):
            return self.result(
                {"metadata": {"uid": self.namespace}} if self.namespace else ""
            )
        if args[:2] == ("delete", "--raw"):
            self.assertEqual(args[2], "/api/v1/namespaces/pinot-lab")
            options = json.loads(kwargs["input"])
            self.assertEqual(options["kind"], "DeleteOptions")
            self.assertEqual(options["preconditions"]["uid"], "namespace-id")
            if self.replace_namespace_at_delete:
                self.namespace = "foreign-namespace"
            if self.namespace != options["preconditions"]["uid"]:
                raise RuntimeError("API 409: namespace UID precondition failed")
            self.namespace = None
            if self.crash_namespace:
                self.crash_namespace = False
                raise Crash("namespace deleted before the caller returned")
            return self.result()
        if args[:2] == ("wait", "--for=delete"):
            if self.namespace is not None:
                raise RuntimeError("namespace still exists")
            return self.result()
        raise AssertionError(args)

    def run_command(self, args, **kwargs):
        self.calls.append(tuple(args))
        if args[:2] == ["docker", "inspect"]:
            name = args[2]
            volume = "cp-data" if name.endswith("control-plane") else "worker-data"
            return self.result(
                [
                    {
                        "Id": self.present[name],
                        "Mounts": [{"Type": "volume", "Name": volume}],
                    }
                ]
            )
        if args[:3] == ["docker", "volume", "inspect"]:
            return self.result([self.volumes[args[3]]])
        if args[:3] == ["docker", "volume", "ls"]:
            return self.result("\n".join(self.volumes))
        if args[:3] == ["docker", "volume", "rm"]:
            self.volumes.pop(args[3])
            return self.result()
        if args[:2] == ["docker", "ps"]:
            if "--filter" in args:
                return self.result()
            return self.result(
                "\n".join(
                    json.dumps(
                        {
                            "Names": name,
                            "ID": identity,
                            "Labels": "io.x-k8s.kind.cluster=pinot-helm",
                        }
                    )
                    for name, identity in self.present.items()
                )
            )
        if args[:3] == ["kind", "delete", "cluster"]:
            if self.crash_kind:
                self.crash_kind = False
                self.present.pop("pinot-helm-control-plane")
                raise Crash("one node deleted; its orphan volume remains")
            self.present.clear()
            # Keep orphan volumes to test exact receipt-based cleanup.
            return self.result()
        raise AssertionError(args)

    def test_down_resumes_after_namespace_was_deleted(self):
        self.crash_namespace = True
        with self.assertRaises(Crash):
            self.module.down()
        self.assertTrue((self.results / self.module.INTENT).exists())
        self.module.down()
        self.assertEqual(self.verify_calls, 1)
        self.assertTrue((self.results / "verified-down").exists())

    def test_source_changes_block_retry_after_namespace_removal(self):
        self.crash_namespace = True
        with self.assertRaises(Crash):
            self.module.down()
        (self.results / "cases/123/producer.jsonl").write_text("changed")
        with self.assertRaisesRegex(RuntimeError, "histories changed"):
            self.module.down()
        self.assertFalse((self.results / "verified-down").exists())

    def test_replaced_namespace_is_not_adopted(self):
        self.crash_namespace = True
        with self.assertRaises(Crash):
            self.module.down()
        self.namespace = "foreign-namespace"
        with self.assertRaisesRegex(RuntimeError, "Namespace was replaced"):
            self.module.down()
        self.assertEqual(self.namespace, "foreign-namespace")

    def test_down_uses_only_uid_bound_namespace_delete_not_helm(self):
        # No Helm environment or uninstall is needed: every rendered chart object
        # is namespaced and is removed by UID-bound namespace garbage collection.
        with patch.dict("os.environ", {}, clear=True):
            self.module.down()
        self.assertFalse(any(call[0] == "helm" for call in self.calls))
        self.assertEqual(sum(call[:2] == ("delete", "--raw") for call in self.calls), 1)
        self.assertTrue((self.results / "verified-down").exists())

    def test_namespace_replacement_after_last_read_is_fenced_by_api_uid(self):
        self.replace_namespace_at_delete = True
        with self.assertRaisesRegex(RuntimeError, "UID precondition failed"):
            self.module.down()
        self.assertEqual(self.namespace, "foreign-namespace")
        self.assertFalse((self.results / "verified-down").exists())

    def test_kind_deletion_resumes_after_partial_deletion(self):
        self.module.down()
        self.crash_kind = True
        with self.assertRaises(Crash):
            self.module.kind_down()
        self.assertEqual(len(self.present), 1)
        self.module.kind_down()
        self.assertFalse(self.present)
        self.assertFalse(self.volumes)
        self.assertFalse((self.results / "kubeconfig").exists())
        self.module.kind_down()

    def test_kind_deletion_resumes_after_all_nodes_disappeared(self):
        self.module.down()
        original = self.module.run

        def delete_then_crash(args, **kwargs):
            result = original(args, **kwargs)
            if args[:3] == ["kind", "delete", "cluster"]:
                raise Crash("all nodes deleted before the caller returned")
            return result

        with patch.object(self.module, "run", delete_then_crash), self.assertRaises(
            Crash
        ):
            self.module.kind_down()
        self.module.kind_down()
        self.assertFalse(self.volumes)

    def test_archive_resumes_after_cases_moved(self):
        self.module.down()
        original = self.module.archive_entry

        def move_then_crash(archive, name):
            original(archive, name)
            if name == "cases":
                raise Crash("source directory already archived")

        with patch.object(
            self.module, "archive_entry", move_then_crash
        ), self.assertRaises(Crash):
            self.module.kind_down()
        self.assertFalse((self.results / "cases").exists())
        self.module.kind_down()
        receipt = json.loads((self.results / self.module.INTENT).read_text())
        self.assertTrue(
            (Path(receipt["archive"]) / "cases/123/producer.jsonl").exists()
        )

    def test_replacement_or_unknown_node_blocks_cluster_deletion(self):
        self.module.down()
        for name, identity in [
            ("pinot-helm-worker", "replacement"),
            ("foreign-node", "foreign"),
        ]:
            self.present = dict(self.nodes) | {name: identity}
            with self.subTest(name=name), self.assertRaises(RuntimeError):
                self.module.kind_down()
        self.assertFalse(
            any(call[:3] == ("kind", "delete", "cluster") for call in self.calls)
        )

    def test_replaced_volume_is_not_removed(self):
        self.module.down()
        self.crash_kind = True
        with self.assertRaises(Crash):
            self.module.kind_down()
        self.volumes["cp-data"]["CreatedAt"] = "new"
        with self.assertRaisesRegex(RuntimeError, "volume was replaced"):
            self.module.kind_down()
        self.assertIn("cp-data", self.volumes)

    def test_foreign_container_holding_owned_volume_blocks_removal(self):
        self.module.down()
        original = self.module.run

        def held_volume(args, **kwargs):
            if args[:2] == ["docker", "ps"] and "--filter" in args:
                return self.result("foreign-holder")
            return original(args, **kwargs)

        with patch.object(self.module, "run", held_volume), self.assertRaisesRegex(
            RuntimeError, "Another container holds"
        ):
            self.module.kind_down()
        self.assertEqual(len(self.volumes), 2)

    def test_reserved_archive_collision_prevents_destruction(self):
        token = "d7dc7eaf-4310-4139-9012-c3d406f428cb"
        foreign = self.results / "retired" / token
        foreign.mkdir(parents=True)
        (foreign / "foreign-data").write_text("preserve")
        with patch.object(
            self.module.uuid, "uuid4", return_value=token
        ), self.assertRaises(FileExistsError):
            self.module.down()
        self.assertEqual(self.namespace, "namespace-id")
        self.assertEqual((foreign / "foreign-data").read_text(), "preserve")

    def test_completed_cleanup_can_start_a_new_lifecycle(self):
        self.module.down()
        self.module.kind_down()
        self.module.prepare_next_cluster()
        self.assertFalse((self.results / self.module.INTENT).exists())
        self.assertFalse((self.results / self.module.DELETE_INTENT).exists())

    def test_next_lifecycle_resumes_after_one_completed_phase_marker_was_removed(self):
        self.module.down()
        self.module.kind_down()
        (self.results / self.module.DELETE_INTENT).unlink()
        self.module.prepare_next_cluster()
        self.assertFalse((self.results / self.module.INTENT).exists())
