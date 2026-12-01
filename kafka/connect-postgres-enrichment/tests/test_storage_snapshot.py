"""Offline mount-capture admission; Docker/du replies here are projected."""

import copy
import hashlib
from unittest.mock import patch
import unittest

import enrichment_lab as lab
import enrichment_metrics as metrics
import retained_history as native


def states():
    return {
        role: {
            "Id": hashlib.sha256(role.encode()).hexdigest(),
            "Config": {
                "Labels": {
                    "com.docker.compose.project": lab.PROJECT,
                    "com.docker.compose.service": role,
                    "com.docker.compose.project.working_dir": str(lab.ROOT),
                }
            },
            "State": {"Running": True, "StartedAt": "2026-11-19T00:00:00Z"},
            "Mounts": (
                []
                if role == "processor"
                else [
                    {
                        "Type": "volume",
                        "Name": role + "-data",
                        "Source": "/var/lib/docker/volumes/" + role,
                        "Destination": "/data/" + role,
                    }
                ]
            ),
        }
        for role in lab.BASE
    }


class StorageSnapshots(unittest.TestCase):
    def setUp(self):
        self.before = states()
        self.pin = native.require_reporter()[1]
        self.plan = self.invoke("storage-plan")
        self.after = {role: copy.deepcopy(self.before[role]) for role in self.plan}
        self.outputs = {
            role: "17\t" + entry["paths"][0] + "\n" for role, entry in self.plan.items()
        }

    def invoke(self, mode="storage", **replace):
        facts = {"root": str(lab.ROOT), "before": self.before}
        if mode == "storage":
            facts.update(after=self.after, outputs=self.outputs)
        return native.health(mode, expected_sha=self.pin, **(facts | replace))

    def test_unsigned_exact_conversion_and_zero(self):
        role = "postgres"
        path = self.plan[role]["paths"][0]
        for kib in (0, 17, (2**64 - 1) // 1024):
            self.outputs[role] = str(kib) + "\t" + path + "\n"
            allocated = self.invoke()[role]["allocated_bytes"][path]
            self.assertIs(type(allocated), int)
            self.assertEqual(allocated, kib * 1024)

    def test_duplicate_foreign_missing_and_invalid_du_refuse(self):
        role = "postgres"
        path = self.plan[role]["paths"][0]
        for raw in (
            "",
            "1\t/foreign\n",
            "1\t" + path + "\n1\t" + path + "\n",
            "-1\t" + path,
            "+1\t" + path,
            "1.5\t" + path,
            str(2**64 // 1024) + "\t" + path,
            "18446744073709551616\t" + path,
            "1\t" + path + "\x00",
        ):
            self.outputs[role] = raw
            with self.subTest(raw=raw), self.assertRaises(RuntimeError):
                self.invoke()

    def test_missing_extra_and_duplicate_mount_rosters_refuse(self):
        del self.before["processor"]
        with self.assertRaises(RuntimeError):
            self.invoke("storage-plan")
        self.before = states()
        self.before["foreign"] = copy.deepcopy(self.before["postgres"])
        with self.assertRaises(RuntimeError):
            self.invoke("storage-plan")
        self.before = states()
        self.before["postgres"]["Mounts"] *= 2
        with self.assertRaises(RuntimeError):
            self.invoke("storage-plan")
        self.before = states()
        self.outputs["processor"] = ""
        with self.assertRaises(RuntimeError):
            self.invoke()

    def test_exact_incarnation_running_and_complete_mount_fence(self):
        original = copy.deepcopy(self.after)
        for edit in (
            lambda row: row.update(Id="a" * 64),
            lambda row: row["State"].update(StartedAt="later"),
            lambda row: row["State"].update(Running=False),
            lambda row: row["Mounts"][0].update(Source="/foreign"),
            lambda row: row["Mounts"][0].update(Name="foreign"),
            lambda row: row["Mounts"][0].update(Destination="/foreign"),
        ):
            self.after = copy.deepcopy(original)
            edit(self.after["postgres"])
            with self.assertRaisesRegex(RuntimeError, "changed during du"):
                self.invoke()

    def test_foreign_and_ill_typed_identity_refuse_before_du(self):
        for key in (
            "com.docker.compose.project",
            "com.docker.compose.service",
            "com.docker.compose.project.working_dir",
        ):
            before = states()
            before["postgres"]["Config"]["Labels"][key] = "foreign"
            with self.subTest(key=key), self.assertRaises(RuntimeError):
                self.invoke("storage-plan", before=before)
        before = states()
        before["postgres"]["State"]["Running"] = 1
        with self.assertRaises(RuntimeError):
            self.invoke("storage-plan", before=before)
        before = states()
        before["postgres"]["Id"] = "short"
        with self.assertRaises(RuntimeError):
            self.invoke("storage-plan", before=before)

    def test_distinct_role_ids_and_unambiguous_du_paths(self):
        before = states()
        before["postgres"]["Id"] = before["connect-1"]["Id"]
        with self.assertRaisesRegex(RuntimeError, "duplicate.*ID"):
            self.invoke("storage-plan", before=before)
        for character in ("\t", "\n", "\r"):
            before = states()
            before["postgres"]["Mounts"][0]["Destination"] = (
                "/data/bad" + character + "path"
            )
            with self.subTest(character=character), self.assertRaisesRegex(
                RuntimeError, "destination"
            ):
                self.invoke("storage-plan", before=before)

    def test_stopped_is_unavailable_and_no_volume_is_omitted(self):
        self.before["postgres"]["State"]["Running"] = False
        del self.after["postgres"], self.outputs["postgres"]
        result = self.invoke()
        self.assertEqual(
            result["postgres"], {"available": False, "reason": "container stopped"}
        )
        self.assertNotIn("processor", result)

    def test_capture_uses_immutable_id_and_post_inspects_same_id(self):
        for row in self.before.values():
            row["Config"]["Env"] = ["UNRELATED=not-transmitted"]
            row["State"]["Pid"] = 123
        ids = {row["Id"]: row for row in self.before.values()}
        commands, inspections = [], []

        def call(argv, timeout):
            self.assertEqual(argv[:2], ["docker", "exec"])
            self.assertEqual(argv[3:5], ["du", "-sk"])
            self.assertEqual(timeout, 20)
            self.assertIn(argv[2], ids)
            commands.append(argv)
            return "".join("17\t" + path + "\n" for path in argv[5:])

        def inspect(identity):
            inspections.append(identity)
            return ids[identity]

        with patch.object(
            lab, "service", side_effect=self.before.__getitem__
        ), patch.object(lab, "call", side_effect=call), patch.object(
            lab, "inspect", side_effect=inspect
        ), patch.object(
            metrics.time, "time", return_value=123.25
        ), patch.object(
            native, "health", wraps=native.health
        ) as invokes:
            result = metrics.storage_snapshot(expected_sha=self.pin)
        self.assertEqual(result["time"], 123.25)
        self.assertEqual(len(commands), 9)
        self.assertEqual(
            [argv[2] for argv in commands],
            [self.before[role]["Id"] for role in lab.BASE if role != "processor"],
        )
        self.assertEqual(len(invokes.call_args_list), 2)
        for invocation in invokes.call_args_list:
            for row in invocation.kwargs["before"].values():
                self.assertEqual(set(row), {"Id", "Config", "State", "Mounts"})
                self.assertEqual(set(row["Config"]), {"Labels"})
                self.assertEqual(len(row["Config"]["Labels"]), 3)
                self.assertEqual(set(row["State"]), {"StartedAt", "Running"})
        self.assertEqual(inspections, [argv[2] for argv in commands])
        self.assertEqual(result["roles"], self.invoke())

    def test_stale_case_pin_and_bad_plan_prevent_du(self):
        for pin, before in (("stale", self.before), (self.pin, states())):
            if pin != "stale":
                before["postgres"]["Mounts"][0]["Destination"] = "/data/../foreign"
            with patch.object(
                lab, "service", side_effect=before.__getitem__
            ), patch.object(lab, "call") as call:
                with self.assertRaises(RuntimeError):
                    metrics.storage_snapshot(expected_sha=pin)
                call.assert_not_called()


if __name__ == "__main__":
    unittest.main()
