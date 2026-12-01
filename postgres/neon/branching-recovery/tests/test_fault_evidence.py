"""Projected runtime custody controls; these do not substitute for a Docker fault."""

import copy
import json
import unittest

from storage_evidence import StorageEvidence


def member(role, digit):
    return {
        "id": digit * 64,
        "name": "/neon-" + role + "-1",
        "project": "neon-branching",
        "service": role,
        "root": "/owned/neon",
        "running": True,
        "started": "2026-11-16T00:00:00Z",
        "mounts": [],
    }


def admission(mode="process"):
    target = member("compute" if mode in ("compute", "cache") else "sk0", "a")
    value = {
        "fault_mode": mode,
        "target": target["service"],
        "project": "neon-branching",
        "root": "/owned/neon",
        "selected": target["id"],
        "containers": [target, member("pageserver", "b")],
        "volume": None,
    }
    if mode in ("disk", "cache"):
        target["mounts"] = [
            {
                "name": "neon_" + target["service"],
                "destination": "/data" if mode == "disk" else "/var/db/postgres",
                "writable": True,
            }
        ]
        value["volume"] = {
            "name": target["mounts"][0]["name"],
            "project": "neon-branching",
            "role": target["service"],
            "created": "2026-11-15T00:00:00Z",
            "driver": "local",
        }
    return value


def events():
    return [
        {"at": 1, "first": 100, "count": 10, "stage": "attempt"},
        {"at": 2, "first": 100, "count": 10, "stage": "ack", "flush_lsn": "0/10"},
    ]


class FaultEvidence(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.native = StorageEvidence()

    def check(self, mode, value):
        return self.native.check(mode, **value)

    def test_four_fault_modes_preserve_exact_survivor_and_volume_authority(self):
        for mode in ("process", "disk", "compute", "cache"):
            with self.subTest(mode=mode):
                value = admission(mode)
                result = self.check("fault-admit", value)
                self.assertEqual(result["target"], value["target"])
                self.assertEqual(
                    result["volume"],
                    None if value["volume"] is None else value["volume"]["name"],
                )
                self.assertEqual(set(result["survivors"]), {"b" * 64})

    def test_foreign_checkout_or_service_and_duplicate_members_refuse(self):
        for mutate in (
            lambda v: v["containers"][0].update(root="/other"),
            lambda v: v["containers"][0].update(service="sk1"),
            lambda v: v["containers"].append(copy.deepcopy(v["containers"][1])),
            lambda v: v["containers"][0].update(running=False),
        ):
            value = admission()
            mutate(value)
            with self.assertRaises(RuntimeError):
                self.check("fault-admit", value)

    def test_volume_must_match_exact_mount_role_and_checkout(self):
        for mutate in (
            lambda v: v["volume"].update(role="compute"),
            lambda v: v["volume"].update(project="foreign"),
            lambda v: v["containers"][0]["mounts"][0].update(destination="/elsewhere"),
            lambda v: v["containers"][0]["mounts"][0].update(writable=False),
        ):
            value = admission("disk")
            mutate(value)
            with self.assertRaises(RuntimeError):
                self.check("fault-admit", value)

    def test_survivor_requires_complete_unchanged_native_id_set(self):
        value = admission()
        result = self.check("fault-admit", value)
        request = {
            "expected": result["survivors"],
            "containers": value["containers"][1:],
            "project": value["project"],
            "root": value["root"],
        }
        self.assertTrue(self.check("fault-survivors", request))
        for field, changed in (
            ("started", "new"),
            ("id", "c" * 64),
            ("running", False),
            ("root", "/foreign"),
        ):
            bad = copy.deepcopy(request)
            bad["containers"][0][field] = changed
            with self.assertRaises(RuntimeError):
                self.check("fault-survivors", bad)
        request["containers"] = []
        with self.assertRaises(RuntimeError):
            self.check("fault-survivors", request)

    def test_recovery_distinguishes_retained_container_and_empty_volume(self):
        value = admission("process")
        before = self.check("fault-admit", value)
        self.assertTrue(
            self.check(
                "fault-recovered",
                {
                    "fault_mode": "process",
                    "before": before,
                    "after": {**before, "started": "2026-11-16T00:01:00Z"},
                    "before_volume": None,
                    "after_volume": None,
                },
            )
        )
        changed = {**before, "id": "c" * 64, "started": "2026-11-16T00:01:00Z"}
        with self.assertRaisesRegex(RuntimeError, "replaced its container"):
            self.check(
                "fault-recovered",
                {
                    "fault_mode": "process",
                    "before": before,
                    "after": changed,
                    "before_volume": None,
                    "after_volume": None,
                },
            )
        value = admission("disk")
        before = self.check("fault-admit", value)
        after = {**before, "id": "c" * 64, "started": "2026-11-16T00:01:00Z"}
        request = {
            "fault_mode": "disk",
            "before": before,
            "after": after,
            "before_volume": value["volume"],
            "after_volume": {**value["volume"], "created": "2026-11-16T00:01:00Z"},
        }
        self.assertTrue(self.check("fault-recovered", request))
        request["after_volume"] = value["volume"]
        with self.assertRaisesRegex(RuntimeError, "new container and volume"):
            self.check("fault-recovered", request)

    def test_target_restart_changes_prefault_proof_and_recovery_requires_new_start(
        self,
    ):
        value = admission()
        before = self.check("fault-admit", value)
        value["containers"][0]["started"] = "2026-11-16T00:00:01Z"
        prefault = self.check("fault-admit", value)
        self.assertNotEqual(before, prefault)
        self.assertEqual(prefault["started"], value["containers"][0]["started"])
        with self.assertRaisesRegex(RuntimeError, "new target process"):
            self.check(
                "fault-recovered",
                {
                    "fault_mode": "process",
                    "before": before,
                    "after": before,
                    "before_volume": None,
                    "after_volume": None,
                },
            )

    def journal(self, rows, tail="", complete=True, after=0):
        return self.check(
            "fault-journal",
            {
                "journal": "".join(json.dumps(row) + "\n" for row in rows) + tail,
                "complete": complete,
                "after": after,
            },
        )

    def test_progress_uses_matching_ack_outcomes_and_complete_frames(self):
        self.assertEqual(
            self.journal(events(), tail="{", complete=False)["progress"], 1
        )
        self.assertEqual(self.journal(events(), after=2)["progress"], 0)
        with self.assertRaises(RuntimeError):
            self.journal(events(), tail="{")
        with self.assertRaises(RuntimeError):
            self.journal(events(), tail="\x00")

    def test_missing_duplicate_mismatched_and_overlapping_outcomes_refuse(self):
        for rows in (
            events()[:1],
            events()[1:],
            events() * 2,
            [events()[0], {**events()[1], "count": 9}],
            [*events(), {**events()[0], "first": 105, "at": 3}],
        ):
            with self.assertRaises(RuntimeError):
                self.journal(rows)

    def test_ambiguous_outcome_remains_ambiguous_not_ack(self):
        result = self.journal(
            [events()[0], {**events()[1], "stage": "ambiguous", "flush_lsn": ""}]
        )
        self.assertEqual(
            result, {"acknowledged_rows": 0, "ambiguous_batches": 1, "progress": 0}
        )


class FaultTransport(unittest.TestCase):
    def test_foreign_working_directory_refuses_before_load_or_mutation(self):
        import os
        from pathlib import Path
        import runpy
        import subprocess
        import sys
        import tempfile
        from types import SimpleNamespace
        from unittest.mock import patch
        import storage_evidence

        script = Path(storage_evidence.__file__).with_name("fault.py")
        calls = []
        real_run = subprocess.run
        real_open = Path.open

        def controlled_open(path, *args, **kwargs):
            if "-custody-" in path.name:
                return tempfile.TemporaryFile(mode="w+")
            return real_open(path, *args, **kwargs)

        good = admission()
        raw = []
        for value in good["containers"]:
            raw.append(
                {
                    "Id": value["id"],
                    "Name": value["name"],
                    "Config": {
                        "Labels": {
                            "com.docker.compose.project": value["project"],
                            "com.docker.compose.service": value["service"],
                            "com.docker.compose.project.working_dir": "/another-checkout",
                        }
                    },
                    "State": {"Running": True, "StartedAt": value["started"]},
                    "Mounts": [],
                }
            )

        def transport(argv, **kwargs):
            if argv[0] == storage_evidence.BINARY:
                return real_run(argv, **kwargs)
            calls.append(argv)
            if "ps" in argv:
                answer = "a" * 64 if argv[-1] == "sk0" else "a" * 64 + "\n" + "b" * 64
            elif argv[:2] == ["docker", "inspect"]:
                answer = json.dumps(raw)
            else:
                raise AssertionError(
                    "mutation or workload before custody admission: " + str(argv)
                )
            return SimpleNamespace(stdout=answer, returncode=0)

        with patch.object(sys, "argv", [str(script), "process"]), patch.dict(
            os.environ, {"COMPOSE_PROJECT_NAME": "neon-branching"}
        ), patch(
            "production_observations.require_reporter", return_value="pin"
        ), patch.object(
            storage_evidence, "StorageEvidence", return_value=StorageEvidence()
        ), patch.object(
            subprocess, "run", side_effect=transport
        ), patch.object(
            Path, "open", controlled_open
        ), self.assertRaisesRegex(
            RuntimeError, "foreign"
        ):
            runpy.run_path(str(script), run_name="__main__")
        self.assertTrue(calls)
        self.assertFalse(
            any("kill" in call or "rm" in call or "up" in call for call in calls)
        )


class FaultCleanupAndPin(unittest.TestCase):
    def test_reader_close_failure_does_not_skip_writer_drain_or_mask_fault(self):
        import ast
        from pathlib import Path
        import subprocess
        import tempfile
        from unittest.mock import Mock
        import storage_evidence

        script = Path(storage_evidence.__file__).with_name("fault.py")
        function = next(
            node
            for node in ast.parse(script.read_text()).body
            if isinstance(node, ast.FunctionDef) and node.name == "cleanup"
        )
        with tempfile.TemporaryDirectory() as temporary:
            primary = RuntimeError("original fault")
            writer = Mock()
            writer.poll.return_value = None
            observer = Mock()
            observer.close.side_effect = RuntimeError("reader close")
            logger = Mock()
            transport = Mock()
            namespace = dict(
                observer=observer,
                load=writer,
                log=logger,
                root=Path(temporary).resolve(),
                case="case",
                load_name="writer",
                compose=["docker", "compose"],
                target="sk0",
                subprocess=Mock(
                    run=transport,
                    STDOUT=subprocess.STDOUT,
                    TimeoutExpired=subprocess.TimeoutExpired,
                ),
            )
            exec(
                compile(
                    ast.Module(body=[function], type_ignores=[]), str(script), "exec"
                ),
                namespace,
            )
            namespace["cleanup"](primary)
            writer.wait.assert_called_once_with(timeout=30)
            logger.close.assert_called_once()
            transport.assert_called_once()
            self.assertIn("reader close", primary.__notes__[0])
            with self.assertRaisesRegex(RuntimeError, "reader close"):
                namespace["cleanup"](None)

    def test_progress_cut_is_after_the_successful_kill(self):
        import ast
        from pathlib import Path
        from types import SimpleNamespace
        import storage_evidence

        source = Path(storage_evidence.__file__).with_name("fault.py")
        body = next(
            n.body for n in ast.parse(source.read_text()).body if isinstance(n, ast.Try)
        )
        start = next(
            i
            for i, n in enumerate(body)
            if isinstance(n, ast.Assign)
            and any(isinstance(t, ast.Name) and t.id == "began" for t in n.targets)
        )
        end = next(
            i
            for i, n in enumerate(body)
            if isinstance(n, ast.Expr)
            and isinstance(n.value, ast.Call)
            and isinstance(n.value.func, ast.Attribute)
            and n.value.func.attr == "sleep"
        )
        clock = [10]
        order = []

        def custody(*args, **kwargs):
            order.append("custody")
            clock[0] = 50
            return {"id": "a" * 64}, None

        def kill(*args, **kwargs):
            self.assertEqual(args, ("docker", "kill", "--signal", "SIGKILL", "a" * 64))
            order.append("kill")
            clock[0] = 100

        namespace = dict(
            time=SimpleNamespace(
                monotonic=lambda: 0,
                time=lambda: clock[0],
                sleep=lambda seconds: order.append("hold"),
            ),
            custody=custody,
            admission={"id": "a" * 64},
            volume_identity=None,
            mode="process",
            container="a" * 64,
            run=kill,
        )
        exec(
            compile(
                ast.Module(body=body[start : end + 1], type_ignores=[]),
                str(source),
                "exec",
            ),
            namespace,
        )
        self.assertEqual(order, ["custody", "kill", "hold"])
        self.assertEqual(namespace["injected"], 100)
        rows = []
        for i in range(3):
            rows.extend(
                [
                    {**events_row, "first": 100 + 10 * i, "at": 60 + i * 2 + j}
                    for j, events_row in enumerate(events())
                ]
            )
        result = StorageEvidence().check(
            "fault-journal",
            journal="".join(json.dumps(row) + "\n" for row in rows),
            after=namespace["injected"],
            complete=True,
        )
        self.assertEqual(result["progress"], 0)

    def test_changed_source_refuses_direct_fault_before_docker(self):
        from pathlib import Path
        import os
        import runpy
        import subprocess
        import sys
        import tempfile
        from unittest.mock import patch
        import storage_evidence

        script = Path(storage_evidence.__file__).with_name("fault.py")
        real_run = subprocess.run

        def native_only(argv, **kwargs):
            self.assertEqual(argv[0], storage_evidence.BINARY)
            return real_run(argv, **kwargs)

        with tempfile.TemporaryDirectory() as temporary:
            source = Path(temporary).resolve()
            for name in storage_evidence.SOURCE_INPUTS:
                target = source / name
                target.parent.mkdir(parents=True, exist_ok=True)
                target.write_bytes((storage_evidence.SOURCE / name).read_bytes())
            with (source / "src/fault.rs").open("a") as output:
                output.write("\n// changed policy source\n")
            with patch.object(storage_evidence, "SOURCE", source), patch.object(
                sys, "argv", [str(script), "process"]
            ), patch.dict(
                os.environ, {"COMPOSE_PROJECT_NAME": "neon-branching"}
            ), patch(
                "production_observations.require_reporter", return_value="pin"
            ), patch.object(
                subprocess, "run", side_effect=native_only
            ), self.assertRaisesRegex(
                RuntimeError, "refresh changed sources"
            ):
                runpy.run_path(str(script), run_name="__main__")


if __name__ == "__main__":
    unittest.main()
