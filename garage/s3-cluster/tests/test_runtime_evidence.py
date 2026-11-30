"""Pure role/storage/process admission through the source-bound native tool."""

from copy import deepcopy
import unittest
from unittest.mock import patch

import control
from recovery_evidence import runtime as check

PROJECT = "garage-s3-cluster"


def containers():
    values = {}
    for index, role in enumerate([*[f"garage{i}" for i in range(9)], "s3"]):
        mounts = (
            []
            if role == "s3"
            else [
                {
                    "Type": "volume",
                    "Name": f"{PROJECT}_{prefix}{index}",
                    "Destination": destination,
                    "RW": True,
                }
                for destination, prefix in (("/meta", "meta"), ("/data", "data"))
            ]
        )
        values[role] = {
            "Id": f"{index + 1:064x}",
            "RestartCount": 0,
            "Image": "sha256:" + "a" * 64,
            "State": {
                "StartedAt": "original-start",
                "Pid": 100 + index,
                "Running": True,
                "Health": {"Status": "healthy"},
            },
            "Config": {
                "Labels": {
                    "com.docker.compose.project": PROJECT,
                    "com.docker.compose.service": role,
                    "com.docker.compose.project.working_dir": str(control.ROOT),
                    control.RUST_DRIVER_LABEL_KEY: "rust",
                }
            },
            "Mounts": mounts,
        }
    return values


class RuntimeEvidence(unittest.TestCase):
    def setUp(self):
        self.enterContext(patch.object(control, "PROJECT", PROJECT))
        self.before = containers()
        self.volumes = {
            mount["Name"]: "original-created"
            for value in self.before.values()
            for mount in value["Mounts"]
        }
        self.inspected = [
            {
                "Name": name,
                "CreatedAt": created,
                "Labels": {
                    "com.docker.compose.project": PROJECT,
                    control.RUST_DRIVER_LABEL_KEY: "rust",
                },
            }
            for name, created in self.volumes.items()
        ]
        self.resources = {
            "containers": sorted(c["Id"] for c in self.before.values()),
            "volumes": self.volumes,
            "networks": ["original-network"],
            "daemon": {"id": "original-daemon", "endpoint": "unix:///fixture.sock"},
        }

    def test_complete_inventory_retains_raw_fields_and_requires_owned_roles(self):
        self.assertEqual(
            check(
                "inventory",
                root=str(control.ROOT),
                project=PROJECT,
                containers=list(self.before.values()),
            ),
            self.before,
        )
        for mutate in (
            lambda rows: rows.pop(),
            lambda rows: rows.append(rows[0]),
            lambda rows: rows[0]["Config"]["Labels"].update(
                {"com.docker.compose.project": "foreign"}
            ),
            lambda rows: rows[0].update(Id="short"),
        ):
            rows = deepcopy(list(self.before.values()))
            mutate(rows)
            with self.assertRaises(RuntimeError):
                check(
                    "inventory",
                    root=str(control.ROOT),
                    project=PROJECT,
                    containers=rows,
                )

    def test_common_inventory_rejects_another_checkout_or_missing_owner_label(self):
        for owner in (None, "/another-checkout"):
            wrong = deepcopy(self.before)
            labels = wrong["garage0"]["Config"]["Labels"]
            if owner is None:
                labels.pop("com.docker.compose.project.working_dir")
            else:
                labels["com.docker.compose.project.working_dir"] = owner
            with self.assertRaisesRegex(RuntimeError, "another checkout"):
                check(
                    "inventory",
                    root=str(control.ROOT),
                    project=PROJECT,
                    containers=list(wrong.values()),
                )

    def test_stale_tool_blocks_dispatch_before_docker_or_publication(self):
        with patch.object(
            control.sys, "argv", ["control.py", "docker-down"]
        ), patch.object(control.os, "chdir"), patch.object(
            control, "driver_check"
        ), patch.object(
            control.recovery_evidence,
            "preflight",
            side_effect=RuntimeError("stale native verifier"),
        ), patch.object(
            control, "compose"
        ) as compose, patch.object(
            control, "run"
        ) as docker, patch.object(
            control, "save"
        ) as publication:
            with self.assertRaisesRegex(RuntimeError, "stale native verifier"):
                control.main()
            compose.assert_not_called()
            docker.assert_not_called()
            publication.assert_not_called()

    def test_storage_roles_cannot_swap_or_hide_extra_volumes(self):
        wrong = deepcopy(self.before)
        wrong["garage0"]["Mounts"][0]["Name"], wrong["garage1"]["Mounts"][0]["Name"] = (
            wrong["garage1"]["Mounts"][0]["Name"],
            wrong["garage0"]["Mounts"][0]["Name"],
        )
        with self.assertRaisesRegex(RuntimeError, "storage role"):
            check(
                "inventory",
                root=str(control.ROOT),
                project=PROJECT,
                containers=list(wrong.values()),
            )
        for role in ("garage0", "s3"):
            wrong = deepcopy(self.before)
            wrong[role]["Mounts"].append(
                {
                    "Type": "volume",
                    "Name": "unexpected",
                    "Destination": "/hidden",
                    "RW": True,
                }
            )
            with self.assertRaises(RuntimeError):
                check(
                    "inventory",
                    root=str(control.ROOT),
                    project=PROJECT,
                    containers=list(wrong.values()),
                )
        wrong = deepcopy(self.before)
        wrong["garage0"]["Mounts"][0]["RW"] = False
        with self.assertRaises(RuntimeError):
            check(
                "inventory",
                root=str(control.ROOT),
                project=PROJECT,
                containers=list(wrong.values()),
            )

    def test_volume_inspections_cover_exact_names_and_labels(self):
        self.assertEqual(
            check(
                "volumes",
                project=PROJECT,
                containers=self.before,
                inspected=self.inspected,
            ),
            self.volumes,
        )
        for rows in (
            self.inspected[:-1],
            self.inspected + self.inspected[:1],
            [dict(self.inspected[0], Labels={})] + self.inspected[1:],
        ):
            with self.assertRaises(RuntimeError):
                check(
                    "volumes", project=PROJECT, containers=self.before, inspected=rows
                )
        partial = {
            "Mounts": [{"Type": "volume", "Name": "bound-meta", "Destination": "/meta"}]
        }
        self.assertEqual(
            check("mounted", container=partial, destination="/meta"), "bound-meta"
        )
        partial["Mounts"] *= 2
        with self.assertRaisesRegex(RuntimeError, "Expected one"):
            check("mounted", container=partial, destination="/meta")

    def test_every_survivor_keeps_container_pid_restart_and_start_identity(self):
        expected = {
            "Id": self.before["garage0"]["Id"],
            "RestartCount": 0,
            "StartedAt": "original-start",
            "Pid": 100,
        }
        self.assertEqual(check("identity", container=self.before["garage0"]), expected)
        after = deepcopy(self.before)
        after["garage0"]["Id"] = "replacement"
        self.assertTrue(
            check("survivors", before=self.before, after=after, target="garage0")
        )
        for field in ("Pid", "StartedAt", "Running"):
            altered = deepcopy(after)
            altered["garage1"]["State"][field] = {
                "Pid": 999,
                "StartedAt": "new-start",
                "Running": False,
            }[field]
            with self.assertRaisesRegex(RuntimeError, "survivor restarted or stopped"):
                check("survivors", before=self.before, after=altered, target="garage0")
        altered = deepcopy(after)
        altered["garage1"]["RestartCount"] += 1
        with self.assertRaises(RuntimeError):
            check("survivors", before=self.before, after=altered, target="garage0")

    def test_fixture_stage_storage_and_strict_health(self):
        fixture = {"stage": "ready", "project": PROJECT, "volumes": self.volumes}
        self.assertTrue(check("stage", fixture=fixture, allow_initializing=False))
        self.assertTrue(
            check(
                "fixture",
                fixture=fixture,
                project=PROJECT,
                volumes=self.volumes,
                containers=self.before,
            )
        )
        fixture["stage"] = "initializing"
        with self.assertRaisesRegex(RuntimeError, "interrupted bootstrap"):
            check("stage", fixture=fixture, allow_initializing=False)
        self.assertTrue(check("stage", fixture=fixture, allow_initializing=True))
        for state in (False, "true", None):
            wrong = deepcopy(self.before)
            wrong["garage0"]["State"]["Running"] = state
            with self.assertRaises(RuntimeError):
                check(
                    "fixture",
                    fixture=fixture,
                    project=PROJECT,
                    volumes=self.volumes,
                    containers=wrong,
                )
        with self.assertRaisesRegex(RuntimeError, "storage changed"):
            check(
                "fixture",
                fixture=fixture,
                project=PROJECT,
                volumes={},
                containers=self.before,
            )

    def test_rust_checkout_and_complete_native_resource_roster(self):
        request = dict(
            project=PROJECT,
            root=str(control.ROOT),
            containers=self.before,
            listed_containers=self.resources["containers"],
            listed_volumes=list(self.volumes),
            volumes=self.volumes,
            networks=self.resources["networks"],
            named_networks=self.resources["networks"],
            daemon=self.resources["daemon"],
        )
        self.assertEqual(check("rust-roster", **request), self.resources)
        for change in (
            {"listed_containers": self.resources["containers"][:-1]},
            {"listed_volumes": []},
            {"named_networks": ["other"]},
            {"daemon": {"id": "daemon", "endpoint": "tcp://foreign"}},
        ):
            with self.assertRaises(RuntimeError):
                check("rust-roster", **(request | change))
        missing = deepcopy(self.before)
        missing["garage0"]["Config"]["Labels"].pop(
            "com.docker.compose.project.working_dir"
        )
        with patch.object(control, "run") as native:
            with self.assertRaisesRegex(RuntimeError, "another checkout"):
                control.rust_resources(missing)
            native.assert_not_called()

    def test_cold_restart_stage_does_not_publish_an_overall_pass(self):
        offline = deepcopy(self.before)
        after = deepcopy(self.before)
        for value in offline.values():
            value["State"]["Running"] = False
        for value in after.values():
            value["State"]["StartedAt"] = "restarted"
        self.assertEqual(
            check("offline", before=self.before, after=offline),
            {"retained_containers": 10},
        )
        self.assertEqual(
            check("restarted", before=self.before, after=after),
            {"retained_containers": 10},
        )
        wrong = deepcopy(after)
        wrong["garage1"]["Id"] = "foreign-replacement"
        with self.assertRaises(RuntimeError):
            check("restarted", before=self.before, after=wrong)
        wrong = deepcopy(offline)
        wrong["s3"]["State"]["Running"] = True
        with self.assertRaisesRegex(RuntimeError, "full shutdown"):
            check("offline", before=self.before, after=wrong)
        with self.assertRaisesRegex(RuntimeError, "restarted process"):
            check("restarted", before=self.before, after=self.before)

    def test_disk_transition_changes_only_target_and_data_creation_identity(self):
        after = deepcopy(self.before)
        after["garage0"]["Id"] = "new-target-id"
        data, meta = f"{PROJECT}_data0", f"{PROJECT}_meta0"
        current = deepcopy(self.resources)
        current["containers"] = sorted(c["Id"] for c in after.values())
        current["volumes"][data] = "replacement-created"
        intent = {
            "target": "garage0",
            "data": data,
            "metadata": meta,
            "resources": self.resources,
        }
        self.assertEqual(
            check(
                "disk-transition",
                intent=intent,
                before=self.before,
                after=after,
                resources=current,
            ),
            current,
        )
        for change in (
            {"networks": ["other"]},
            {"daemon": {"id": "different"}},
            {"volumes": current["volumes"] | {meta: "changed"}},
            {"containers": self.resources["containers"]},
        ):
            with self.assertRaisesRegex(RuntimeError, "unrelated fixture resources"):
                check(
                    "disk-transition",
                    intent=intent,
                    before=self.before,
                    after=after,
                    resources=current | change,
                )
        bad_before, bad_after = deepcopy(self.before), deepcopy(after)
        bad_before["garage0"]["Image"] = bad_after["garage0"]["Image"] = False
        with self.assertRaises(RuntimeError):
            check(
                "disk-transition",
                intent=intent,
                before=bad_before,
                after=bad_after,
                resources=current,
            )
        raw = next(row for row in self.inspected if row["Name"] == data)
        self.assertEqual(
            check(
                "rust-volume",
                inspected=[raw],
                project=PROJECT,
                name=data,
                created="original-created",
            ),
            raw,
        )
        with self.assertRaisesRegex(RuntimeError, "differs from the Rust disk receipt"):
            check(
                "rust-volume",
                inspected=[raw],
                project=PROJECT,
                name=data,
                created="new-created",
            )


if __name__ == "__main__":
    unittest.main()
