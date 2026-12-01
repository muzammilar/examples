import hashlib
import json
from pathlib import Path
import tempfile
import unittest
from unittest.mock import patch

import cluster as lab
import control
import report


class RetirementTests(unittest.TestCase):
    def setUp(self):
        temporary = tempfile.TemporaryDirectory()
        self.addCleanup(temporary.cleanup)
        self.state = Path(temporary.name).resolve()
        self.archive = self.state / "archives" / ("a" * 32)
        self.config = self.state / "kubeconfig"
        self.config.write_text("private test kubeconfig")
        self.owner = {"owner": "a" * 32, "nodes": {"worker": "1" * 64}}
        self.images = {
            "producer": {"id": "sha256:" + "b" * 64},
            "consumer": {"id": "sha256:" + "c" * 64},
        }
        (self.state / "witness").mkdir()
        (self.state / "production").mkdir()
        (self.state / "production/empty").mkdir()
        (self.state / "witness/journal").write_bytes(b"preserved witness\n")
        (self.state / "owner.json").write_text(json.dumps(self.owner))
        (self.state / "creation-intent.json").write_text("{}")
        (self.state / "down.json").write_text(
            json.dumps({"owner": self.owner["owner"]})
        )
        (self.state / "build-images.json").write_text(
            json.dumps({"images": self.images})
        )
        self.commands = []
        self.referenced = False
        for change in (
            patch.object(lab, "STATE", self.state),
            patch.object(lab, "CONFIG", self.config),
            patch.object(lab, "owner", return_value=self.owner),
            patch.object(lab, "call", side_effect=self.transport),
        ):
            change.start()
            self.addCleanup(change.stop)

    def transport(self, command, **_):
        self.commands.append(command)
        if command[:3] == ["docker", "image", "inspect"]:
            role = command[-1].removeprefix("kafka-strimzi-").removesuffix(":dev")
            return json.dumps(
                [
                    {
                        "Id": self.images[role]["id"],
                        "Config": {"Labels": {"lab.example.system": lab.CLUSTER}},
                    }
                ]
            )
        if self.referenced and command[:4] == ["docker", "ps", "-a", "--filter"]:
            return "2" * 64 + "\n"
        return ""

    def test_retirement_moves_only_owned_files_with_matching_manifest(self):
        (self.state / "build-producer-1.log").write_text("build")
        (self.state / "unrelated").write_text("keep")
        control.teardown("kind-down")
        self.assertTrue((self.archive / "production/empty").is_dir())
        self.assertTrue((self.archive / "build-producer-1.log").is_file())
        self.assertTrue((self.state / "unrelated").is_file())
        self.assertFalse(self.config.exists())
        manifest = json.loads((self.archive / "checksums.json").read_text())
        self.assertEqual(
            manifest,
            {
                str(path.relative_to(self.archive)): hashlib.sha256(
                    path.read_bytes()
                ).hexdigest()
                for path in self.archive.rglob("*")
                if path.is_file() and path.name != "checksums.json"
            },
        )
        removed = [
            args[-1] for args in self.commands if args[:3] == ["docker", "image", "rm"]
        ]
        self.assertEqual(
            removed, ["kafka-strimzi-consumer:dev", "kafka-strimzi-producer:dev"]
        )

    def test_referenced_workload_image_blocks_before_kind_deletion(self):
        self.referenced = True
        with self.assertRaisesRegex(RuntimeError, "remains in use"):
            control.teardown("kind-down")
        self.assertTrue(self.config.exists())
        self.assertFalse(self.archive.exists())
        self.assertFalse(any(args[0] == "kind" for args in self.commands))

    def test_replaced_archive_parent_cannot_redirect_retained_evidence(self):
        redirected = self.state / "redirected"
        redirected.mkdir()

        def changed(command, **kwargs):
            if command[:3] == ["kind", "delete", "cluster"]:
                self.archive.parent.symlink_to(redirected, target_is_directory=True)
            return self.transport(command, **kwargs)

        with patch.object(lab, "call", side_effect=changed):
            with self.assertRaisesRegex(RuntimeError, "destination became linked"):
                control.teardown("kind-down")
        self.assertTrue((self.state / "witness/journal").is_file())
        self.assertEqual(list(redirected.iterdir()), [])
        self.assertTrue(self.config.exists())

    def test_required_paths_and_nested_links_fail_before_runtime_calls(self):
        missing = self.state / "creation-intent.json"
        missing.unlink()
        with self.assertRaisesRegex(RuntimeError, "required archive receipt"):
            control.teardown("kind-down")
        missing.write_text("{}")
        (self.state / "production/witness").symlink_to(self.state / "witness/journal")
        with self.assertRaisesRegex(RuntimeError, "unsupported history entry"):
            control.teardown("kind-down")
        self.assertEqual(self.commands, [])

    def test_linked_private_kubeconfig_refuses_before_runtime_contact(self):
        sentinel = self.state / "foreign-config"
        sentinel.write_text("preserved")
        self.config.unlink()
        self.config.symlink_to(sentinel)
        with self.assertRaisesRegex(RuntimeError, "linked history evidence"):
            control.teardown("kind-down")
        lab.owner.assert_not_called()
        self.assertEqual(self.commands, [])
        self.assertEqual(sentinel.read_text(), "preserved")

    def test_incomplete_or_foreign_image_roster_is_not_a_removal_plan(self):
        for invalid in (
            {"producer": self.images["producer"]},
            self.images | {"foreign": self.images["producer"]},
            self.images | {"producer": {"id": "arbitrary"}},
        ):
            with self.subTest(invalid=invalid), self.assertRaises(ValueError):
                report.native_topology("jbod-retirement-images", images=invalid)
