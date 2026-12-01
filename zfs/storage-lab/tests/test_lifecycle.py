"""Reject cleanup without preserved native storage and verified ownership evidence."""

import json
from pathlib import Path
import tempfile
import unittest
from unittest.mock import patch

import run


class ObserverImageTests(unittest.TestCase):
    def test_requires_owned_image_built_from_exact_observer_sources(self):
        digest = run.observer_source_digest()
        runtime = run.runtime_source_digest()
        for owner, source, packaged, expected in [
            (run.PROJECT, digest, runtime, "sha256:local"),
            (run.PROJECT, digest, None, None),
            (run.PROJECT, digest, "old Python", None),
            (run.PROJECT, None, runtime, None),
            (run.PROJECT, "old", runtime, None),
            ("another-example", digest, runtime, None),
        ]:
            with self.subTest(owner=owner, source=source):
                image = {
                    "Id": "sha256:local",
                    "Config": {
                        "Labels": {
                            "org.examples.owner": owner,
                            "org.examples.zfs-observer-source": source,
                            "org.examples.zfs-runtime-source": packaged,
                        }
                    },
                }
                with patch.object(
                    run, "docker", return_value=json.dumps([image])
                ) as inspect:
                    if expected is None:
                        with self.assertRaisesRegex(RuntimeError, "run make build"):
                            run.observer_image()
                    else:
                        self.assertEqual(run.observer_image(), expected)
                    inspect.assert_called_once_with("image", "inspect", run.IMAGE)

    def test_each_packaged_python_change_refuses_while_rust_digest_stays_identical(
        self,
    ):
        observer = run.observer_source_digest()
        with tempfile.TemporaryDirectory() as temporary:
            files = [
                Path(temporary).resolve() / name
                for name in ("evidence.py", "lab.py", "boot.py")
            ]
            for file in files:
                file.write_bytes(b"original")
            with patch.object(run, "RUNTIME_SOURCES", (*run.OBSERVER_SOURCES, *files)):
                runtime = run.runtime_source_digest()
                image = {
                    "Id": "sha256:local",
                    "Config": {
                        "Labels": {
                            "org.examples.owner": run.PROJECT,
                            "org.examples.zfs-observer-source": observer,
                            "org.examples.zfs-runtime-source": runtime,
                        }
                    },
                }
                with patch.object(run, "docker", return_value=json.dumps([image])):
                    self.assertEqual(run.observer_image(), "sha256:local")
                    for file in files:
                        file.write_bytes(b"fixed Python")
                        self.assertEqual(run.observer_source_digest(), observer)
                        with self.assertRaisesRegex(RuntimeError, "run make build"):
                            run.observer_image()
                        file.write_bytes(b"original")


class CleanupTests(unittest.TestCase):
    def test_stopped_storage_must_be_archived_before_deletion(self):
        with (
            patch.object(
                run, "inventory", return_value=[{"State": {"Running": False}}]
            ),
            patch.object(run.subprocess, "run") as execute,
        ):
            with self.assertRaisesRegex(RuntimeError, "start its guests"):
                run.execute(["docker-down"], Path("unused"))
            execute.assert_not_called()

    def test_unreachable_volume_owner_preserves_its_storage(self):
        with (
            patch.object(run, "inventory", return_value=[]),
            patch.object(run, "docker", return_value="owned-volume"),
            patch.object(run.subprocess, "run") as execute,
        ):
            with self.assertRaisesRegex(RuntimeError, "no reachable owner"):
                run.execute(["docker-down"], Path("unused"))
            execute.assert_not_called()

    def test_stale_python_image_cannot_archive_or_delete_reachable_storage(self):
        image = {
            "Id": "sha256:old-wrapper",
            "Config": {
                "Labels": {
                    "org.examples.owner": run.PROJECT,
                    "org.examples.zfs-observer-source": run.observer_source_digest(),
                    "org.examples.zfs-runtime-source": "previous vulnerable Python",
                }
            },
        }
        with (
            patch.object(run, "inventory", return_value=[{"State": {"Running": True}}]),
            patch.object(run, "docker", return_value=json.dumps([image])) as docker,
            patch.object(run.subprocess, "run") as execute,
        ):
            with self.assertRaisesRegex(RuntimeError, "run make build"):
                run.execute(["docker-down"], Path("unused"))
        execute.assert_not_called()
        docker.assert_called_once_with("image", "inspect", run.IMAGE)

    def test_empty_idempotent_teardown_does_not_require_any_image(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary).resolve()
            with (
                patch.object(run, "ROOT", root),
                patch.object(run, "inventory", return_value=[]),
                patch.object(run, "docker", return_value=""),
                patch.object(
                    run, "observer_image", side_effect=RuntimeError("image unavailable")
                ) as image,
                patch.object(run.subprocess, "run") as execute,
            ):
                execute.return_value.returncode = 0
                self.assertEqual(run.execute(["docker-down"], root).returncode, 0)
            image.assert_not_called()
            self.assertEqual(execute.call_count, 1)
            self.assertNotIn("archive-pools", execute.call_args.args[0])

    def test_matching_image_archives_before_reachable_storage_removal(self):
        image = {
            "Id": "sha256:current",
            "Config": {
                "Labels": {
                    "org.examples.owner": run.PROJECT,
                    "org.examples.zfs-observer-source": run.observer_source_digest(),
                    "org.examples.zfs-runtime-source": run.runtime_source_digest(),
                }
            },
        }

        def docker(*args):
            return json.dumps([image]) if args[:2] == ("image", "inspect") else ""

        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary).resolve()
            with (
                patch.object(run, "ROOT", root),
                patch.object(
                    run, "inventory", side_effect=[[{"State": {"Running": True}}], []]
                ),
                patch.object(run, "docker", side_effect=docker),
                patch.object(run.subprocess, "run") as execute,
            ):
                execute.return_value.returncode = 0
                self.assertEqual(run.execute(["docker-down"], root).returncode, 0)
            calls = [call.args[0] for call in execute.call_args_list]
            self.assertEqual(
                calls[0],
                ["docker", "compose", "run", "--rm", "runner", "archive-pools"],
            )
            self.assertEqual(calls[1][2], "--profile")
            self.assertIn("--volumes", calls[1])

    def test_zero_teardown_exit_does_not_hide_remaining_resource(self):
        with tempfile.TemporaryDirectory() as directory:

            def docker(*args):
                if args[0] == "volume":
                    docker.calls += 1
                    return "" if docker.calls == 1 else "owned-volume"
                return ""

            docker.calls = 0
            with (
                patch.object(run, "inventory", return_value=[]),
                patch.object(run, "docker", side_effect=docker),
                patch.object(run.subprocess, "run") as execute,
            ):
                execute.return_value.returncode = 0
                with self.assertRaisesRegex(RuntimeError, "resources remain"):
                    run.execute(["docker-down"], Path(directory))
            self.assertTrue((Path(directory) / "teardown-verification.json").exists())


if __name__ == "__main__":
    unittest.main()
