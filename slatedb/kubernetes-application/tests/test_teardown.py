"""Interrupted destructive steps must resume from immutable owned receipts."""

import hashlib
import importlib.util
import json
from pathlib import Path
import sys
import tempfile
import types
import unittest
from unittest.mock import patch

SCRIPT = Path(__file__).resolve().parents[1] / "scripts/teardown.py"


class TeardownRecovery(unittest.TestCase):
    def setUp(self):
        self.temporary = tempfile.TemporaryDirectory()
        self.addCleanup(self.temporary.cleanup)
        self.results = Path(self.temporary.name)
        self.cluster = "slatedb-application"
        self.expected = {
            self.cluster + suffix: "id" + suffix
            for suffix in ("-control-plane", "-worker", "-worker2")
        }
        self.nodes = self.expected.copy()
        self.volumes = {
            "volume"
            + str(i): {
                "Name": "volume" + str(i),
                "Driver": "local",
                "Scope": "local",
                "CreatedAt": "2026-11-29T01:00:00Z",
                "Labels": {},
                "Options": None,
            }
            for i in range(3)
        }
        self.mounts = dict(zip(self.expected, self.volumes))
        self.namespace = "namespace-original"
        self.verify_calls = 0
        self.kind_calls = 0
        self.delete_calls = 0
        self.kind_fault = None
        self.namespace_fault = None
        (self.results / "cluster-owner.json").write_text(json.dumps(self.expected))
        (self.results / "control-case").write_text("run-1")
        (self.results / "kubeconfig").write_text("private fixture")
        case = self.results / "cases/run-1"
        case.mkdir(parents=True)
        (case / "fixture.json").write_text('{"run":"run-1"}\n')
        (case / "a.jsonl").write_text('{"outcome":"ack","items":[]}\n')
        (case / "case-status.json").write_text('{"passed":true}\n')
        fake = types.ModuleType("pods")
        values = {
            "CLUSTER": self.cluster,
            "CTX": "kind-" + self.cluster,
            "KUBECONFIG": self.results / "kubeconfig",
            "RESULTS": self.results,
            "kube": self.kube,
            "owner": self.owner,
            "run": self.command,
            "source_digest": self.digest,
            "verify_all": self.verify,
        }
        for key, value in values.items():
            setattr(fake, key, value)
        self.fake_pods = fake
        spec = importlib.util.spec_from_file_location(
            "slatedb_teardown_test_subject", SCRIPT
        )
        self.subject = importlib.util.module_from_spec(spec)
        with patch.dict(sys.modules, {"pods": fake}):
            spec.loader.exec_module(self.subject)

    def digest(self, cases=None):
        cases = self.results / "cases" if cases is None else cases
        result = hashlib.sha256()
        for path in sorted(cases.glob("*/*")):
            if path.name in ("fixture.json", "a.jsonl", "b.jsonl", "case-status.json"):
                result.update(str(Path("cases") / path.relative_to(cases)).encode())
                result.update(path.read_bytes())
        return result.hexdigest()

    def owner(self):
        if self.nodes != self.expected:
            raise RuntimeError("strict owner mismatch")

    def verify(self):
        self.verify_calls += 1
        if self.namespace is None:
            raise AssertionError("cannot verify a deleted backend")

    def kube(self, *args, **kwargs):
        if self.cluster + "-control-plane" not in self.nodes:
            raise AssertionError("cleanup retry contacted an absent Kubernetes API")
        if args[:2] == ("get", "namespace"):
            output = (
                json.dumps({"metadata": {"uid": self.namespace}})
                if self.namespace
                else ""
            )
            return types.SimpleNamespace(stdout=output)
        if args[:2] == ("delete", "--raw"):
            self.assertTrue((self.results / "teardown-intent.json").exists())
            self.assertEqual(
                json.loads(kwargs["input"])["preconditions"]["uid"], self.namespace
            )
            self.delete_calls += 1
            if self.namespace_fault == "before":
                self.namespace_fault = None
                raise RuntimeError("interrupted namespace request")
            self.namespace = None
            if self.namespace_fault == "after":
                self.namespace_fault = None
                raise RuntimeError("lost namespace deletion response")
            return types.SimpleNamespace(stdout="")
        if args[:2] == ("wait", "--for=delete"):
            self.assertIsNone(self.namespace)
            return types.SimpleNamespace(stdout="")
        raise AssertionError((args, kwargs))

    def command(self, args, **kwargs):
        if args[:2] == ["docker", "ps"]:
            criteria = args[args.index("--filter") + 1]
            if criteria.startswith("label="):
                output = "\n".join(self.nodes)
            else:
                name = criteria.removeprefix("name=^/").removesuffix("$")
                output = self.nodes.get(name, "")
        elif args[:2] == ["docker", "inspect"]:
            node = args[2]
            output = json.dumps(
                [
                    {
                        "Id": self.nodes[node],
                        "Mounts": [{"Type": "volume", "Name": self.mounts[node]}],
                    }
                ]
            )
        elif args[:3] == ["docker", "volume", "inspect"]:
            output = json.dumps([self.volumes[args[3]]])
        elif args[:3] == ["docker", "volume", "ls"]:
            output = "\n".join(self.volumes)
        elif args[:3] == ["docker", "volume", "rm"]:
            self.assertFalse(self.nodes)
            del self.volumes[args[3]]
            output = ""
        elif args[:3] == ["kind", "delete", "cluster"]:
            self.assertTrue((self.results / "destroy-intent.json").exists())
            intent = json.loads((self.results / "destroy-intent.json").read_text())
            self.assertEqual(
                json.loads(
                    (
                        self.results
                        / "retired"
                        / intent["archive"]
                        / "archive-owner.json"
                    ).read_text()
                ),
                intent,
            )
            self.kind_calls += 1
            if self.kind_fault == "partial":
                self.kind_fault = None
                del self.nodes[self.cluster + "-control-plane"]
                raise RuntimeError("interrupted node deletion")
            self.nodes.clear()
            if self.kind_fault == "all":
                self.kind_fault = None
                raise RuntimeError("lost kind deletion response")
            output = ""
        else:
            raise AssertionError((args, kwargs))
        return types.SimpleNamespace(stdout=output)

    def assert_complete(self):
        self.assertFalse(self.nodes)
        self.assertFalse(self.volumes)
        self.assertFalse((self.results / "kubeconfig").exists())
        self.assertFalse((self.results / "cases").exists())
        reports = list(self.results.glob("cleanup-*.json"))
        self.assertEqual(len(reports), 1)
        report = json.loads(reports[0].read_text())
        self.assertEqual(
            report["source_proof"],
            self.digest(self.results / "retired" / report["archive"] / "cases"),
        )
        self.subject.destroy()  # A completed retry performs no destructive call.

    def test_namespace_deletion_response_loss_does_not_require_deleted_backend(self):
        self.namespace_fault = "after"
        with self.assertRaisesRegex(RuntimeError, "lost namespace"):
            self.subject.down()
        self.assertFalse((self.results / "verified-down").exists())
        self.subject.down()
        self.assertEqual(self.verify_calls, 1)
        self.subject.destroy()
        self.assert_complete()

    def test_partially_deleted_cluster_resumes_without_control_plane(self):
        self.subject.down()
        self.kind_fault = "partial"
        with self.assertRaisesRegex(RuntimeError, "interrupted node"):
            self.subject.destroy()
        self.subject.destroy()
        self.assertEqual(self.kind_calls, 2)
        self.assert_complete()

    def test_fully_deleted_cluster_resumes_and_removes_only_receipted_orphan_volumes(
        self,
    ):
        self.subject.down()
        self.kind_fault = "all"
        with self.assertRaisesRegex(RuntimeError, "lost kind"):
            self.subject.destroy()
        self.volumes["unrelated"] = {"Name": "unrelated"}
        self.subject.destroy()
        self.assertEqual(self.kind_calls, 1)
        self.assertEqual(set(self.volumes), {"unrelated"})
        del self.volumes["unrelated"]
        self.assert_complete()

    def test_changed_witness_blocks_destruction(self):
        self.subject.down()
        (self.results / "cases/run-1/a.jsonl").write_text("changed source")
        with self.assertRaisesRegex(RuntimeError, "verified down"):
            self.subject.destroy()
        self.assertEqual(self.kind_calls, 0)

    def assert_unknown_node_refused(self, replacement):
        self.subject.down()
        self.kind_fault = "partial"
        with self.assertRaisesRegex(RuntimeError, "interrupted node"):
            self.subject.destroy()
        name = self.cluster + ("-worker" if replacement else "-unknown")
        original = self.nodes.get(name)
        self.nodes[name] = "unowned-id"
        with self.assertRaisesRegex(RuntimeError, "Unknown kind node|reused"):
            self.subject.destroy()
        if original is None:
            del self.nodes[name]
        else:
            self.nodes[name] = original
        self.subject.destroy()
        self.assert_complete()

    def test_unknown_node_is_never_adopted(self):
        self.assert_unknown_node_refused(False)

    def test_replaced_node_is_never_adopted(self):
        self.assert_unknown_node_refused(True)

    def test_reused_volume_name_blocks_orphan_removal(self):
        self.subject.down()
        self.kind_fault = "all"
        with self.assertRaisesRegex(RuntimeError, "lost kind"):
            self.subject.destroy()
        self.volumes["volume0"]["CreatedAt"] = "different creation"
        with self.assertRaisesRegex(RuntimeError, "volume name was reused"):
            self.subject.destroy()
        self.assertIn("volume0", self.volumes)

    def test_archival_interruption_resumes_after_cases_move(self):
        self.subject.down()
        rename = Path.rename
        interrupted = False

        def rename_then_interrupt(path, target):
            nonlocal interrupted
            result = rename(path, target)
            if path.name == "cases" and not interrupted:
                interrupted = True
                raise RuntimeError("interrupted archival")
            return result

        with patch.object(
            Path, "rename", rename_then_interrupt
        ), self.assertRaisesRegex(RuntimeError, "interrupted archival"):
            self.subject.destroy()
        self.subject.destroy()
        self.assert_complete()

    def test_existing_archive_directory_is_never_adopted(self):
        self.subject.down()
        archive = self.results / "retired/12345"
        archive.mkdir(parents=True)
        (archive / "foreign-data").write_text("preserve")
        with patch.object(
            self.subject.time, "time_ns", return_value=12345
        ), self.assertRaises(FileExistsError):
            self.subject.destroy()
        self.assertEqual(self.kind_calls, 0)
        self.assertEqual(self.nodes, self.expected)
        self.assertEqual((archive / "foreign-data").read_text(), "preserve")

    def test_replaced_archive_blocks_retry_before_further_destruction(self):
        self.subject.down()
        self.kind_fault = "partial"
        with self.assertRaisesRegex(RuntimeError, "interrupted node"):
            self.subject.destroy()
        intent = json.loads((self.results / "destroy-intent.json").read_text())
        archive = self.results / "retired" / intent["archive"]
        archive.rename(archive.with_name("preserved-original"))
        archive.mkdir()
        (archive / "foreign-data").write_text("preserve")
        calls = self.kind_calls
        with self.assertRaisesRegex(RuntimeError, "owned archive reservation"):
            self.subject.destroy()
        self.assertEqual(self.kind_calls, calls)
        self.assertEqual((archive / "foreign-data").read_text(), "preserve")

    def test_different_archive_marker_blocks_retry(self):
        self.subject.down()
        self.kind_fault = "partial"
        with self.assertRaisesRegex(RuntimeError, "interrupted node"):
            self.subject.destroy()
        intent = json.loads((self.results / "destroy-intent.json").read_text())
        marker = self.results / "retired" / intent["archive"] / "archive-owner.json"
        marker.write_text(json.dumps(intent | {"cluster": "foreign"}))
        with self.assertRaisesRegex(RuntimeError, "ownership differs"):
            self.subject.destroy()

    def test_reservation_without_published_intent_can_be_retried(self):
        self.subject.down()
        persist = self.subject.persist_json

        def fail_intent(path, value):
            if path.name == "destroy-intent.json":
                raise RuntimeError("interrupted before destroy intent publication")
            return persist(path, value)

        with patch.object(
            self.subject, "persist_json", fail_intent
        ), self.assertRaisesRegex(RuntimeError, "before destroy intent"):
            self.subject.destroy()
        self.assertEqual(self.kind_calls, 0)
        self.assertFalse((self.results / "destroy-intent.json").exists())
        self.subject.destroy()
        self.assert_complete()

    def test_replaced_namespace_blocks_retry(self):
        self.namespace_fault = "before"
        with self.assertRaisesRegex(RuntimeError, "interrupted namespace"):
            self.subject.down()
        self.namespace = "replacement-namespace"
        with self.assertRaisesRegex(RuntimeError, "Namespace was replaced"):
            self.subject.down()
        self.assertEqual(self.delete_calls, 1)

    def lifecycle_module(self):
        for name in (
            "ROOT",
            "NODE",
            "IMAGE",
            "WORKER",
            "SECOND",
            "apply",
            "workload",
            "load_image",
            "backend_image",
            "save",
        ):
            if not hasattr(self.fake_pods, name):
                setattr(self.fake_pods, name, None)
        path = SCRIPT.with_name("lab.py")
        spec = importlib.util.spec_from_file_location("slatedb_guarded_lifecycle", path)
        module = importlib.util.module_from_spec(spec)
        with patch.dict(sys.modules, {"pods": self.fake_pods}):
            spec.loader.exec_module(module)
        return module

    def test_pending_teardown_blocks_all_workload_entrypoints(self):
        lifecycle = self.lifecycle_module()
        for receipt in ("teardown-intent.json", "destroy-intent.json", "verified-down"):
            path = self.results / receipt
            path.write_text("pending receipt")
            for action in (
                "build",
                "kind-up",
                "up",
                "test",
                "benchmark",
                "failover",
                "backend-restart",
                "reconcile-pre-input",
            ):
                with self.subTest(receipt=receipt, action=action), patch.dict(
                    sys.modules, {"teardown": self.subject}
                ), patch.object(
                    sys, "argv", ["lab.py", action]
                ), self.assertRaisesRegex(
                    RuntimeError, "Finish pending"
                ):
                    lifecycle.main()
            for action in ("down", "kind-down", "status", "report"):
                self.subject.require_active_lifecycle(action)
            path.unlink()

    def test_completed_cleanup_allows_fresh_kind_up_dispatch(self):
        self.subject.down()
        self.subject.destroy()
        lifecycle = self.lifecycle_module()
        with patch.dict(sys.modules, {"teardown": self.subject}), patch.object(
            sys, "argv", ["lab.py", "kind-up"]
        ), patch.object(lifecycle, "kind_up") as create:
            lifecycle.main()
        create.assert_called_once_with()
