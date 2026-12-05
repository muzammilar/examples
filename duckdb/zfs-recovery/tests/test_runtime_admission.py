"""Offline admission controls; these observations do not prove a live lab."""

from copy import deepcopy
import json
import os
from pathlib import Path
import unittest
from tempfile import TemporaryDirectory
from unittest.mock import patch

import production


class RuntimeAdmissionTests(unittest.TestCase):
    def check(self, mode, **request):
        return production.runtime_admission(mode, **request)

    def cleanup_compose(self):
        project = production.PROJECT
        return {
            "name": project,
            "volumes": {
                role: {"name": project + "_" + role}
                for role in ("primary", "standby")
            },
            "services": {
                role: {"volumes": [
                    {"type": "volume", "source": role, "target": "/state"},
                ]}
                for role in ("primary", "standby")
            },
            "networks": {"default": {"name": project + "_default"}},
        }

    def test_cleanup_checks_ownership_without_requiring_a_boot_profile(self):
        compose = self.cleanup_compose()
        project = production.PROJECT
        for target in ("python-runtime", "native-runtime"):
            for guest in compose["services"].values():
                guest["build"] = {"target": target}
            self.assertIsNone(self.check("cleanup-compose", project=project, compose=compose))

        wrong_project = deepcopy(compose)
        wrong_project["name"] = "another-project"
        wrong_volume = deepcopy(compose)
        wrong_volume["volumes"]["standby"]["name"] = "foreign"
        external = deepcopy(compose)
        external["volumes"]["primary"]["external"] = True
        extra_volume = deepcopy(compose)
        extra_volume["volumes"]["extra"] = {"name": "foreign"}
        swapped_mount = deepcopy(compose)
        swapped_mount["services"]["primary"]["volumes"][0]["source"] = "standby"
        duplicate_mount = deepcopy(compose)
        mounts = duplicate_mount["services"]["primary"]["volumes"]
        mounts.extend(mounts[:1])
        wrong_network = deepcopy(compose)
        wrong_network["networks"]["default"]["name"] = "foreign"
        for bad, reason in (
            (wrong_project, "example's Compose project"),
            (wrong_volume, "unowned Compose fixture volume"),
            (external, "unowned Compose fixture volume"),
            (extra_volume, "only the two fixture volumes"),
            (swapped_mount, "unowned guest state mount"),
            (duplicate_mount, "one guest state mount"),
            (wrong_network, "unowned Compose fixture network"),
        ):
            with self.subTest(reason=reason), self.assertRaisesRegex(RuntimeError, reason):
                self.check("cleanup-compose", project=project, compose=bad)

    def test_cleanup_rejects_foreign_project_before_enumerating_resources(self):
        compose = self.cleanup_compose()
        compose["name"] = "another-project"
        native_run = production.run
        expected = [
            "docker", "compose", "--env-file", "/dev/null",
            "--project-name", production.PROJECT,
            "--project-directory", str(production.ROOT),
            *(argument for path in production.COMPOSE_FILES for argument in ("--file", path)),
            "--profile", "tools",
            "config", "--format", "json",
        ]

        def run(argv, *args, **kwargs):
            if argv[0] == "docker":
                self.assertEqual(argv, expected)
                return json.dumps(compose)
            return native_run(argv, *args, **kwargs)

        for guard in (production.down_preflight, production.teardown_guard):
            with self.subTest(guard=guard.__name__), patch.object(production, "run", side_effect=run):
                with patch.dict(production.os.environ, {"COMPOSE_PROJECT_NAME": production.PROJECT}):
                    with self.assertRaisesRegex(RuntimeError, "example's Compose project"):
                        guard()
            with patch.object(production, "run") as command:
                with patch.dict(production.os.environ, {"COMPOSE_PROJECT_NAME": "another-project"}):
                    with self.assertRaisesRegex(RuntimeError, "example's Compose project"):
                        guard()
                command.assert_not_called()

    def test_down_refuses_guest_from_another_checkout(self):
        compose = self.cleanup_compose()
        native_run = production.run

        def run(argv, *args, **kwargs):
            if argv[0] != "docker":
                return native_run(argv, *args, **kwargs)
            if argv == production.COMPOSE + ["config", "--format", "json"]:
                return json.dumps(compose)
            if argv == production.COMPOSE + ["ps", "--all", "--quiet", "primary", "standby"]:
                return "guest-id"
            self.assertEqual(argv, ["docker", "inspect", "guest-id"])
            return json.dumps([{"Config": {"Labels": {
                "com.docker.compose.project": production.PROJECT,
                "com.docker.compose.project.working_dir": str(production.ROOT.parent),
            }}}])

        with patch.object(production, "run", side_effect=run):
            with self.assertRaisesRegex(RuntimeError, "does not belong to this example"):
                production.down_preflight()

    def test_volume_projection_is_exact_and_roles_are_unique(self):
        rows = []
        for role in ("primary", "standby"):
            name = production.PROJECT + "_" + role
            rows.append({
                "Name": name,
                "CreatedAt": "2026-11-22T06:00:59Z",
                "Mountpoint": "/var/lib/docker/volumes/" + name + "/_data",
                "Labels": {
                    "com.docker.compose.project": production.PROJECT,
                    "com.docker.compose.volume": role,
                },
            })
        expected = {
            row["Labels"]["com.docker.compose.volume"]: {
                key: row[key] for key in ("Name", "CreatedAt", "Mountpoint")
            }
            for row in rows
        }
        self.assertEqual(
            self.check("volumes", project=production.PROJECT, volumes=rows),
            expected,
        )
        for bad in (rows[:1], rows + rows[:1], [rows[0], rows[0]]):
            with self.assertRaises(RuntimeError):
                self.check("volumes", project=production.PROJECT, volumes=bad)
        for key, value in (
            ("Name", "foreign"), ("CreatedAt", False), ("Mountpoint", "")
        ):
            wrong = deepcopy(rows)
            wrong[0][key] = value
            with self.assertRaises(RuntimeError):
                self.check("volumes", project=production.PROJECT, volumes=wrong)

    def test_explicit_boot_entrypoint_overrides_build_target(self):
        for entrypoint in (
            ["python3", "/opt/lab/boot.py"],
            ["/opt/lab/ducklab-vm-boot", "--run"],
        ):
            compose = {
                "name": production.PROJECT,
                "services": {
                    role: {
                        "build": {"target": "unknown"},
                        "entrypoint": entrypoint,
                    }
                    for role in ("primary", "standby")
                },
            }
            owner = {"Config": {
                "Labels": {"com.docker.compose.service": "primary"},
                "Entrypoint": entrypoint,
            }}
            request = dict(
                project=production.PROJECT, compose=compose, containers=[owner]
            )
            self.assertIsNone(self.check("boot-profile", **request))
            owner["Config"]["Entrypoint"] = []
            with self.assertRaisesRegex(RuntimeError, "explicit handoff"):
                self.check("boot-profile", **request)

    def test_owner_path_and_project_match_before_returning_raw_fields(self):
        value = {
            "Config": {"Labels": {
                "com.docker.compose.project": production.PROJECT,
                "com.docker.compose.project.working_dir": str(production.ROOT),
            }},
            "Id": "observed-id",
            "unrelated": {"preserved": 42},
        }
        request = dict(
            project=production.PROJECT,
            root=str(production.ROOT),
            cwd=str(Path.cwd()),
        )
        self.assertEqual(
            self.check("owned-container", container=value, **request), value
        )
        for key, changed in (
            ("com.docker.compose.project", "foreign"),
            ("com.docker.compose.project.working_dir", "/foreign"),
            ("com.docker.compose.project.working_dir", ""),
        ):
            wrong = deepcopy(value)
            wrong["Config"]["Labels"][key] = changed
            with self.assertRaises(RuntimeError):
                self.check("owned-container", container=wrong, **request)

    def test_archive_lookup_and_launch_keep_exact_raw_identity(self):
        request = dict(
            ids=["observed-id"], name="archive-unique",
            service="archive-controller", image="sha256:observed-image",
        )
        value = {
            "Id": request["ids"][0], "Name": "/" + request["name"],
            "Image": request["image"],
            "Config": {"Labels": {
                "com.docker.compose.service": request["service"],
            }},
        }
        self.assertEqual(self.check("launch", container=value, **request), value)
        self.assertIsNone(self.check("launch", **(request | {"ids": []})))
        with self.assertRaisesRegex(RuntimeError, "ambiguous"):
            self.check("launch", **(request | {"ids": ["a", "b"]}))
        for key in ("Id", "Name", "Image"):
            wrong = deepcopy(value)
            wrong[key] = "replacement"
            with self.assertRaisesRegex(RuntimeError, "registered launch"):
                self.check("launch", container=wrong, **request)
        self.assertEqual(
            self.check("launch", container=value, **(request | {"image": None})),
            value,
        )

    def test_missing_native_tool_blocks_profile_before_owner_lookup(self):
        compose = {"name": production.PROJECT, "services": {}}
        with (
            patch.object(production, "run", return_value=json.dumps(compose)) as run,
            patch.object(
                production, "native_audit_binary",
                side_effect=RuntimeError("missing native checker"),
            ),
        ):
            with self.assertRaisesRegex(RuntimeError, "missing native checker"):
                production.boot_profile_check()
            run.assert_called_once()


class KeyPathTests(unittest.TestCase):
    def test_absent_state_and_private_regular_keys_are_allowed(self):
        with TemporaryDirectory() as temporary:
            root = Path(temporary).resolve()
            with patch.object(production, "ROOT", root):
                production.key_path_check()
                self.assertFalse((root / "state").exists())
                keys = root / "state/ssh"
                keys.mkdir(parents=True)
                for name in ("id_ed25519", "id_ed25519.pub"):
                    (keys / name).write_text("owned key")
                production.key_path_check()

    def test_linked_directory_blocks_commands_without_touching_foreign_keys(self):
        for linked in ("state", "state/ssh"):
            with self.subTest(linked=linked), TemporaryDirectory() as temporary:
                base = Path(temporary).resolve()
                root = base / "example"
                root.mkdir()
                foreign = base / "foreign"
                foreign.mkdir()
                marker = foreign / "id_ed25519"
                marker.write_text("foreign key")
                link = root / linked
                link.parent.mkdir(parents=True, exist_ok=True)
                link.symlink_to(foreign, target_is_directory=True)
                with patch.object(production, "ROOT", root), patch.object(
                    production, "run"
                ) as command:
                    for guard in (
                        production.key_path_check,
                        production.boot_profile_check,
                        production.down_preflight,
                        production.teardown_guard,
                    ):
                        with self.subTest(guard=guard.__name__), self.assertRaisesRegex(
                            RuntimeError, "key ancestry"
                        ):
                            guard()
                    command.assert_not_called()
                self.assertEqual(marker.read_text(), "foreign key")

    def test_linked_and_nonregular_key_leaves_are_rejected(self):
        for name in ("id_ed25519", "id_ed25519.pub"):
            for kind in ("dangling", "symlink", "hardlink", "directory", "fifo"):
                with self.subTest(
                    name=name, kind=kind
                ), TemporaryDirectory() as temporary:
                    root = Path(temporary).resolve()
                    keys = root / "state/ssh"
                    keys.mkdir(parents=True)
                    foreign = root / "foreign"
                    foreign.write_text("foreign key")
                    leaf = keys / name
                    if kind == "dangling":
                        leaf.symlink_to(root / "missing")
                    elif kind == "symlink":
                        leaf.symlink_to(foreign)
                    elif kind == "hardlink":
                        os.link(foreign, leaf)
                    elif kind == "directory":
                        leaf.mkdir()
                    else:
                        os.mkfifo(leaf)
                    with patch.object(production, "ROOT", root), self.assertRaisesRegex(
                        RuntimeError, "lab key"
                    ):
                        production.key_path_check()
                    self.assertEqual(foreign.read_text(), "foreign key")


class HistoryImageAdmissionTests(unittest.TestCase):
    def test_python_mode_does_not_add_a_runtime_probe(self):
        with patch.dict(
            production.os.environ, {"HISTORY_RUNTIME": "python"}
        ), patch.object(production, "run") as run:
            production.history_image_preflight()
            run.assert_not_called()

    def test_optional_mode_requires_current_image_source_before_any_guest_action(self):
        import hashlib

        receipt = {
            "mode": "cpp",
            "source_sha256": production.audit_source_sha256(),
            "adapter_sha256": hashlib.sha256(
                (production.ROOT / "app/history_native.py").read_bytes()
            ).hexdigest(),
        }
        with patch.dict(
            production.os.environ, {"HISTORY_RUNTIME": "cpp"}
        ), patch.object(production, "run", return_value=json.dumps(receipt)) as run:
            production.history_image_preflight("archive-controller", "sha256:pinned")
            command = run.call_args.args[0]
            self.assertEqual(command[: len(production.COMPOSE)], production.COMPOSE)
            self.assertEqual(
                command[len(production.COMPOSE) : len(production.COMPOSE) + 8],
                [
                    "run",
                    "--rm",
                    "--pull",
                    "never",
                    "--entrypoint",
                    "/opt/venv/bin/python",
                    "archive-controller",
                    "-c",
                ],
            )
            self.assertEqual(
                run.call_args.kwargs["env"]["DUCKLAB_ARCHIVE_IMAGE_REF"],
                "sha256:pinned",
            )
            self.assertIn("history.runtime_proof()", command[-1])
        receipt["source_sha256"] = "0" * 64
        with patch.dict(
            production.os.environ, {"HISTORY_RUNTIME": "cpp"}
        ), patch.object(production, "run", return_value=json.dumps(receipt)) as run:
            for action in (production.crash, production.history_image_preflight, production.full_test):
                with self.subTest(action=action.__name__), self.assertRaisesRegex(
                    RuntimeError, "tools image"
                ):
                    action()
            self.assertEqual(run.call_count, 3)
