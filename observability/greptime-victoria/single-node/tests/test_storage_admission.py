"""Validate the native storage contract without a Docker daemon."""

from pathlib import Path
import json
from types import SimpleNamespace
import sys
import unittest
from unittest.mock import patch

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "scripts"))

from lab import PROJECT, select_backend
from witness_gate import run


class StorageAdmission(unittest.TestCase):
    def evaluate(self, mode, **fields):
        return run("storage-admission", request={"mode": mode, **fields})

    def mount(self, role):
        return {
            "Type": "volume",
            "Name": f"{PROJECT}_{role}",
            "Destination": "/data",
            "RW": True,
        }

    def test_matches_each_service_budget(self):
        roles = {
            role: {
                "id": str(index) * 64,
                "memory_limit": 2 << 30,
                "nano_cpus": 2_000_000_000,
                "cpuset_cpus": "",
                "cpuset_mems": "",
                "mounts": [self.mount(role)],
            }
            for index, role in enumerate(("vmetrics", "vlogs"), 1)
        }
        self.evaluate("budget", backend="victoria", roles=roles)
        roles["vlogs"]["cpuset_cpus"] = "0"
        with self.assertRaisesRegex(RuntimeError, "backend CPU or memory affinity"):
            self.evaluate("budget", backend="victoria", roles=roles)
        roles["vlogs"]["cpuset_cpus"] = ""
        roles["vmetrics"]["memory_limit"] = 1 << 30
        roles["vlogs"]["memory_limit"] = 3 << 30
        with self.assertRaisesRegex(RuntimeError, "Effective backend budget"):
            self.evaluate("budget", backend="victoria", roles=roles)

    def test_backend_switch_refuses_another_checkout_before_compose_changes(self):
        value = {
            "Config": {
                "Labels": {
                    "com.docker.compose.project": PROJECT,
                    "com.docker.compose.service": "greptime",
                    "com.docker.compose.project.working_dir": "/other-checkout",
                }
            },
        }
        with (
            patch("lab.phase"),
            patch(
                "lab.command", return_value=SimpleNamespace(stdout="container\n")
            ) as command,
            patch("lab.subprocess.check_output", return_value=json.dumps([value])),
        ):
            with self.assertRaisesRegex(RuntimeError, "Foreign container"):
                select_backend("victoria", Path("unused"))
        command.assert_called_once_with("ps", "--all", "--quiet", "greptime")

    def test_backend_switch_refuses_external_storage_before_compose_changes(self):
        volume = f"{PROJECT}_greptime"
        inspection = [
            {
                "Name": volume,
                "Driver": "local",
                "Scope": "local",
                "Options": {"type": "nfs"},
                "Labels": {
                    "com.docker.compose.project": PROJECT,
                    "com.docker.compose.volume": "greptime",
                },
            }
        ]
        with (
            patch("lab.phase"),
            patch("lab.command", return_value=SimpleNamespace(stdout="")) as command,
            patch(
                "lab.subprocess.check_output",
                side_effect=[volume + "\n", json.dumps(inspection)],
            ),
        ):
            with self.assertRaisesRegex(RuntimeError, "Foreign data volume"):
                select_backend("greptime", Path("unused"))
        self.assertEqual([call.args[0] for call in command.call_args_list], ["ps"] * 3)

    def test_refuses_swapped_and_hidden_data_mounts(self):
        mount = self.mount("greptime")
        self.assertEqual(
            self.evaluate("data-mount", role="greptime", mounts=[mount]), mount["Name"]
        )
        for changed in (
            [self.mount("vlogs")],
            [mount, {"Type": "bind", "Destination": "/data"}],
            [mount, {"Type": "bind", "Destination": "/data/db"}],
            [mount | {"RW": False}],
        ):
            with self.assertRaisesRegex(RuntimeError, "Unexpected backend data mount"):
                self.evaluate("data-mount", role="greptime", mounts=changed)

    def test_rechecks_exact_volume_ownership_before_readback(self):
        role = "greptime"
        volume = {
            "Name": self.mount(role)["Name"],
            "Driver": "local",
            "Scope": "local",
            "Options": None,
            "Labels": {
                "com.docker.compose.project": PROJECT,
                "com.docker.compose.volume": role,
            },
        }
        self.evaluate("data-volume", role=role, inspection=[volume])
        for invalid in (
            [volume, volume],
            [volume | {"Driver": "external"}],
            [volume | {"Options": {"type": "nfs"}}],
            [volume | {"Labels": {"com.docker.compose.project": PROJECT}}],
        ):
            with self.assertRaises(RuntimeError):
                self.evaluate("data-volume", role=role, inspection=invalid)

    def test_preserves_matched_disk_metrics_and_enforces_capacity(self):
        snapshot = {
            "event": "data-volume-snapshot",
            "filesystem": {
                "filesystem_type": "test",
                "filesystem_total_bytes": 32 << 30,
                "filesystem_available_bytes": 8 << 30,
            },
            "allocated_bytes": 4096,
            "logical_regular_file_bytes": 824,
            "regular_files": 2,
        }
        capture = {
            role: {"volume": self.mount(role)["Name"], "snapshot": snapshot}
            for role in ("vmetrics", "vlogs")
        }
        args = {"backend": "victoria", "label": "before-ingest", "capture": capture}
        result = self.evaluate("disks", **args)
        self.assertEqual(result["allocated_data_bytes"], 8192)
        self.assertEqual(result["logical_file_bytes"], 1648)
        self.assertEqual(
            result["volumes"][self.mount("vmetrics")["Name"]],
            snapshot | {"role": "vmetrics"},
        )
        with self.assertRaisesRegex(RuntimeError, "Incomplete backend disk"):
            self.evaluate("disks", **(args | {"capture": {"vlogs": capture["vlogs"]}}))
        snapshot["filesystem"]["filesystem_available_bytes"] -= 1
        with self.assertRaisesRegex(RuntimeError, "8 GiB free"):
            self.evaluate("disks", **args)
        del snapshot["filesystem"]
        with self.assertRaisesRegex(RuntimeError, "lacks a live capacity observation"):
            self.evaluate("disks", **args)
        history = self.evaluate("retained-disks", **args)
        self.assertEqual(history["missing_capacity_roles"], ["vmetrics", "vlogs"])
        self.assertEqual(history["report"]["allocated_data_bytes"], 8192)
