"""Exercise the native topology guard through the controller and Docker boundary."""

import json
import tempfile
import unittest
from copy import deepcopy
from pathlib import Path
from unittest.mock import call, patch

import control as c

ROLES = tuple(
    f"{role}{n}"
    for role, size in (("master", 3), ("etcd", 3), ("volume", 9), ("filer", 3), ("s3api", 3))
    for n in range(size)
) + ("s3",)
START = "2026-11-16T10:30:39.400Z"
STOP = "2026-11-16T10:30:40.200Z"
REOPEN = "2026-11-16T10:30:41.050Z"
TARGET = "volume0"


def roster():
    project = c.PROJECT
    members = {}
    inspections = []
    for index, role in enumerate(ROLES, 1):
        anonymous = role.startswith(("filer", "s3api"))
        mounts = []
        if role != "s3":
            name = f"{index + 1000:064x}" if anonymous else f"{project}_{role}"
            mounts.append({"Type": "volume", "Name": name, "Destination": "/data", "RW": True})
            inspections.append({
                "Name": name,
                "CreatedAt": START,
                "Driver": "local",
                "Scope": "local",
                "Labels": {"com.docker.volume.anonymous": ""} if anonymous else {
                    "com.docker.compose.project": project,
                    "com.docker.compose.volume": role,
                },
            })
        members[role] = {
            "Id": f"{index:064x}",
            "RestartCount": 0,
            "State": {
                "Running": True, "Status": "running", "Pid": index + 100,
                "Paused": False, "Restarting": False, "OOMKilled": False, "Dead": False,
                "StartedAt": START, "FinishedAt": "0001-01-01T00:00:00Z",
                "ExitCode": 0, "Health": {"Status": "healthy"},
            },
            "Config": {"Labels": {
                "com.docker.compose.project": project,
                "com.docker.compose.project.working_dir": str(c.ROOT),
                "com.docker.compose.service": role,
                "com.docker.compose.oneoff": "False",
            }},
            "Mounts": mounts,
        }
    return members, inspections


def stopped(member, code=137):
    return member | {"State": member["State"] | {
        "Running": False, "Status": "exited", "Pid": 0, "FinishedAt": STOP, "ExitCode": code,
    }}


def reopened(member):
    return member | {"State": member["State"] | {
        "StartedAt": REOPEN, "FinishedAt": STOP, "Pid": 1100,
    }}


class Topology(unittest.TestCase):
    def setUp(self):
        self.before, self.inspections = roster()
        self.births = {v["Name"]: v["CreatedAt"] for v in self.inspections}
        self.fixture = {"project": c.PROJECT, "volumes": self.births}
        self.volume = f"{c.PROJECT}_{TARGET}"
        self.original = self.before[TARGET]
        self.old_disk = next(v for v in self.inspections if v["Name"] == self.volume)
        self.stopped = stopped(self.original)
        self.after = self.before | {TARGET: reopened(self.original)}

    def test_roster_matches_exact_compose_services_and_anonymous_roles(self):
        observed = list(self.before.values())
        with patch.object(c, "compose", return_value="full-container-list"), patch.object(
            c, "run", return_value=json.dumps(observed)
        ):
            self.assertEqual(c.inventory(), self.before)
        bad = deepcopy(observed)
        bad[0]["Config"]["Labels"]["com.docker.compose.project"] = "foreign"
        other_checkout = deepcopy(observed)
        other_checkout[0]["Config"]["Labels"]["com.docker.compose.project.working_dir"] = "/other"
        for containers in (observed[:-1], observed + observed[:1], bad, other_checkout):
            with self.assertRaises(RuntimeError):
                c.topology("inventory", containers=containers)
        redirected = deepcopy(self.before)
        redirected["volume0"]["Mounts"][0]["Name"] = f"{c.PROJECT}_volume1"
        with self.assertRaisesRegex(RuntimeError, "wrong /data volume binding"):
            c.topology("volume-names", containers=redirected)

    def test_volume_inspection_requires_complete_labels_and_unique_names(self):
        with patch.object(c, "run", return_value=json.dumps(self.inspections)) as inspect:
            self.assertEqual(c.volumes(self.before), self.births)
            inspect.assert_called_once_with(["docker", "volume", "inspect", *sorted(self.births)])
        wrong_named = self.old_disk | {"Labels": {"com.docker.volume.anonymous": ""}}
        self.assertIn(self.old_disk, self.inspections)
        for inspection in (
            [v for v in self.inspections if v != self.old_disk] + [wrong_named],
            self.inspections[:-1],
            self.inspections + self.inspections[:1],
        ):
            with self.assertRaises(RuntimeError):
                c.topology("births", containers=self.before, inspection=inspection)

    def test_fixture_requires_exact_births_and_live_health(self):
        def check(members, births):
            return c.topology("fixture", containers=members, fixture=self.fixture, births=births)

        self.assertTrue(check(self.before, self.births))
        after = deepcopy(self.before)
        after[TARGET]["State"]["Pid"] = 0
        with self.assertRaisesRegex(RuntimeError, "stopped or unhealthy"):
            check(after, self.births)
        with self.assertRaisesRegex(RuntimeError, "fixture storage changed"):
            check(self.before, self.births | {self.volume: REOPEN})

    def test_up_refuses_foreign_checkout_before_configure_or_seed(self):
        other = deepcopy(self.before)
        other[TARGET]["Config"]["Labels"]["com.docker.compose.project.working_dir"] = "/other"
        for retained in (False, True):
            with (
                self.subTest(retained=retained),
                tempfile.TemporaryDirectory() as directory,
                patch.object(c, "BASE", Path(directory)),
                patch.object(c.sys, "argv", ["control.py", "up"]),
                patch.object(c, "compose", return_value="container-list") as compose,
                patch.object(c, "run", return_value=json.dumps(list(other.values()))),
                patch.object(c, "tool") as tool,
            ):
                if retained:
                    c.save(c.BASE / "fixture.json", self.fixture)
                with self.assertRaisesRegex(RuntimeError, "foreign or invalid"):
                    c.main()
                compose.assert_called_once_with("ps", "-aq")
                tool.assert_not_called()

    def test_survivor_incarnation_cannot_change_at_same_id(self):
        for field, value in (("StartedAt", STOP), ("Pid", 200), ("Paused", True)):
            after = deepcopy(self.after)
            after["etcd1"]["State"][field] = value
            with self.subTest(field=field), self.assertRaisesRegex(RuntimeError, "survivor"):
                c.check_survivors(self.before, after, TARGET)
        self.assertTrue(c.topology("recovered", before=self.before, after=self.after,
                                   target=TARGET, stopped=self.stopped))
        bad = self.after | {TARGET: self.after[TARGET] | {"Id": "f" * 64}}
        with self.assertRaisesRegex(RuntimeError, "healthy process"):
            c.topology("recovered", before=self.before, after=bad, target=TARGET, stopped=self.stopped)

    def test_kill_sends_signal_by_exact_id_and_checks_non_oom_exit(self):
        raw = json.dumps([self.stopped]) + "\n"
        with (
            tempfile.TemporaryDirectory() as directory,
            patch.object(c, "run", side_effect=["", raw]) as docker,
        ):
            case = Path(directory)
            self.assertEqual(c.stop_target(case, self.before, TARGET), self.stopped)
            self.assertEqual((case / "stopped-inspection.json").read_text(), raw)
            self.assertEqual(json.loads((case / "stopped.json").read_text()), self.stopped)
        docker.assert_has_calls([
            call(["docker", "kill", "--signal", "SIGKILL", self.original["Id"]]),
            call(["docker", "inspect", self.original["Id"]]),
        ])
        for field, value in (("OOMKilled", True), ("ExitCode", 0), ("FinishedAt", START)):
            bad = deepcopy(self.stopped)
            bad["State"][field] = value
            with self.subTest(field=field), self.assertRaisesRegex(RuntimeError, "exact target"):
                c.topology("stopped", before=self.before, target=TARGET, observation=[bad])

    def test_refused_stopped_admission_keeps_raw_response(self):
        wrong_checkout = deepcopy(self.stopped)
        wrong_checkout["Config"]["Labels"]["com.docker.compose.project.working_dir"] = "/other"
        raw = json.dumps([wrong_checkout]) + "\n"
        with (
            tempfile.TemporaryDirectory() as directory,
            patch.object(c, "run", side_effect=["", raw]),
        ):
            case = Path(directory)
            with self.assertRaisesRegex(RuntimeError, "foreign or invalid"):
                c.stop_target(case, self.before, TARGET)
            self.assertEqual((case / "stopped-inspection.json").read_text(), raw)
            self.assertFalse((case / "stopped.json").exists())

    def test_disk_removal_binds_exact_label_birth_and_full_live_roster(self):
        removal = {
            "before": self.before,
            "target": TARGET,
            "stopped": self.stopped,
            "fixture": self.fixture,
        }
        ids = [container["Id"] for role, container in self.before.items() if role != TARGET]
        self.assertTrue(c.topology("disk-remove", inspection=[self.old_disk], ids=ids, **removal))
        with self.assertRaisesRegex(RuntimeError, "exact fixture volume"):
            c.topology("disk-remove", inspection=[self.old_disk | {"CreatedAt": STOP}], ids=ids, **removal)
        for invalid in ([], ids[:-1], ids + [self.original["Id"]]):
            with self.assertRaisesRegex(RuntimeError, "fence"):
                c.topology("disk-remove", inspection=[self.old_disk], ids=invalid, **removal)

    def test_disk_replacement_requires_one_new_disk_and_process(self):
        after = self.after | {TARGET: self.after[TARGET] | {"Id": "f" * 64}}
        admission = {"before": self.before, "after": after, "target": TARGET,
                     "stopped": self.stopped, "fixture": self.fixture}
        new_births = self.births | {self.volume: REOPEN}
        self.assertTrue(c.topology("disk-replaced", births=new_births, **admission))
        for births in (self.births, new_births | {f"{c.PROJECT}_etcd1": REOPEN}):
            with self.assertRaisesRegex(RuntimeError, "only the selected disk"):
                c.topology("disk-replaced", births=births, **admission)

    def test_cold_restart_requires_all_observed_stops_then_newer_processes(self):
        offline = {role: stopped(member, 0) for role, member in self.before.items()}
        after = {role: reopened(member) for role, member in self.before.items()}
        self.assertTrue(c.topology("offline", before=self.before, offline=offline))
        self.assertTrue(c.topology("reopened", before=self.before, offline=offline, after=after))
        incomplete = offline | {"etcd1": self.before["etcd1"]}
        with self.assertRaisesRegex(RuntimeError, "did not stop the original"):
            c.topology("reopened", before=self.before, offline=incomplete, after=after)
        stale = after | {"etcd1": self.before["etcd1"]}
        with self.assertRaisesRegex(RuntimeError, "healthy process"):
            c.topology("reopened", before=self.before, offline=offline, after=stale)


class DataOwner(unittest.TestCase):
    def test_empty_server_is_not_a_valid_fault_target(self):
        placement = {
            "1": [
                {"node": 0, "files": 0},
                {"node": 2, "files": 10},
                {"node": 3, "files": 10},
                {"node": 6, "files": 10},
            ]
        }
        self.assertEqual(c.data_target(placement), "volume2")
        with self.assertRaisesRegex(RuntimeError, "no known nonempty"):
            c.data_target({})
