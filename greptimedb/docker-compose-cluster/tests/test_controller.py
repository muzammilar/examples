"""Offline policy/adapter controls; no native Docker command is invoked."""

import json
from pathlib import Path
import sys
import unittest

ROOT = Path(__file__).absolute().parents[1]
sys.path.insert(0, str(ROOT / "scripts"))
import subprocess

PROGRAM = ROOT / ".build/deployment-controller/debug/greptime-compose-controller"


class Policy:
    def call(self, mode, **request):
        assert mode in {
            "container",
            "volume",
            "routes",
            "migration",
            "scale-plan",
            "fault-target",
            "config",
            "drained",
        }
        result = subprocess.run(
            [PROGRAM, mode],
            input=json.dumps(request),
            text=True,
            capture_output=True,
            timeout=10,
        )
        if result.returncode:
            raise RuntimeError(result.stderr)
        return json.loads(result.stdout)


class ControllerTests(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.policy = Policy()

    def row(self):
        return dict(
            id="a" * 64,
            project="greptime-telemetry",
            root=str(ROOT),
            service="data0",
            started="2026-11-15T00:00:00Z",
            running=True,
            token="",
            exit_code=0,
            mounts=[
                dict(
                    name="greptime-telemetry_gt-data0",
                    destination="/data",
                    rw=True,
                    kind="volume",
                )
            ],
        )

    def admit(self, row, **extra):
        return self.policy.call(
            "container",
            container=row,
            project="greptime-telemetry",
            root=str(ROOT),
            service="data0",
            **extra
        )

    def test_foreign_replaced_and_restarted_container(self):
        old = self.row()
        for key, value in [
            ("id", "b" * 64),
            ("root", str(ROOT.parent)),
            ("project", "foreign"),
            ("started", "2026-11-15T00:01:00Z"),
        ]:
            row = dict(old, **{key: value})
            with self.subTest(key=key), self.assertRaises(RuntimeError):
                self.admit(row, before=old, same_process=True)
        self.assertEqual(self.admit(old, before=old, same_process=True), old)

    def test_storage_and_invocation_are_bound(self):
        old = self.row()
        row = dict(old, mounts=[dict(old["mounts"][0], rw=False)])
        with self.assertRaises(RuntimeError):
            self.admit(row, before=old)
        with self.assertRaises(RuntimeError):
            self.admit(old, token="unowned")

    def test_volume_replacement_refuses(self):
        row = dict(self.row(), running=False)
        volume = dict(
            name="greptime-telemetry_gt-data0",
            project="greptime-telemetry",
            logical="gt-data0",
            created="2026-11-15T00:00:00Z",
            mountpoint="/var/lib/docker/volumes/lab/_data",
        )
        request = dict(
            container=row,
            volume=volume,
            before_volume=volume,
            project="greptime-telemetry",
            root=str(ROOT),
            service="data0",
        )
        self.assertEqual(self.policy.call("volume", **request), volume)
        request["volume"] = dict(volume, created="2026-11-16T00:00:00Z")
        with self.assertRaises(RuntimeError):
            self.policy.call("volume", **request)

    def test_excluded_route_type_and_duplicate_migration_refuse(self):
        for value in [False, -1, "0", None, 3]:
            with self.subTest(value=value), self.assertRaises(RuntimeError):
                self.policy.call(
                    "routes",
                    rows=[[1, 1, "ALIVE"], [2, 1, "ALIVE"], [3, 2, "ALIVE"]],
                    regions=[1, 2, 3],
                    excluded=value,
                )
        with self.assertRaises(RuntimeError):
            self.policy.call("migration", rows=[[3, "ALIVE"], [3, "ALIVE"]], target=3)

    def test_scale_in_preserves_sql_order(self):
        self.assertEqual(
            self.policy.call("scale-plan", direction="in", rows=[[1001, 4], [999, 3]]),
            [[1001, 4, 2], [999, 3, 0]],
        )

    def test_foreign_root_refuses_before_docker(self):
        result = subprocess.run(
            [
                PROGRAM,
                "case",
                "disk",
                str(ROOT / ".build/foreign"),
                "greptime-telemetry",
            ],
            capture_output=True,
            text=True,
            timeout=5,
        )
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("another checkout", result.stderr)

    def test_make_prebuild_failure_stops_before_case(self):
        result = subprocess.run(
            ["make", "-C", str(ROOT), "failover", "CARGO=false"],
            capture_output=True,
            text=True,
            timeout=10,
        )
        self.assertNotEqual(result.returncode, 0)
        self.assertNotIn(" case process ", result.stdout)

    def test_normal_make_refuses_unresolved_fence_before_stateful_recipes(self):
        import tempfile

        with tempfile.TemporaryDirectory(
            prefix="controller-make-fixture.", dir=ROOT / ".build"
        ) as temporary:
            root = Path(temporary)
            (root / "results").mkdir()
            (root / "results/controller-fence-unresolved.json").write_text(
                '{"verified":false}\n'
            )
            source = (
                (ROOT / "Makefile")
                .read_text()
                .replace(
                    "include $(BOOTSTRAP_REPO)/garage/s3-cluster/bootstrap-control/build.mk",
                    "include "
                    + str(
                        ROOT.parents[1] / "garage/s3-cluster/bootstrap-control/build.mk"
                    ),
                )
            )
            (root / "Makefile").write_text(source)
            for target in [
                "guard-controller-fence",
                "up",
                "test",
                "benchmark",
                "down",
                "docker-down",
            ]:
                result = subprocess.run(
                    ["make", "-C", str(root), target],
                    capture_output=True,
                    text=True,
                    timeout=5,
                )
                self.assertNotEqual(result.returncode, 0, target)
                self.assertIn("Unresolved native process fence", result.stdout, target)
            self.assertEqual(
                (root / "results/controller-fence-unresolved.json").read_text(),
                '{"verified":false}\n',
            )


if __name__ == "__main__":
    unittest.main()
