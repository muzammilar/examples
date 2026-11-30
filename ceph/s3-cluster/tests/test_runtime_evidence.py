"""Host-only admission controls; Docker observations here are synthetic."""

import copy
import json
import unittest
from unittest.mock import patch

import control
from native_state import runtime


PROJECT = control.PROJECT
ROOT = str(control.ROOT)


def container(role, digit):
    return {
        "Id": digit * 64,
        "RestartCount": 0,
        "State": {
            "StartedAt": "2026-11-17T00:00:00Z",
            "Pid": 123,
            "Running": True,
            "Status": "running",
        },
        "Config": {
            "Labels": {
                "com.docker.compose.project": PROJECT,
                "com.docker.compose.service": role,
                "com.docker.compose.project.working_dir": ROOT,
            }
        },
        "Mounts": (
            [
                {
                    "Type": "volume",
                    "Name": PROJECT + "_state",
                    "Destination": "/state",
                    "RW": True,
                }
            ]
            if role == "guests"
            else []
        ),
    }


class RuntimeAdmission(unittest.TestCase):
    def setUp(self):
        self.values = {"guests": container("guests", "a"), "s3": container("s3", "b")}

    def inventory(self, values):
        return runtime("inventory", project=PROJECT, root=ROOT, containers=values)

    def test_owned_inventory_and_stopped_observation(self):
        self.assertEqual(self.inventory(list(self.values.values())), self.values)
        self.values["guests"]["State"].update(Running=False, Pid=0, Status="exited")
        self.assertEqual(self.inventory(list(self.values.values())), self.values)

    def test_foreign_duplicate_missing_or_changed_mount_refused(self):
        for change in ("root", "duplicate", "missing", "disk", "readonly", "id"):
            with self.subTest(change=change):
                values = copy.deepcopy(list(self.values.values()))
                if change == "root":
                    values[0]["Config"]["Labels"][
                        "com.docker.compose.project.working_dir"
                    ] = "/foreign"
                elif change == "duplicate":
                    values.append(values[0])
                elif change == "missing":
                    values.pop()
                elif change == "disk":
                    values[0]["Mounts"][0]["Name"] = "foreign"
                elif change == "readonly":
                    values[0]["Mounts"][0]["RW"] = False
                else:
                    values[0]["Id"] = "a" * 12
                with self.assertRaises(RuntimeError):
                    self.inventory(values)

    def test_volume_inspection_is_complete_and_unique(self):
        volume = {
            "Name": PROJECT + "_state",
            "CreatedAt": "2026-11-17T00:00:00Z",
            "Labels": {"com.docker.compose.project": PROJECT},
        }
        self.assertEqual(
            runtime(
                "volumes", project=PROJECT, containers=self.values, inspected=[volume]
            ),
            {volume["Name"]: volume["CreatedAt"]},
        )
        for inspected in ([], [volume, volume], [volume | {"Name": "foreign"}]):
            with self.assertRaises(RuntimeError):
                runtime(
                    "volumes",
                    project=PROJECT,
                    containers=self.values,
                    inspected=inspected,
                )

    def test_survivor_identity_and_typed_process_counters(self):
        runtime("survivors", before=self.values, after=self.values, target="guests")
        for value in (True, -1, 1.0):
            actor = copy.deepcopy(self.values["s3"])
            actor["State"]["Pid"] = value
            with self.assertRaises(RuntimeError):
                runtime("identity", container=actor)
        after = copy.deepcopy(self.values)
        after["s3"]["RestartCount"] = 1
        with self.assertRaises(RuntimeError):
            runtime("survivors", before=self.values, after=after, target="guests")

    def test_native_guest_fault_keeps_both_compose_survivors(self):
        # Guest/disk/rebuilt faults happen inside the unchanged guests container.
        control.check_survivors(self.values, self.values, None)
        for role in self.values:
            changed = copy.deepcopy(self.values)
            changed[role]["RestartCount"] += 1
            with self.assertRaises(RuntimeError):
                control.check_survivors(self.values, changed, None)
        changed = copy.deepcopy(self.values)
        changed["s3"]["State"]["Pid"] = 0
        with self.assertRaises(RuntimeError):
            control.check_survivors(changed, changed, None)
        changed = copy.deepcopy(self.values)
        changed["s3"]["RestartCount"] += 1
        # Router faults alone exclude the router container from this check.
        control.check_survivors(self.values, changed, "s3")

    def test_actor_exact_name_full_id_and_label_binding(self):
        name = PROJECT + "-writer-test"
        identifier = "c" * 64
        actor = container("tools", "c")
        actor["Name"] = "/" + name
        actor["Config"]["Labels"]["com.docker.compose.oneoff"] = "True"
        with patch.object(
            control, "run", side_effect=[identifier + " " + name, json.dumps([actor])]
        ):
            self.assertEqual(control.fault_actor(name), actor)
        for listing in (identifier + " " + name + "-other", ""):
            with patch.object(control, "run", return_value=listing) as run:
                self.assertIsNone(control.fault_actor(name))
                self.assertEqual(run.call_count, 1)
        for listing in ("abc " + name, (identifier + " " + name + "\n") * 2):
            with patch.object(control, "run", return_value=listing) as run:
                with self.assertRaises(RuntimeError):
                    control.fault_actor(name)
                self.assertEqual(run.call_count, 1)
        foreign = copy.deepcopy(actor)
        foreign["Config"]["Labels"][
            "com.docker.compose.project.working_dir"
        ] = "/foreign"
        with patch.object(
            control, "run", side_effect=[identifier + " " + name, json.dumps([foreign])]
        ):
            with self.assertRaises(RuntimeError):
                control.fault_actor(name)
        actor["Config"]["Labels"]["com.docker.compose.project"] = "foreign"
        with self.assertRaises(RuntimeError):
            runtime(
                "actor",
                project=PROJECT,
                root=ROOT,
                name=name,
                id=identifier,
                inspected=[actor],
            )

    def test_terminal_actor_requires_zero_pid_and_explicit_false(self):
        actor = self.values["s3"]
        self.assertFalse(control.actor_stopped(actor))
        actor["State"].update(Status="exited", Running=False, Pid=0)
        self.assertTrue(control.actor_stopped(actor))
        actor["State"]["Pid"] = 1
        self.assertFalse(control.actor_stopped(actor))
        actor["State"]["Running"] = 0
        with self.assertRaises(RuntimeError):
            control.actor_stopped(actor)

    def test_teardown_requires_empty_array_roster(self):
        proof = {
            "fixture_id": "old",
            "project": PROJECT,
            "finished": True,
            "remaining": {
                key: [] for key in ("containers", "volumes", "networks", "build_tag")
            },
        }
        self.assertTrue(
            runtime(
                "retirement", project=PROJECT, fixture={"id": "old"}, teardown=proof
            )
        )
        absent = copy.deepcopy(proof)
        del absent["fixture_id"]
        with self.assertRaises(RuntimeError):
            runtime("retirement", project=PROJECT, fixture=None, teardown=absent)
        for invalid in (None, False, "", ["owned"]):
            changed = copy.deepcopy(proof)
            changed["remaining"]["volumes"] = invalid
            with self.assertRaises(RuntimeError):
                runtime(
                    "retirement",
                    project=PROJECT,
                    fixture={"id": "old"},
                    teardown=changed,
                )
