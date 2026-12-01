import json
from pathlib import Path
import tempfile
import unittest
from unittest.mock import patch

import enrichment_lab as lab
import enrichment_lifecycle as lifecycle


class LifecycleTests(unittest.TestCase):
    def test_leftover_owned_network_blocks_closed_fixture(self):
        with self.assertRaisesRegex(RuntimeError, "resources remain"):
            lifecycle.assert_absent(
                {
                    "containers": [],
                    "volumes": [],
                    "networks": [
                        {"Labels": {"com.docker.compose.project": lab.PROJECT}}
                    ],
                }
            )

    def test_jvm_sigterm_requires_native_completion_and_never_accepts_sigkill(self):
        row = self.stop_row("connect-1")
        marker = "2026-11-21T00:00:04,000 INFO || Kafka Connect stopped   [org.apache.kafka.connect.runtime.Connect]\n"
        self.assertTrue(self.shutdown(row, marker))
        self.assertFalse(self.shutdown(row, "shutdown started"))
        self.assertFalse(
            self.shutdown(row, marker.replace("Kafka Connect", "not Kafka Connect"))
        )
        row["State"]["ExitCode"] = 137
        self.assertFalse(self.shutdown(row, marker))
        row["State"].update(ExitCode=143, OOMKilled=True)
        self.assertFalse(self.shutdown(row, marker))

    def test_kraft_shutdown_checks_the_actual_role_and_node(self):
        for role, marker in (
            (
                "kafka-broker-2",
                "[BrokerServer id=5] shut down completed (kafka.server.BrokerServer)",
            ),
            (
                "kafka-controller-2",
                "App info kafka.server for 2 unregistered (org.apache.kafka.common.utils.AppInfoParser)",
            ),
        ):
            with self.subTest(role=role):
                row = self.stop_row(role)
                line = "[2026-11-21 00:00:04,000] INFO " + marker + "\n"
                self.assertTrue(self.shutdown(row, line))
                self.assertFalse(self.shutdown(row, "shutting down"))
                self.assertFalse(
                    self.shutdown(
                        row, line.replace("id=5", "id=4").replace("for 2", "for 1")
                    )
                )
                self.assertFalse(self.shutdown(row, line.rstrip("\n")))
                self.assertFalse(self.shutdown(row, line.replace("INFO ", "INFO")))
                self.assertFalse(self.shutdown(row, line.replace("2026-", "xxxx-")))
                self.assertFalse(
                    self.shutdown(row, line, daemon_time="2026-11-21T00:00:00Z")
                )

    def test_shutdown_rejects_mismatched_process_incarnations(self):
        row = self.stop_row("processor", exit_code=0)
        for field, value in (
            ("StartedAt", "2026-11-21T00:00:02Z"),
            ("FinishedAt", "2026-11-21T00:00:00Z"),
            ("FinishedAt", "2026-11-31T00:00:05Z"),
            ("Restarting", True),
            ("Paused", True),
            ("Pid", 999),
        ):
            with self.subTest(field=field):
                changed = self.stop_row("processor", exit_code=0)
                changed["State"][field] = value
                self.assertFalse(self.shutdown(changed, "", previous=row))
        changed = self.stop_row("processor", exit_code=0)
        changed["Id"] = "b" * 64
        self.assertFalse(self.shutdown(changed, "", previous=row))
        changed = self.stop_row("processor", exit_code=0)
        changed["RestartCount"] += 1
        self.assertFalse(self.shutdown(changed, "", previous=row))
        self.assertFalse(
            self.shutdown(self.stop_row("another-service", exit_code=0), "")
        )
        self.assertTrue(self.shutdown(row, ""))

    def test_stop_retains_raw_log_when_container_changes_during_capture(self):
        row = self.stop_row("processor", exit_code=0)
        replaced = row | {"Id": "b" * 64}
        with (
            tempfile.TemporaryDirectory() as directory,
            patch.object(
                lifecycle.retained_history,
                "require_reporter",
                return_value=("source", "binary"),
            ),
            patch.object(lab, "inspect", side_effect=[row, replaced]),
            patch.object(
                lifecycle.subprocess, "check_output", return_value=b"raw bytes\r"
            ),
            patch.object(lifecycle, "clean_shutdown") as proof,
        ):
            destination = Path(directory) / "stopped.json"
            with self.assertRaisesRegex(
                RuntimeError, "changed during shutdown log capture"
            ):
                lifecycle.stop_process([row], destination)
            self.assertEqual(json.loads(destination.read_text()), [row])
            self.assertEqual(
                destination.with_name("stopped-aaaaaaaaaaaa.log").read_bytes(),
                b"raw bytes\r",
            )
            proof.assert_not_called()

    def stop_row(self, role, *, exit_code=143):
        row = self.row(role=role)
        row["Id"] = "a" * 64
        row["RestartCount"] = 0
        row["State"].update(
            OOMKilled=False,
            Restarting=False,
            Paused=False,
            Dead=False,
            Pid=0,
            Status="exited",
            Error="",
            ExitCode=exit_code,
            StartedAt="2026-11-21T00:00:01Z",
            FinishedAt="2026-11-21T00:00:05Z",
        )
        return row

    def shutdown(self, row, log, *, previous=None, daemon_time="2026-11-21T00:00:04Z"):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory).resolve()
            path = root / "process.log"
            path.write_text(
                "".join(
                    daemon_time + " " + line for line in log.splitlines(keepends=True)
                )
            )
            with patch.object(lab, "STATE", root):
                return lifecycle.clean_shutdown(previous or row, row, path)

    def test_reapply_build_skips_only_matching_sources_and_image_ids(self):
        with (
            tempfile.TemporaryDirectory() as temp,
            patch.object(lab, "ROOT", Path(temp).resolve()),
            patch.object(lab, "STATE", Path(temp).resolve() / "results"),
            patch.object(lifecycle.prepare_workload, "main"),
            patch.object(lab, "compose") as compose,
        ):
            source = lab.ROOT / ".build/enrichment/producer/main.cpp"
            source.parent.mkdir(parents=True)
            source.write_text("first version")
            processor = lab.ROOT / "processor"
            processor.mkdir()
            (lab.ROOT / "docker-compose.yml").write_text("services: {}\n")
            tags = (
                lab.PROJECT + "-processor:latest",
                "kafka-enrichment-witness-producer:dev",
                "kafka-enrichment-observer:dev",
            )
            images = {
                tag: "sha256:" + str(index) * 64 for index, tag in enumerate(tags)
            }

            change_during_listing = False

            def call(args, **_kwargs):
                if args[0] == "git":
                    return ""
                if args[1:3] == ["image", "ls"]:
                    if change_during_listing:
                        source.write_text("during listing")
                    return "\n".join(f"{tag} {id}" for tag, id in images.items())
                return json.dumps(
                    [
                        {
                            "Id": images[args[-1]],
                            "Config": {"Labels": {"lab.example.system": lab.PROJECT}},
                        }
                    ]
                )

            with patch.object(lab, "call", side_effect=call):
                lifecycle.build_workloads()
                lifecycle.build_workloads()
                self.assertEqual(compose.call_count, 1)
                receipt_path = lab.STATE / "build.json"
                partial = json.loads(receipt_path.read_text())
                del partial["images"][tags[1]]
                receipt_path.write_text(json.dumps(partial))
                lifecycle.build_workloads()
                self.assertEqual(compose.call_count, 2)
                source.write_text("changed version")
                lifecycle.build_workloads()
                self.assertEqual(compose.call_count, 3)
                self.assertEqual(json.loads(receipt_path.read_text())["images"], images)
                (processor / "extra.go").write_text("package processor\n")
                lifecycle.build_workloads()
                self.assertEqual(compose.call_count, 4)
                definitions = lab.ROOT / ".dockerignore"
                definitions.write_text("results\n")
                lifecycle.build_workloads()
                self.assertEqual(compose.call_count, 5)
                legacy = json.loads(receipt_path.read_text())
                del legacy["build_definitions_sha256"]
                receipt_path.write_text(json.dumps(legacy))
                lifecycle.build_workloads()
                self.assertEqual(compose.call_count, 6)
                saved = receipt_path.read_bytes()
                change_during_listing = True
                with self.assertRaisesRegex(RuntimeError, "checking image reuse"):
                    lifecycle.build_workloads()
                self.assertEqual(compose.call_count, 6)
                self.assertEqual(receipt_path.read_bytes(), saved)
                change_during_listing = False
                compose.side_effect = lambda *a, **kw: source.write_text("during build")
                with self.assertRaisesRegex(
                    RuntimeError, "sources changed while building"
                ):
                    lifecycle.build_workloads(force=True)
                self.assertEqual(receipt_path.read_bytes(), saved)

    def test_build_refuses_linked_materialized_source_before_docker(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory).resolve()
            build = root / ".build/enrichment"
            build.mkdir(parents=True)
            outside = root / "outside"
            outside.write_text("unowned source")
            (build / "linked").symlink_to(outside)
            with (
                patch.object(lab, "ROOT", root),
                patch.object(lifecycle.prepare_workload, "main"),
                patch.object(lab, "call", return_value="") as command,
            ):
                with self.assertRaisesRegex(RuntimeError, "linked or special"):
                    lifecycle.build_workloads()
            self.assertEqual(
                [call.args[0][0] for call in command.call_args_list], ["git"]
            )

    def test_image_cleanup_refuses_unowned_tag(self):
        image = {"Id": "image-id", "Config": {"Labels": {}}}
        with (
            patch.object(lifecycle, "inventory", return_value={"containers": []}),
            patch.object(
                lab,
                "call",
                side_effect=["kafka-enrichment-observer:dev\n", json.dumps([image])],
            ) as call,
        ):
            with self.assertRaisesRegex(RuntimeError, "owned build label"):
                lifecycle.remove_workload_images()
            self.assertEqual(call.call_count, 2)

    def test_image_cleanup_refuses_foreign_container_reference(self):
        image = {
            "Id": "image-id",
            "Config": {"Labels": {"lab.example.system": lab.PROJECT}},
        }
        with (
            patch.object(
                lab,
                "call",
                side_effect=["kafka-enrichment-observer:dev\n", json.dumps([image])],
            ) as call,
            patch.object(
                lifecycle,
                "inventory",
                return_value={"containers": [{"Image": "image-id"}]},
            ),
        ):
            with self.assertRaisesRegex(RuntimeError, "still used"):
                lifecycle.remove_workload_images()
            self.assertEqual(call.call_count, 2)

    def row(self, *, root=None, volume="owned", running=False, role="processor"):
        return {
            "Id": "container",
            "Config": {
                "Labels": {
                    "com.docker.compose.project": lab.PROJECT,
                    "com.docker.compose.project.working_dir": str(root or lab.ROOT),
                    "com.docker.compose.service": role,
                }
            },
            "Mounts": [{"Type": "volume", "Name": volume}],
            "State": {"Running": running},
        }

    def test_same_project_other_checkout_is_not_adopted(self):
        with self.assertRaisesRegex(RuntimeError, "another checkout"):
            lifecycle.owned({"containers": [self.row(root="/other")]})

    def test_unreferenced_check_refuses_live_or_stopped_reference(self):
        for running in (False, True):
            with (
                self.subTest(running=running),
                patch.object(
                    lifecycle,
                    "inventory",
                    return_value={
                        "containers": [self.row(running=running)],
                        "volumes": [{"Name": "owned"}],
                    },
                ),
                patch.object(lab, "call") as call,
            ):
                with self.assertRaisesRegex(RuntimeError, "still references"):
                    lifecycle.remove_unreferenced(["owned"])
                call.assert_not_called()

    def test_runtime_failure_never_proves_volume_absence(self):
        with (
            patch.object(
                lifecycle, "inventory", side_effect=RuntimeError("transport failed")
            ),
            patch.object(lab, "call") as call,
        ):
            with self.assertRaisesRegex(RuntimeError, "transport failed"):
                lifecycle.remove_unreferenced(["owned"])
            call.assert_not_called()

    def test_remove_only_recorded_unreferenced_volume(self):
        with (
            patch.object(
                lifecycle,
                "inventory",
                return_value={
                    "containers": [],
                    "volumes": [{"Name": "owned"}, {"Name": "foreign"}],
                },
            ),
            patch.object(lab, "call") as call,
        ):
            lifecycle.remove_unreferenced(["owned", "already-absent"])
            call.assert_called_once_with(["docker", "volume", "rm", "owned"])

    def test_live_workload_blocks_cleanup(self):
        with self.assertRaisesRegex(RuntimeError, "still running"):
            lifecycle.assert_no_live_workloads(
                [self.row(running=True, role="source-reader")]
            )

    def test_closed_history_is_archived_without_rewriting(self):
        with (
            tempfile.TemporaryDirectory() as temp,
            patch.object(lab, "STATE", Path(temp)),
        ):
            lab.save(lab.STATE / "owner.json", {"owner": "abc", "project": lab.PROJECT})
            (lab.STATE / "CLOSED.json").write_text("{}\n")
            case = lab.STATE / "cases" / "failed"
            case.mkdir(parents=True)
            failure = b'{"passed":false,"error":"original"}\n'
            (case / "failure.json").write_bytes(failure)
            (lab.STATE / "experiment.lock").touch()
            lifecycle.archive_closed({"containers": [], "volumes": []})
            self.assertEqual(
                (lab.STATE / "archives/abc/cases/failed/failure.json").read_bytes(),
                failure,
            )
            self.assertTrue((lab.STATE / "experiment.lock").exists())
            self.assertFalse((lab.STATE / "owner.json").exists())

    def test_closed_fixture_with_volume_cannot_be_archived(self):
        with (
            tempfile.TemporaryDirectory() as temp,
            patch.object(lab, "STATE", Path(temp)),
        ):
            lab.save(lab.STATE / "owner.json", {"owner": "abc", "project": lab.PROJECT})
            lab.save(lab.STATE / "resources.json", {"volumes": ["anonymous"]})
            with self.assertRaisesRegex(RuntimeError, "resources remain"):
                lifecycle.archive_closed(
                    {"containers": [], "volumes": [{"Name": "anonymous"}]}
                )
            self.assertTrue((lab.STATE / "owner.json").exists())

    def test_reapply_keeps_transactional_identity_and_topics(self):
        row = self.row()
        row["Config"]["Env"] = [
            "INPUT_TOPIC=prior",
            "OUTPUT_TOPIC=prior.out",
            "CONSUMER_GROUP=prior-group",
            "TRANSACTIONAL_ID=prior-txn",
        ]
        with (
            patch.object(lab, "compose", return_value="container\n"),
            patch.object(lab, "inspect", return_value=row),
        ):
            self.assertEqual(
                lifecycle.processor_environment(),
                {
                    "INPUT_TOPIC": "prior",
                    "OUTPUT_TOPIC": "prior.out",
                    "PROCESSOR_GROUP": "prior-group",
                    "TRANSACTIONAL_ID": "prior-txn",
                },
            )

    def test_removed_processor_uses_persisted_identity(self):
        with (
            tempfile.TemporaryDirectory() as temp,
            patch.object(lab, "STATE", Path(temp)),
            patch.object(lab, "compose", return_value=""),
        ):
            saved = {
                "INPUT_TOPIC": "retained",
                "OUTPUT_TOPIC": "retained.out",
                "PROCESSOR_GROUP": "retained-group",
                "TRANSACTIONAL_ID": "retained-transaction",
            }
            lab.save(lab.STATE / "processor.json", saved)
            self.assertEqual(lifecycle.processor_environment(), saved)


if __name__ == "__main__":
    unittest.main()
