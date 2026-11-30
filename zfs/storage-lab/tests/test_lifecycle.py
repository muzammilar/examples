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
        for owner, source, expected in [
            (run.PROJECT, digest, "sha256:local"),
            (run.PROJECT, None, None),
            (run.PROJECT, "old", None),
            ("another-example", digest, None),
        ]:
            with self.subTest(owner=owner, source=source):
                image = {
                    "Id": "sha256:local",
                    "Config": {
                        "Labels": {
                            "org.examples.owner": owner,
                            "org.examples.zfs-observer-source": source,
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
