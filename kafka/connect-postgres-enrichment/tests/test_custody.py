"""Offline resource-custody policy; all daemon transport is projected."""

import copy
import json
from pathlib import Path
import sys
import tempfile
import unittest
from unittest.mock import patch

import enrichment_lab as lab
import enrichment_lifecycle as lifecycle
import retained_history as native


class Custody(unittest.TestCase):
    def row(self, role="processor", project=None, root=None):
        return {
            "Id": "container",
            "Image": "image",
            "Config": {
                "Labels": {
                    "com.docker.compose.project": project or lab.PROJECT,
                    "com.docker.compose.project.working_dir": str(root or lab.ROOT),
                    "com.docker.compose.service": role,
                }
            },
            "Mounts": [{"Type": "volume", "Name": "owned"}],
            "State": {"Running": False},
        }

    def snapshot(self, rows=()):
        return {"containers": list(rows), "volumes": [], "networks": []}

    def test_ownership_and_readonly_projection(self):
        row = self.row()
        row["Config"]["Env"] = ["SECRET=must-not-cross-interface"]
        with patch.object(native, "custody", return_value=[0]) as call:
            self.assertEqual(lifecycle.owned(self.snapshot([row])), [row])
        self.assertNotIn("SECRET", json.dumps(call.call_args.kwargs))
        for root in ("/another-checkout", ""):
            changed = self.row()
            changed["Config"]["Labels"]["com.docker.compose.project.working_dir"] = root
            with self.assertRaisesRegex(RuntimeError, "another checkout"):
                lifecycle.owned(self.snapshot([changed]))

    def test_projection_keeps_private_metadata_opaque(self):
        row = self.row()
        row["Config"]["Labels"]["private.token"] = "secret-label"
        row["State"]["Health"] = {"Log": "secret-health"}
        snapshot = self.snapshot([row])
        snapshot["volumes"] = [
            {"Name": "foreign", "Options": {"password": "secret-volume"}}
        ]
        snapshot["networks"] = [{"Labels": {"private.token": "secret-network"}}]
        projected = lifecycle.custody_snapshot(snapshot)
        self.assertNotIn("secret", json.dumps(projected))
        changed = copy.deepcopy(snapshot)
        changed["containers"][0]["State"]["Health"]["Log"] = "changed"
        self.assertNotEqual(
            projected["containers"][0]["state_sha256"],
            lifecycle.custody_snapshot(changed)["containers"][0]["state_sha256"],
        )

    def test_partial_removal_and_foreign_reference(self):
        snapshot = self.snapshot()
        snapshot["volumes"] = [{"Name": "owned"}, {"Name": "foreign"}]
        self.assertEqual(
            native.custody(
                "unreferenced", snapshot=snapshot, names=["owned", "absent"]
            ),
            ["owned"],
        )
        for running in (True, False):
            row = self.row(project="foreign")
            row["State"]["Running"] = running
            with self.assertRaisesRegex(RuntimeError, "still references"):
                native.custody(
                    "unreferenced", snapshot=self.snapshot([row]), names=["owned"]
                )

    def test_remember_refuses_initial_volume_before_publication(self):
        with tempfile.TemporaryDirectory() as directory, patch.object(
            lab, "STATE", Path(directory)
        ), patch.object(
            lifecycle, "inventory", return_value=self.snapshot([self.row()])
        ), patch.object(
            lab,
            "owner",
            return_value={"owner": "receipt", "initial_volumes": ["owned"]},
        ), patch.object(
            lab, "save"
        ) as save:
            with self.assertRaisesRegex(RuntimeError, "pre-existing"):
                lifecycle.remember_resources()
            save.assert_not_called()
        result = native.custody(
            "remember",
            snapshot=self.snapshot([self.row()]),
            previous=["previous"],
            initial=[],
            owner="receipt",
        )
        self.assertEqual(
            result,
            {
                "owner": "receipt",
                "containers": ["container"],
                "volumes": ["owned", "previous"],
            },
        )

    def test_absence_includes_recorded_and_named_and_labelled_resources(self):
        self.assertTrue(native.custody("absent", snapshot=self.snapshot(), names=[]))
        snapshot = self.snapshot()
        snapshot["volumes"] = [{"Name": "unrelated"}]
        self.assertTrue(native.custody("absent", snapshot=snapshot, names=[]))
        for volume in (
            {"Name": "recorded"},
            {"Name": lab.PROJECT + "_orphan"},
            {"Name": "random", "Labels": {"com.docker.compose.project": lab.PROJECT}},
        ):
            snapshot = self.snapshot()
            snapshot["volumes"] = [volume]
            with self.assertRaisesRegex(RuntimeError, "resources remain"):
                native.custody("absent", snapshot=snapshot, names=["recorded"])

    def test_foreign_state_and_volume_metadata_must_survive(self):
        before = self.snapshot([self.row(project="other")])
        before["volumes"] = [{"Name": "foreign", "CreatedAt": "original"}]
        self.assertEqual(
            native.custody(
                "preserved",
                before=lifecycle.custody_snapshot(before),
                after=lifecycle.custody_snapshot(before),
                names=[],
            ),
            {"foreign_containers": 1, "foreign_volumes": 1},
        )
        for field in ("containers", "volumes"):
            after = copy.deepcopy(before)
            after[field] = []
            with self.assertRaisesRegex(RuntimeError, "foreign"):
                native.custody(
                    "preserved",
                    before=lifecycle.custody_snapshot(before),
                    after=lifecycle.custody_snapshot(after),
                    names=[],
                )
        after = copy.deepcopy(before)
        after["volumes"][0]["CreatedAt"] = "replacement"
        with self.assertRaisesRegex(RuntimeError, "foreign volume"):
            native.custody(
                "preserved",
                before=lifecycle.custody_snapshot(before),
                after=lifecycle.custody_snapshot(after),
                names=[],
            )

    def test_direct_entry_pin_precedes_state_or_transport(self):
        with patch.object(
            sys, "argv", ["enrichment_lifecycle.py", "docker-up"]
        ), patch.object(
            native, "require_reporter", side_effect=RuntimeError("stale")
        ), patch.object(
            lab, "call"
        ) as call, patch.object(
            lab, "save"
        ) as save, patch.object(
            lifecycle, "start_infrastructure"
        ) as start:
            with self.assertRaisesRegex(RuntimeError, "stale"):
                lifecycle.main()
            call.assert_not_called()
            save.assert_not_called()
            start.assert_not_called()

    def test_image_removal_keeps_alias_authority_and_rechecks_tag(self):
        tag = "kafka-enrichment-observer:dev"
        image = {
            "Id": "sha256:owned-image",
            "Config": {"Labels": {"lab.example.system": lab.PROJECT}},
        }
        with patch.object(
            lab,
            "call",
            side_effect=[tag + "\n", json.dumps([image]), json.dumps([image]), ""],
        ) as call, patch.object(
            lifecycle, "inventory", return_value={"containers": []}
        ):
            self.assertEqual(
                lifecycle.remove_workload_images(),
                [{"reference": tag, "id": image["Id"]}],
            )
        self.assertEqual(call.call_args.args[0], ["docker", "image", "rm", tag])

    def test_moved_tag_cannot_authorize_removing_foreign_alias(self):
        tag = "kafka-enrichment-observer:dev"
        original = {
            "Id": "sha256:original",
            "RepoTags": [tag, "foreign/retained:latest"],
            "Config": {"Labels": {"lab.example.system": lab.PROJECT}},
        }
        replaced = dict(original, Id="sha256:replacement", RepoTags=[tag])
        with patch.object(
            lab,
            "call",
            side_effect=[tag + "\n", json.dumps([original]), json.dumps([replaced])],
        ) as call, patch.object(
            lifecycle, "inventory", return_value={"containers": []}
        ):
            with self.assertRaisesRegex(RuntimeError, "tag changed"):
                lifecycle.remove_workload_images()
        self.assertTrue(
            all(
                args.args[0][:3] != ["docker", "image", "rm"]
                for args in call.call_args_list
            )
        )

    def test_retained_owner_refuses_foreign_checkout_before_compose(self):
        with tempfile.TemporaryDirectory() as directory, patch.object(
            lab, "STATE", Path(directory)
        ), patch.object(
            lab, "owner", return_value={"root": str(lab.ROOT)}
        ), patch.object(
            lifecycle,
            "inventory",
            return_value=self.snapshot([self.row(root="/another-checkout")]),
        ), patch.object(
            lab, "compose"
        ) as compose:
            (lab.STATE / "owner.json").write_text("{}")
            with self.assertRaisesRegex(RuntimeError, "another checkout"):
                lifecycle.start_infrastructure()
            compose.assert_not_called()

    def test_retained_owner_allows_partial_legitimate_inventory(self):
        with tempfile.TemporaryDirectory() as directory, patch.object(
            lab, "STATE", Path(directory)
        ), patch.object(
            lab, "owner", return_value={"root": str(lab.ROOT)}
        ), patch.object(
            lifecycle, "inventory", return_value=self.snapshot([self.row()])
        ), patch.object(
            lab, "save"
        ) as save:
            (lab.STATE / "owner.json").write_text("{}")
            lifecycle.initialize()
            save.assert_not_called()
