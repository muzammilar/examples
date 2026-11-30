"""A preserved container ID does not prove a surviving process stayed alive."""

import hashlib
import json
from pathlib import Path
import subprocess
import tempfile
import unittest
from copy import deepcopy
from unittest.mock import patch
import cold_reopen
import control
from control import SERVICES, check_survivors, check_disk_change
from cold_reopen import ensure_idle


class ColdRestartAdmission(unittest.TestCase):
    def test_owned_one_off_workload_prevents_restart(self):
        with patch("control.run", return_value="writer-container\n") as run:
            with self.assertRaisesRegex(RuntimeError, "one-off workload"):
                ensure_idle()
            args = run.call_args.args[0]
            self.assertIn("label=com.docker.compose.oneoff=True", args)
            self.assertTrue(
                any(v.startswith("label=com.docker.compose.project=") for v in args)
            )

    def test_no_owned_one_off_workload_allows_restart(self):
        with patch("control.run", return_value=""):
            ensure_idle()


class PhysicalAuditAdmission(unittest.TestCase):
    image = "sha256:" + "a" * 64

    def test_probe_requires_current_binary_and_adapter_without_mounting_state(self):
        source = control.ROOT / "physical-audit"
        digests = [
            hashlib.sha256((source / name).read_bytes()).hexdigest()
            for name in (
                "Cargo.toml",
                "Cargo.lock",
                "build.rs",
                "src/health.rs",
                "src/lib.rs",
                "src/main.rs",
            )
        ]
        binary = hashlib.sha256("".join(digests).encode()).hexdigest()
        adapter = hashlib.sha256(
            (control.ROOT / "scripts/physical.py").read_bytes()
        ).hexdigest()
        health = hashlib.sha256(
            (control.ROOT / "scripts/native_health.py").read_bytes()
        ).hexdigest()
        with patch(
            "control.run",
            side_effect=[self.image, json.dumps([binary, binary, adapter, health])],
        ) as run:
            self.assertEqual(control.require_physical_audit(), self.image)
            self.assertIn(control.PROJECT + "-tools:dev", run.call_args_list[0].args[0])
            args = run.call_args.args[0]
            for flag in (
                "--pull=never",
                "--network=none",
                "--read-only",
                "--cap-drop=ALL",
            ):
                self.assertIn(flag, args)
            self.assertNotIn("-v", args)
            self.assertNotIn("--mount", args)
            self.assertIn(self.image, args)
            self.assertNotIn(control.PROJECT + "-tools:dev", args)

        for stale in (
            ["stale", binary, adapter, health],
            [binary, "stale", adapter, health],
            [binary, binary, "stale", health],
            [binary, binary, adapter, "stale"],
        ):
            with (
                patch("control.run", side_effect=[self.image, json.dumps(stale)]),
                self.assertRaisesRegex(RuntimeError, "run make build"),
            ):
                control.require_physical_audit()

    def test_missing_old_image_binary_rejects_before_fault_or_cold_restart(self):
        failure = subprocess.CalledProcessError(1, ["docker", "run"])
        with (
            patch("control.run", side_effect=[self.image, failure] * 2),
            patch("control.sys.argv", ["control.py", "disk"]),
            patch("control.os.chdir"),
            patch("control.BASE") as base,
            patch("control.fault") as fault,
            patch("cold_reopen.ensure_idle") as idle,
        ):
            for main in (control.main, cold_reopen.main):
                with self.assertRaisesRegex(RuntimeError, "run make build"):
                    main()
            base.mkdir.assert_not_called()
            fault.assert_not_called()
            idle.assert_not_called()

    def test_compose_audit_uses_only_attested_image(self):
        with (
            tempfile.TemporaryDirectory() as tmp,
            patch("control.subprocess.Popen") as popen,
        ):
            directory = Path(tmp)
            with self.assertRaisesRegex(RuntimeError, "attested image ID"):
                control.run_job(directory, "audit", "/app/physical.py", "wait")
            popen.assert_not_called()
            popen.return_value.poll.return_value = 0
            popen.return_value.returncode = 0
            with self.assertRaisesRegex(RuntimeError, "omitted its result"):
                control.run_job(
                    directory,
                    "audit",
                    "/app/physical.py",
                    "wait",
                    audit_image=self.image,
                )
            args, kwargs = popen.call_args
            self.assertEqual(kwargs["env"]["RUSTFS_AUDIT_IMAGE"], self.image)
            pull = args[0].index("--pull")
            self.assertEqual(args[0][pull + 1], "never")
            control.native_job(directory, "heal", self.image)
            args, kwargs = popen.call_args
            self.assertEqual(kwargs["env"]["RUSTFS_AUDIT_IMAGE"], self.image)
            self.assertIn("tools", args[0])
            self.assertEqual(args[0][args[0].index("--pull") + 1], "never")

    def test_missing_host_auditor_refuses_before_docker_or_results(self):
        with (
            patch("control.sys.argv", ["control.py", "disk"]),
            patch("control.os.chdir"),
            patch("control.BASE") as base,
            patch("control.run") as docker,
            patch(
                "control.require_auditor",
                side_effect=RuntimeError("host checker missing"),
            ),
            self.assertRaisesRegex(RuntimeError, "host checker missing"),
        ):
            control.main()
        docker.assert_not_called()
        base.mkdir.assert_not_called()

    def test_docker_down_uses_existing_witness_guard_without_an_audit_image(self):
        with (
            patch("control.sys.argv", ["control.py", "docker-down"]),
            patch("control.os.chdir"),
            patch("control.BASE"),
            patch("control.require_physical_audit") as preflight,
            patch("control.teardown") as teardown,
        ):
            control.main()
            preflight.assert_not_called()
            teardown.assert_called_once_with()


class Survivors(unittest.TestCase):
    def test_same_container_new_process_fails(self):
        before = {
            n: {
                "Id": n,
                "RestartCount": 0,
                "State": {"Running": True, "StartedAt": "old", "Pid": 1},
            }
            for n in SERVICES
        }
        after = deepcopy(before)
        after["rustfs1"]["State"]["Pid"] = 2
        with self.assertRaisesRegex(RuntimeError, "survivor"):
            check_survivors(before, after, "rustfs0")

    def test_only_declared_disk_slot_may_change_identity(self):
        before = {
            "deployment": "same",
            "disks": {f"rustfs{i}": str(i) for i in range(4)},
        }
        check_disk_change(before, deepcopy(before), "disk", "rustfs0")
        after = deepcopy(before)
        after["disks"]["rustfs0"] = "replacement"
        check_disk_change(before, after, "disk", "rustfs0")
        after["disks"]["rustfs1"] = "unexpected"
        with self.assertRaisesRegex(RuntimeError, "UUID transition"):
            check_disk_change(before, after, "disk", "rustfs0")


class DriveMounts(unittest.TestCase):
    def test_parent_only_directory_is_rejected_before_seeding(self):
        nodes = []
        for name in sorted(SERVICES):
            node = {
                "Id": name,
                "Config": {
                    "Labels": {
                        "com.docker.compose.project": control.PROJECT,
                        "com.docker.compose.service": name,
                        "com.docker.compose.project.working_dir": str(control.ROOT),
                    },
                },
                "Mounts": [],
            }
            nodes.append(node)
            if name == "s3":
                continue
            volume = f"{control.PROJECT}_data{name[-1]}0"
            node.update({
                "Mounts": [
                    {"Type": "volume", "Name": volume, "Destination": "/data"},
                    {
                        "Type": "volume",
                        "Name": volume,
                        "Destination": "/data/disk0",
                    },
                ],
                "HostConfig": {
                    "Mounts": [{
                        "Target": "/data/disk0",
                        "Type": "volume",
                        "Source": volume,
                        "VolumeOptions": {"Subpath": "disk0"},
                    }],
                },
            })
        with (
            patch.object(control, "compose", return_value=" ".join(SERVICES)),
            patch.object(control, "run", side_effect=lambda *_: json.dumps(nodes)),
        ):
            self.assertEqual(set(control.inventory()), SERVICES)
            nodes[2]["Mounts"].pop()
            with self.assertRaisesRegex(RuntimeError, "direct mount"):
                control.inventory()
