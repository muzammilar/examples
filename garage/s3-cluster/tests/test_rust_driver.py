"""Offline dispatch contracts; the Rust route retains the independent native audit."""

import hashlib
import json
import os
import subprocess
import tempfile
import unittest
from pathlib import Path
from unittest.mock import patch

import cold_reopen
import control

ROOT = Path(__file__).resolve().parents[1]


class RustDriverContracts(unittest.TestCase):
    def setUp(self):
        parent = ROOT / ".build/rust-driver-tests"
        if any(p.is_symlink() for p in (ROOT / ".build", parent)):
            raise RuntimeError("linked driver-test parent")
        parent.mkdir(parents=True, exist_ok=True)
        if parent.resolve() != ROOT / ".build/rust-driver-tests":
            raise RuntimeError("driver fixtures escaped owned build space")
        temporary = tempfile.TemporaryDirectory(dir=parent)
        self.addCleanup(temporary.cleanup)
        self.root = Path(temporary.name)
        self.base = self.root / "results/case"
        self.base.mkdir(parents=True)
        self.environment = {
            "PATH": os.environ["PATH"],
            "S3_DRIVER": "rust",
            "RESULTS_DIR": "results/case",
            "DOCKER_HOST": "unix:///fixture.sock",
            "DOCKER_CONFIG": str(self.root / ".build/rust-docker-config"),
            "COMPOSE_FILE": os.pathsep.join(
                str(self.root / name)
                for name in ("docker-compose.yml", "docker-compose.rust.yml")
            ),
            "COMPOSE_DISABLE_ENV_FILE": "1",
            "S3_ACCESS_KEY": "GK0123456789abcdef01234567",
            "S3_SECRET_KEY": "local-only-object-storage-secret-key",
        }
        self.enterContext(patch.dict(os.environ, self.environment, clear=True))
        self.enterContext(patch.object(control, "ROOT", self.root))
        self.enterContext(patch.object(control, "BASE", self.base))
        self.enterContext(patch.object(control, "PROJECT", "garage-s3-cluster"))

    def test_driver_bound_fixture_and_local_configuration(self):
        (self.base / "fixture.json").write_text(json.dumps({"s3_driver": "rust"}))
        control.driver_check()
        with patch.dict(os.environ, S3_DRIVER="python"):
            with self.assertRaisesRegex(RuntimeError, "retained fixture"):
                control.driver_check()
        for key, bad in [
            ("DOCKER_HOST", "tcp://outside:2375"),
            ("DOCKER_CONTEXT", "other"),
            ("COMPOSE_DISABLE_ENV_FILE", "0"),
            ("RESULTS_DIR", "../outside"),
            ("DOCKER_CONFIG", "/outside"),
            ("S3_SECRET_KEY", "not-the-lab-key"),
            ("GARAGE_CONFIG_DIR", "/outside"),
            ("GARAGE_BOUND_RUST_IMAGE", "other-image"),
            ("GARAGE_BOUND_TOOLS_IMAGE", "other-image"),
        ]:
            with self.subTest(key=key), patch.dict(os.environ, {key: bad}):
                with self.assertRaises(RuntimeError):
                    control.driver_check()

    def test_legacy_fixture_stays_python(self):
        (self.base / "fixture.json").write_text("{}")
        with self.assertRaisesRegex(RuntimeError, "retained fixture"):
            control.driver_check()
        with patch.dict(os.environ, S3_DRIVER="python"):
            control.driver_check()

    def test_default_docker_down_refuses_each_rust_resource_kind(self):
        with patch.dict(os.environ, S3_DRIVER="python"), patch.object(
            control.os, "chdir"
        ), patch.object(control.sys, "argv", ["control.py", "docker-down"]), patch.object(
            control, "teardown"
        ) as teardown:
            for kind in range(3):
                with self.subTest(kind=kind), patch.object(
                    control, "run", side_effect=[""] * kind + ["owned-resource"]
                ):
                    with self.assertRaisesRegex(RuntimeError, "Rust owns the Garage project"):
                        control.main()
            teardown.assert_not_called()

    def test_python_project_check_recognizes_older_rust_intent(self):
        other = self.base.with_name("older-rust-fixture")
        other.mkdir()
        (other / "rust-infrastructure-intent.json").write_text(json.dumps({
            "id": "legacy-fixture",
            "project": control.PROJECT,
            "root": str(self.root),
            "daemon": {"id": "same-local-daemon"},
        }))
        with patch.dict(os.environ, S3_DRIVER="python"), patch.object(
            control, "run", side_effect=["", "", "", "same-local-daemon\n"]
        ):
            with self.assertRaisesRegex(RuntimeError, "Unfinished Rust Garage fixture"):
                control.python_project_check()
        teardown = other / "rust-teardown-intent.json"
        teardown.write_text("{}")
        marker = {"fixture_id": "legacy-fixture", "finished": True}
        stale = other / "teardown.json"
        stale.write_text(json.dumps(marker))
        with patch.dict(os.environ, S3_DRIVER="python"), patch.object(
            control, "run", side_effect=["", "", "", "same-local-daemon\n"]
        ):
            with self.assertRaisesRegex(RuntimeError, "Unfinished Rust Garage fixture"):
                control.python_project_check()
        marker["teardown_intent_sha256"] = hashlib.sha256(teardown.read_bytes()).hexdigest()
        stale.write_text(json.dumps(marker))
        with patch.dict(os.environ, S3_DRIVER="python"), patch.object(
            control, "run", side_effect=["", "", ""]
        ):
            control.python_project_check()

    def test_driver_rejects_linked_generated_configuration(self):
        generated = self.root / "config/generated"
        generated.mkdir(parents=True)
        outside = self.root / "sentinel"
        outside.write_text("unchanged")
        (generated / "garage0.toml").symlink_to(outside)
        with self.assertRaisesRegex(RuntimeError, "must contain regular files"):
            control.driver_check()
        self.assertEqual(outside.read_text(), "unchanged")

    def test_app_dispatch_and_python_custom_tools(self):
        with patch.object(control, "compose", return_value="ok") as compose:
            control.tool(self.base, "seed")
            self.assertEqual(
                compose.call_args.args[-2:], ("rust-lifecycle-workload", "seed")
            )
            control.tool(self.base, "-c", "offline audit", entrypoint="python")
            self.assertEqual(
                compose.call_args.args[-3:], ("tools", "-c", "offline audit")
            )
            with self.assertRaisesRegex(RuntimeError, "does not support"):
                control.tool(self.base, "churn")
            with patch.dict(os.environ, S3_DRIVER="python"):
                control.tool(self.base, "seed")
                self.assertEqual(compose.call_args.args[-2:], ("tools", "seed"))

    def test_healthy_readback_precedes_exact_native_barriers(self):
        calls = []
        with patch.object(
            control, "healthy", side_effect=lambda *a: calls.append("healthy")
        ), patch.object(
            control, "tool", side_effect=lambda directory, action: calls.append(action)
        ), patch.object(
            control,
            "native",
            side_effect=lambda directory, mode, *a, **kw: calls.append(
                "native-" + mode
            ),
        ), patch.object(
            control, "queues", side_effect=lambda *a: calls.append("queues")
        ):
            control.verify(self.base)
        self.assertEqual(
            calls,
            [
                "healthy",
                "verify-healthy",
                "healthy",
                "native-snapshot",
                "native-wait",
                "queues",
            ],
        )

    def test_readback_failure_never_reaches_physical_success(self):
        with patch.object(control, "healthy"), patch.object(
            control, "tool", side_effect=RuntimeError("incomplete publication history")
        ), patch.object(control, "native") as native, patch.object(
            control, "queues"
        ) as queues:
            with self.assertRaisesRegex(RuntimeError, "incomplete publication"):
                control.verify(self.base)
            native.assert_not_called()
            queues.assert_not_called()

    def test_physical_failure_is_not_softened_to_readback_pass(self):
        with patch.object(control, "healthy"), patch.object(
            control, "tool"
        ), patch.object(
            control,
            "native",
            side_effect=RuntimeError("misplaced required native copy"),
        ), patch.object(
            control, "queues"
        ) as queues:
            with self.assertRaisesRegex(RuntimeError, "misplaced"):
                control.verify(self.base)
            queues.assert_not_called()

    def teardown_fixture(self, *, completed_disk=False):
        token = "11111111-1111-4111-8111-111111111111"
        resources = {
            "containers": ["original"],
            "volumes": {"original-volume": "created"},
            "networks": ["original-network"],
            "daemon": {"id": "daemon", "endpoint": "unix:///fixture.sock"},
        }
        fixture = {
            "id": token,
            "s3_driver": "rust",
            "stage": "ready",
            "rust_resources": resources,
        }
        if completed_disk:
            self.completed_disk_case(fixture)
        control.seal_json(self.base / "fixture.json", fixture)
        for name in (
            "manifest.json",
            "seed.json",
            "reconciliation.json",
            "physical-baseline.json",
            "physical-recovery.json",
            "native-ring.json",
        ):
            (self.base / name).write_text("{}")
        history = self.base / "publication-history"
        history.mkdir()
        (history / "seed.jsonl").write_text("original witness")
        intent, receipt = control.rust_receipt_paths()
        control.seal_json(intent, control.rust_binding(resources))
        cleanup = self.base / "cleanup.json"
        cleanup.write_text('{"bucket_deleted":true}')
        control.seal_json(
            receipt,
            {
                "intent_sha256": hashlib.sha256(intent.read_bytes()).hexdigest(),
                "cleanup_sha256": hashlib.sha256(cleanup.read_bytes()).hexdigest(),
                "bucket_absent": True,
            },
        )
        generated = self.root / "config/generated"
        generated.mkdir(parents=True)
        (generated / "bootstrap.json").write_text("retained configuration")
        return token, resources, generated

    def test_completed_cleanup_repeats_and_reuses_results_without_compose(self):
        token, resources, generated = self.teardown_fixture()
        with (
            patch.object(control, "rust_resources", return_value=resources) as live,
            patch.object(control, "rust_daemon", return_value=resources["daemon"]),
            patch.object(control, "rust_project_empty", return_value=True),
            patch.object(control, "confirm_rust_absence") as confirm,
            patch.object(control, "compose") as compose,
        ):
            control.teardown()
            marker = (self.base / "teardown.json").read_bytes()
            live.reset_mock()
            control.teardown()
            self.assertEqual((self.base / "teardown.json").read_bytes(), marker)
            control.rust_creation_check(retire=True)
            live.assert_not_called()
            compose.assert_called_once()
            confirm.assert_called_once()
        archive = self.base.with_name(self.base.name + ".retired-" + token)
        self.assertFalse(generated.exists())
        self.assertEqual((archive / "teardown.json").read_bytes(), marker)
        self.assertEqual(
            (archive / "publication-history/seed.jsonl").read_text(), "original witness"
        )
        self.assertEqual(
            (archive / "generated-config/bootstrap.json").read_text(),
            "retained configuration",
        )
        self.assertFalse((self.base / "fixture.json").exists())
        self.assertTrue((self.base / "rust-infrastructure-intent.json").is_file())

    def test_down_without_completion_receipt_requires_original_daemon_and_absence(self):
        _, resources, generated = self.teardown_fixture()
        binding, cleanup = control.validate_rust_cleanup(resources)
        pending = self.base / "rust-teardown-intent.json"
        control.seal_json(pending, {"binding": binding, "cleanup": cleanup})
        with (
            patch.object(control, "rust_daemon") as daemon,
            patch.object(control, "rust_project_empty") as empty,
            patch.object(control, "compose") as compose,
            patch.object(control, "confirm_rust_absence") as confirm,
        ):
            daemon.return_value = resources["daemon"] | {"id": "replacement"}
            with self.assertRaisesRegex(RuntimeError, "original daemon"):
                control.teardown()
            daemon.return_value = resources["daemon"]
            empty.return_value = False
            with self.assertRaisesRegex(RuntimeError, "fixture absence"):
                control.teardown()
            self.assertTrue(generated.is_dir())
            self.assertFalse((self.base / "teardown.json").exists())
            empty.return_value = True
            control.teardown()
            compose.assert_not_called()
            confirm.assert_not_called()
        self.assertTrue((self.base / "teardown.json").is_file())

    def test_completed_reuse_refuses_foreign_project_resources(self):
        _, resources, _ = self.teardown_fixture()
        with (
            patch.object(control, "rust_resources", return_value=resources),
            patch.object(control, "rust_daemon", return_value=resources["daemon"]),
            patch.object(control, "rust_project_empty", side_effect=[True, False]),
            patch.object(control, "confirm_rust_absence"),
            patch.object(control, "compose") as compose,
        ):
            control.teardown()
            compose.reset_mock()
            with self.assertRaisesRegex(RuntimeError, "fixture absence"):
                control.rust_creation_check(retire=True)
            compose.assert_not_called()
        self.assertTrue((self.base / "fixture.json").is_file())
        self.assertTrue((self.base / "teardown.json").is_file())

    def test_failed_or_unclean_rust_fixture_blocks_infrastructure_deletion(self):
        (self.base / "fixture.json").write_text(
            '{"s3_driver":"rust","id":"11111111-1111-4111-8111-111111111111"}'
        )
        with patch.object(control, "compose") as compose, patch.object(
            control, "run"
        ) as run:
            with self.assertRaisesRegex(RuntimeError, "successful make down"):
                control.teardown()
            compose.assert_not_called()
            run.assert_not_called()

    def test_missing_fixture_never_tears_down(self):
        with patch.object(control, "compose") as compose, patch.object(
            control, "run"
        ) as run:
            with self.assertRaisesRegex(RuntimeError, "matching fixture"):
                control.teardown()
            compose.assert_not_called()
            run.assert_not_called()

    def test_creation_rejects_all_unreceipted_label_and_name_collisions(self):
        for collision in range(6):
            with self.subTest(collision=collision), patch.object(
                control, "compose"
            ) as compose, patch.object(
                control, "run", side_effect=[""] * collision + ["occupied"]
            ):
                with self.assertRaisesRegex(RuntimeError, "unreceipted"):
                    control.rust_creation_check()
                compose.assert_not_called()
                self.assertFalse(
                    (self.base / "rust-infrastructure-intent.json").exists()
                )

    def test_pending_creation_intent_cannot_be_overwritten(self):
        with patch.object(control, "run", return_value=""), patch.object(
            control, "rust_daemon", return_value={"id": "daemon"}
        ):
            control.rust_creation_check()
            original = (self.base / "rust-infrastructure-intent.json").read_bytes()
            with self.assertRaisesRegex(RuntimeError, "unreceipted results"):
                control.rust_creation_check()
            self.assertEqual(
                (self.base / "rust-infrastructure-intent.json").read_bytes(), original
            )

    def test_retained_docker_up_never_reconfigures_or_recreates_resources(self):
        resources = {"containers": ["original"]}
        (self.base / "fixture.json").write_text(
            json.dumps({"s3_driver": "rust", "rust_resources": resources})
        )
        with patch.object(control.os, "chdir"), patch.object(
            control.sys, "argv", ["control.py", "rust-docker-up"]
        ), patch.object(control, "rust_resources", return_value=resources), patch.object(
            control, "run"
        ) as run, patch.object(control, "compose") as compose:
            control.main()
            run.assert_not_called()
            compose.assert_not_called()

    def test_runtime_preparation_runs_only_at_infrastructure_stage(self):
        resources = {"containers": ["original"]}
        fixture = self.base / "fixture.json"
        for stage in ("infrastructure", "ready", "initializing"):
            fixture.write_text(
                json.dumps(
                    {
                        "id": "11111111-1111-4111-8111-111111111111",
                        "s3_driver": "rust",
                        "rust_resources": resources,
                        "stage": stage,
                    }
                )
            )
            with self.subTest(stage=stage), patch.object(
                control.os, "chdir"
            ), patch.object(
                control.sys, "argv", ["control.py", "rust-prepare-runtime", "make"]
            ), patch.object(
                control, "rust_resources", return_value=resources
            ), patch.object(
                # This dispatch-only test mocks subprocess.run, including native executions.
                control.recovery_evidence, "preflight"
            ), patch.object(control.subprocess, "run") as run:
                if stage == "initializing":
                    with self.assertRaisesRegex(RuntimeError, "Interrupted Rust"):
                        control.main()
                else:
                    control.main()
                if stage == "infrastructure":
                    run.assert_called_once_with(["make", "prepare-runtime"], check=True)
                else:
                    run.assert_not_called()

    def test_creation_refuses_replacement_identity(self):
        (self.base / "fixture.json").write_text(
            json.dumps(
                {"s3_driver": "rust", "rust_resources": {"containers": ["original"]}}
            )
        )
        with patch.object(
            control, "rust_resources", return_value={"containers": ["replacement"]}
        ), patch.object(control, "compose") as compose:
            with self.assertRaisesRegex(RuntimeError, "retained fixture"):
                control.rust_creation_check()
            compose.assert_not_called()

    def test_cleanup_receipt_binds_fixture_history_and_exact_cleanup_bytes(self):
        token = "11111111-1111-4111-8111-111111111111"
        (self.base / "fixture.json").write_text(
            json.dumps({"s3_driver": "rust", "id": token})
        )
        binding = {
            "fixture_id": token,
            "resources": {"containers": ["original"]},
            "files": {"manifest.json": "original"},
        }
        intent, receipt = control.rust_receipt_paths()
        control.seal_json(intent, binding)
        cleanup = self.base / "cleanup.json"
        cleanup.write_text('{"bucket_deleted":true}')
        control.seal_json(
            receipt,
            {
                "intent_sha256": hashlib.sha256(intent.read_bytes()).hexdigest(),
                "cleanup_sha256": hashlib.sha256(cleanup.read_bytes()).hexdigest(),
                "bucket_absent": True,
            },
        )
        original_receipt = receipt.read_bytes()
        with patch.object(control, "rust_binding", return_value=binding):
            control.validate_rust_cleanup()
            cleanup.write_text('{"bucket_deleted":true,"stale":true}')
            with self.assertRaisesRegex(RuntimeError, "stale"):
                control.validate_rust_cleanup()
        with patch.object(
            control, "rust_binding", return_value=binding | {"fixture_id": "another"}
        ):
            with self.assertRaisesRegex(RuntimeError, "stale"):
                control.validate_rust_cleanup()
        self.assertEqual(receipt.read_bytes(), original_receipt)

    def test_cleanup_confirmation_does_not_accept_missing_or_false_proof(self):
        for output in ["{}", '{"bucket_absent":false}']:
            with patch.object(control, "tool", return_value=output):
                with self.assertRaises(RuntimeError):
                    control.confirm_rust_absence()

    def test_rust_test_rejects_incomplete_seed_and_cleanup(self):
        intent = self.base / "drop-intent.json"
        control.save(self.base / "fixture.json", {"id": "fixture", "s3_driver": "rust"})
        with patch.object(control.os, "chdir"), patch.object(
            control.sys, "argv", ["control.py", "rust-test"]
        ), patch.object(control, "fixture_check"), patch.object(
            control, "rust_receipt_paths", return_value=(intent, None)
        ), patch.object(
            control, "tool", side_effect=RuntimeError("incomplete publication history")
        ) as tool:
            with self.assertRaisesRegex(RuntimeError, "incomplete publication history"):
                control.main()
            tool.assert_called_once_with(self.base, "verify-healthy")
            self.assertFalse((self.base / control.RUST_TEST_RECEIPT).exists())
            tool.reset_mock()
            intent.touch()
            with self.assertRaisesRegex(RuntimeError, "cleanup already started"):
                control.main()
            tool.assert_not_called()

    def rust_test_fixture(self):
        control.save(self.base / "fixture.json", {"id": "fixture", "s3_driver": "rust"})
        self.enterContext(patch.object(control, "fixture_check"))
        self.enterContext(patch.object(
            control, "rust_receipt_paths", return_value=(self.base / "drop-intent", None)
        ))
        self.enterContext(patch.object(control, "history"))
        return self.enterContext(patch.object(control, "verify"))

    def test_rust_api_cases_mutate_once_and_bind_correctness_to_the_case(self):
        verify = self.rust_test_fixture()
        receipt = self.base / control.RUST_TEST_RECEIPT
        cases = self.base / "cases-manifest.json"
        correctness = self.base / "correctness.json"
        publications = self.base / "publication-history"
        publications.mkdir()
        (publications / "seed-test.jsonl").write_text("retained successful seed")

        def tool(_directory, action, *_args, **_kwargs):
            if action == "test":
                self.assertEqual(json.loads(receipt.read_text()), {
                    "fixture_id": "fixture", "stage": "started",
                })
                cases.write_text("case manifest")
                correctness.write_text("complete correctness")

        with patch.object(control, "tool", side_effect=tool) as run:
            control.rust_test()
            self.assertEqual(
                [call.args[1] for call in run.call_args_list],
                ["verify-healthy", "/app/workload.py", "test"],
            )
            self.assertEqual(run.call_args_list[1].args[2:], ("unit",))
            self.assertEqual(run.call_args_list[1].kwargs, {"entrypoint": "python"})
            first_receipt = receipt.read_bytes()
            self.assertEqual(json.loads(first_receipt)["files"], {
                p.name: hashlib.sha256(p.read_bytes()).hexdigest()
                for p in (cases, correctness)
            })
            verify.assert_called_once_with(self.base)
            run.reset_mock()
            verify.reset_mock()
            control.rust_test()
            self.assertEqual(receipt.read_bytes(), first_receipt)
            run.assert_not_called()
            verify.assert_called_once_with(self.base)
            verify.reset_mock()
            cases.write_text("later manifest with old correctness")
            with self.assertRaisesRegex(RuntimeError, "receipt no longer matches"):
                control.rust_test()
            run.assert_not_called()
            verify.assert_not_called()

    def test_failed_full_readback_cannot_replay_mutations(self):
        verify = self.rust_test_fixture()
        verify.side_effect = RuntimeError("missing native copy")
        cases = self.base / "cases-manifest.json"
        correctness = self.base / "correctness.json"

        def tool(_directory, action, *_args, **_kwargs):
            if action == "test":
                cases.write_text("case manifest")
                correctness.write_text("only the API path finished")

        with patch.object(control, "tool", side_effect=tool) as run:
            with self.assertRaisesRegex(RuntimeError, "missing native copy"):
                control.rust_test()
            self.assertEqual(json.loads((self.base / control.RUST_TEST_RECEIPT).read_text())["stage"], "started")
            run.reset_mock()
            verify.reset_mock()
            with self.assertRaisesRegex(RuntimeError, "did not complete.*make verify"):
                control.rust_test()
            run.assert_not_called()
            verify.assert_not_called()

    def test_drop_binding_checks_optional_reports_and_preserves_a_started_test(self):
        fixture = {"id": "fixture"}
        for name in (
            "fixture.json", "manifest.json", "seed.json", "reconciliation.json",
            "physical-baseline.json", "physical-recovery.json", "native-ring.json",
        ):
            (self.base / name).write_text("{}")
        (self.base / "publication-history").mkdir()
        correctness = self.base / "correctness.json"
        correctness.symlink_to(self.base / "missing")
        with self.assertRaisesRegex(RuntimeError, "linked Rust witness"):
            control.rust_files(fixture)
        correctness.unlink()

        receipt = self.base / control.RUST_TEST_RECEIPT
        control.seal_json(receipt, {"fixture_id": "fixture", "stage": "started"})
        self.assertEqual(control.rust_files(fixture)[receipt.name], control.witness_digest(receipt))
        control.save(receipt, {"fixture_id": "elsewhere", "stage": "passed", "files": {}})
        with self.assertRaisesRegex(RuntimeError, "receipt no longer matches"):
            control.rust_files(fixture)

    def test_verify_and_repair_leave_pending_drop_witnesses_unchanged(self):
        control.save(self.base / "fixture.json", {"id": "fixture", "s3_driver": "rust"})
        receipt = self.base / "drop-intent.json"
        receipt.write_text("sealed evidence")
        with (
            patch.object(control.os, "chdir"),
            patch.object(control, "fixture_check"),
            patch.object(control, "python_project_check"),
            patch.object(control, "rust_receipt_paths", return_value=(receipt, None)),
            patch.object(control, "history") as history,
            patch.object(control, "repair") as repair,
            patch.object(control, "verify") as verify,
        ):
            for action in ("verify", "repair"):
                with (
                    self.subTest(action=action),
                    patch.object(control.sys, "argv", ["control.py", action]),
                    self.assertRaisesRegex(RuntimeError, "preserving bound evidence"),
                ):
                    control.main()
            history.assert_not_called()
            repair.assert_not_called()
            verify.assert_not_called()
        self.assertEqual(receipt.read_text(), "sealed evidence")

    def test_historical_case_readback_preserves_reports_and_refuses_a_stale_one(self):
        verify = self.rust_test_fixture()
        cases = self.base / "cases-manifest.json"
        correctness = self.base / "correctness.json"
        cases.write_text("case manifest")
        correctness.write_text("previously completed cases")
        with patch.object(control, "tool") as run:
            control.rust_test()
            verify.assert_called_once_with(self.base)
            self.assertFalse((self.base / control.RUST_TEST_RECEIPT).exists())
            verify.reset_mock()
            later = correctness.stat().st_mtime_ns + 1_000_000_000
            os.utime(cases, ns=(later, later))
            with self.assertRaisesRegex(RuntimeError, "did not complete.*make verify"):
                control.rust_test()
            run.assert_not_called()
            verify.assert_not_called()
        self.assertEqual(cases.read_text(), "case manifest")
        self.assertEqual(correctness.read_text(), "previously completed cases")

    def test_partial_historical_case_journal_or_manifest_is_not_replayed(self):
        verify = self.rust_test_fixture()
        publications = self.base / "publication-history"
        publications.mkdir()
        journal = publications / "cases-partial.jsonl"
        journal.write_text("retained partial case journal")
        with (
            patch.object(control, "tool") as tool,
            self.assertRaisesRegex(RuntimeError, "did not complete.*make verify"),
        ):
            control.rust_test()
        cases = self.base / "cases-manifest.json"
        cases.write_text("published cases without a report")
        with (
            patch.object(control, "tool") as retry,
            self.assertRaisesRegex(RuntimeError, "did not complete.*make verify"),
        ):
            control.rust_test()
        tool.assert_not_called()
        retry.assert_not_called()
        verify.assert_not_called()
        self.assertEqual(cases.read_text(), "published cases without a report")
        self.assertEqual(journal.read_text(), "retained partial case journal")

    def test_historical_report_does_not_bypass_a_partial_later_journal(self):
        verify = self.rust_test_fixture()
        (self.base / "cases-manifest.json").write_text("historical case manifest")
        (self.base / "correctness.json").write_text("historical correctness")
        publications = self.base / "publication-history"
        publications.mkdir()
        (publications / "cases-partial.jsonl").write_text("later unfinished journal")
        verify.side_effect = RuntimeError("incomplete publication history")
        with (
            patch.object(control, "tool") as run,
            self.assertRaisesRegex(RuntimeError, "incomplete publication history"),
        ):
            control.rust_test()
        verify.assert_called_once_with(self.base)
        run.assert_not_called()

    def test_fault_action_refused_before_native_calls(self):
        with patch.object(control.os, "chdir"), patch.object(
            control.sys, "argv", ["control.py", "disk"]
        ), patch.object(control, "fault") as fault, patch.object(
            control, "compose"
        ) as compose:
            with self.assertRaisesRegex(RuntimeError, "fault parity"):
                control.main()
            fault.assert_not_called()
            compose.assert_not_called()

    def test_rust_disk_dispatch_is_explicit(self):
        with patch.object(control.os, "chdir"), patch.object(
            control.sys, "argv", ["control.py", "rust-disk"]
        ), patch.object(control, "fault") as fault:
            control.main()
            fault.assert_called_once_with("disk")
            fault.reset_mock()
            with patch.dict(os.environ, S3_DRIVER="python"), self.assertRaisesRegex(
                RuntimeError, "requires the Rust lifecycle"
            ):
                control.main()
            fault.assert_not_called()

    def test_disk_readback_dispatch_uses_rust_fault_history_and_native_audit(self):
        (self.base / "churn.jsonl").touch()
        with patch.object(control, "healthy"), patch.object(
            control, "compose", return_value="ok"
        ) as compose, patch.object(control, "native") as native, patch.object(
            control, "queues"
        ):
            control.verify(self.base)
        self.assertEqual(compose.call_args.args[-2:], ("rust-lifecycle-workload", "verify"))
        self.assertEqual([call.args[1] for call in native.call_args_list], ["snapshot", "wait"])

    def test_disk_fault_actors_use_exact_images_modes_and_duration(self):
        writer_image = "sha256:" + "a" * 64
        reader_image = "sha256:" + "b" * 64
        with patch.object(control, "run", side_effect=[
            json.dumps([{"Id": writer_image}]), json.dumps([{"Id": reader_image}])
        ]), patch.object(control.subprocess, "run", return_value=subprocess.CompletedProcess(
            [], 1, "", "use churn|churn-writer|drop\n"
        )) as probe, patch.dict(os.environ, FAULT_DURATION="73"):
            actors = control.rust_disk_actors()
            case_info = {
                "s3_driver": "rust", "actors": actors,
                "fault_duration_seconds": control.rust_fault_duration(),
            }
            self.assertEqual(probe.call_args.args[0][-2:], [writer_image, "--help"])
            self.assertIn("none", probe.call_args.args[0])
            with patch.dict(os.environ, FAULT_DURATION="900"):
                writer, writer_env = control.fault_actor(self.base, "test-writer", "writer", case_info)
                reader, reader_env = control.fault_actor(self.base, "test-reader", "reader", case_info)
            self.assertEqual(writer[-7:], [
                "--no-deps", "--pull", "never", "--entrypoint", "/app/s3-workload",
                "rust-lifecycle-workload", "churn-writer",
            ])
            self.assertEqual(reader[-8:], [
                "--no-deps", "--pull", "never", "--entrypoint", "python", "tools",
                "/app/traffic.py", "reader",
            ])
            self.assertEqual(writer_env["GARAGE_BOUND_RUST_IMAGE"], writer_image)
            self.assertEqual(reader_env["GARAGE_BOUND_TOOLS_IMAGE"], reader_image)
            self.assertNotIn("GARAGE_BOUND_TOOLS_IMAGE", writer_env)
            self.assertNotIn("GARAGE_BOUND_RUST_IMAGE", reader_env)
            self.assertEqual((writer_env["DURATION"], reader_env["DURATION"]), ("73", "73"))
            legacy, legacy_env = control.fault_actor(self.base, "legacy-writer", "writer", {})
            self.assertEqual(legacy[-5:], ["--entrypoint", "python", "tools", "/app/traffic.py", "writer"])
            self.assertNotIn("GARAGE_BOUND_RUST_IMAGE", legacy_env)
            self.assertEqual(legacy_env["DURATION"], "73")

    def test_invalid_rust_fault_duration_cannot_reserve_a_case(self):
        self.assertEqual(control.rust_fault_duration(), 900)
        for seconds in (60, 1800):
            with patch.dict(os.environ, FAULT_DURATION=str(seconds)):
                self.assertEqual(control.rust_fault_duration(), seconds)
        with (
            patch.object(control, "fixture_check") as fixture,
            patch.object(control, "history") as history,
            patch.object(control, "rust_disk_actors") as actors,
        ):
            for value in ("", "59", "1801", "1m", " 90", "9" * 5000):
                with self.subTest(value=value[:20]), patch.dict(
                    os.environ, FAULT_DURATION=value
                ), self.assertRaisesRegex(RuntimeError, "FAULT_DURATION.*60 to 1800"):
                    control.fault("disk")
        fixture.assert_not_called()
        history.assert_not_called()
        actors.assert_not_called()
        self.assertEqual(list(self.base.iterdir()), [])

    def test_rust_disk_preflight_refuses_a_stale_actor_image(self):
        with patch.object(control, "image_id", return_value="sha256:" + "a" * 64), patch.object(
            control.subprocess, "run", return_value=subprocess.CompletedProcess(
                [], 1, "", "use churn|drop\n"
            )
        ), self.assertRaisesRegex(RuntimeError, "image lacks churn-writer"):
            control.rust_disk_actors()
        self.assertEqual(list(self.base.iterdir()), [])

    def test_low_disk_headroom_cannot_reserve_a_rust_fault_case(self):
        control.save(self.base / "block-placement.json", {"block": [0]})
        control.save(self.base / "physical-baseline.json", ["block"])
        control.save(self.base / "physical-recovery.json", {"docker_data_free_bytes": 5 * 1024**3})
        with (
            patch.object(control, "fixture_check"),
            patch.object(control, "rust_disk_preflight"),
            patch.object(control, "rust_disk_actors"),
            patch.object(control, "history"),
            patch.object(control, "tool"),
            patch.object(control, "native"),
            patch.object(control.subprocess, "Popen") as spawn,
            self.assertRaisesRegex(RuntimeError, "less than 6 GiB free"),
        ):
            control.fault("disk")
        spawn.assert_not_called()
        self.assertEqual(list(self.base.glob("fault-disk-*")), [])

    def test_rust_target_image_drift_refuses_before_case_or_actors(self):
        target = "garage0"
        running = "sha256:" + "a" * 64
        configured = "garage:changed"
        control.save(self.base / "block-placement.json", {"block": [0]})
        control.save(self.base / "physical-baseline.json", ["block"])
        control.save(
            self.base / "physical-recovery.json", {"docker_data_free_bytes": 6 * 1024**3}
        )
        with (
            patch.object(control, "fixture_check", return_value={target: {"Image": running}}),
            patch.object(control, "rust_disk_preflight"),
            patch.object(control, "history"),
            patch.object(control, "tool"),
            patch.object(control, "native"),
            patch.object(control, "compose", return_value=json.dumps({
                "services": {target: {"image": configured}},
            })) as compose,
            patch.object(control, "run", return_value=json.dumps([
                {"Id": "sha256:" + "b" * 64},
            ])) as run,
            patch.object(control, "rust_disk_actors") as actors,
            patch.object(control.subprocess, "Popen") as spawn,
            self.assertRaisesRegex(RuntimeError, "replacement image differs from running garage0"),
        ):
            control.fault("disk")
        compose.assert_called_once_with("config", "--format", "json")
        run.assert_called_once_with(["docker", "image", "inspect", configured])
        actors.assert_not_called()
        spawn.assert_not_called()
        self.assertEqual(list(self.base.glob("fault-disk-*")), [])

    def test_rust_target_starts_with_only_the_immutable_image(self):
        image = "sha256:" + "a" * 64
        common = ("up", "-d", "--no-deps", "--wait", "--wait-timeout", "120")
        with patch.dict(os.environ, GARAGE_IMAGE="garage:possibly-retagged"), patch.object(
            control, "compose"
        ) as compose:
            control.start_fault_target("garage0", image)
            self.assertEqual(
                compose.call_args.args,
                (*common, "--no-build", "--pull", "never", "garage0"),
            )
            self.assertEqual(compose.call_args.kwargs["env"]["GARAGE_IMAGE"], image)
            compose.reset_mock()
            control.start_fault_target("garage0")
        compose.assert_called_once_with(*common, "garage0", timeout=180)

    def test_rust_disk_completion_rejects_unrelated_resource_changes(self):
        target = "garage0"
        before = {
            name: {
                "Id": name + "-old", "Image": "pinned-image", "RestartCount": 0,
                "State": {"StartedAt": "old", "Pid": 1, "Running": True},
                "Config": {"Labels": {control.RUST_DRIVER_LABEL_KEY: "rust"}},
                "Mounts": [
                    {"Type": "volume", "Name": name + "-data", "Destination": "/data"},
                    {"Type": "volume", "Name": name + "-meta", "Destination": "/meta"},
                ],
            }
            for name in control.SERVICES
        }
        after = before | {target: before[target] | {"Id": target + "-new"}}
        old_resources = {
            "containers": sorted(c["Id"] for c in before.values()),
            "volumes": {m["Name"]: "old" for c in before.values() for m in c["Mounts"]},
            "networks": ["owned-network"], "daemon": {"id": "pinned"},
        }
        replacement = old_resources | {
            "containers": sorted(c["Id"] for c in after.values()),
            "volumes": old_resources["volumes"] | {target + "-data": "new"},
        }
        control.save(self.base / "fixture.json", {"id": "fixture", "rust_resources": old_resources})
        case = self.base / "fault-disk-test"
        case.mkdir()
        control.seal_json(case / "case.json", {"actors": "pinned for this case"})
        with patch.object(control, "rust_resources", return_value=old_resources):
            intent = control.rust_disk_intent(case, before, target)
        self.assertEqual(intent["case_sha256"], control.witness_digest(case / "case.json"))
        with patch.object(control, "rust_resources", return_value=replacement), patch.object(
            control, "require_rust_disk"
        ) as disk:
            self.assertEqual(control.rust_disk_transition(intent, before, after), replacement)
            disk.assert_called_once_with(target + "-data", "new")
        for change in (
            {"networks": ["different-network"]},
            {"daemon": {"id": "other"}},
            {"volumes": replacement["volumes"] | {target + "-meta": "new"}},
            {"volumes": old_resources["volumes"]},
            {"containers": old_resources["containers"]},
        ):
            with patch.object(control, "rust_resources", return_value=replacement | change), self.assertRaisesRegex(
                RuntimeError, "unrelated fixture resources"
            ):
                control.rust_disk_transition(intent, before, after)

    def test_rust_disk_volume_receipt_requires_driver_and_creation_identity(self):
        volume = {
            "Name": "data", "CreatedAt": "original",
            "Labels": {"com.docker.compose.project": control.PROJECT,
                       control.RUST_DRIVER_LABEL_KEY: "rust"},
        }
        with patch.object(control, "run", return_value=json.dumps([volume])):
            self.assertEqual(control.require_rust_disk("data", "original"), volume)
            with self.assertRaisesRegex(RuntimeError, "differs from the Rust disk receipt"):
                control.require_rust_disk("data", "another")
            volume["Labels"].pop(control.RUST_DRIVER_LABEL_KEY)
        with patch.object(control, "run", return_value=json.dumps([volume])), self.assertRaisesRegex(
            RuntimeError, "differs from the Rust disk receipt"
        ):
            control.require_rust_disk("data", "original")

    def test_metadata_marker_helper_uses_the_bound_rust_reader_image(self):
        native_image = "sha256:" + "a" * 64
        legacy_image = "garage-s3-cluster-tools:dev"
        target = {
            "Mounts": [{"Type": "volume", "Name": "meta", "Destination": "/meta"}],
        }
        inspect = {"Labels": {"com.docker.compose.project": control.PROJECT}}
        case = self.base / "case.json"
        control.seal_json(case, {"tools_image": native_image})
        intent = {
            "metadata": "meta",
            "resources": {"volumes": {"meta": "original"}},
            "case_sha256": control.witness_digest(case),
        }
        options = [
            "--network", "none", "-v", "meta:/meta", "--entrypoint", "python",
        ]
        script = ["-c", "from pathlib import Path; Path('/meta/data_layout').unlink()"]
        with (
            patch.object(control, "require_rust_disk", return_value=inspect) as disk,
            patch.object(control, "run") as run,
        ):
            control.prepare_disk(self.base, target, intent)
            disk.assert_called_once_with("meta", "original")
            run.assert_called_once_with(
                ["docker", "run", "--rm", "--pull", "never", *options, native_image, *script],
                timeout=30,
            )
            run.reset_mock()
            control.save(case, {"tools_image": "unexpected"})
            with self.assertRaisesRegex(RuntimeError, "Rust disk actor binding changed"):
                control.prepare_disk(self.base, target, intent)
            run.assert_not_called()
        with (
            patch.dict(os.environ, S3_DRIVER="python"),
            patch.object(control, "run", return_value=json.dumps([inspect])) as run,
        ):
            control.prepare_disk(self.base, target)
            self.assertEqual(
                run.call_args.args[0],
                ["docker", "run", "--rm", *options, legacy_image, *script],
            )

    def completed_disk_case(self, fixture):
        case = self.base / "fault-disk-test"
        case.mkdir()
        for name in control.RUST_DISK_WITNESSES:
            if name == "rust-disk-intent.json":
                continue
            if name.endswith(".jsonl"):
                (case / name).write_text('{"stage":"test"}\n')
                continue
            summary = (
                {"requests": 1, "stopped_by_controller": True}
                if name == "reader.json" else {"passed": True}
            )
            control.seal_json(case / name, summary)
        control.seal_json(case / "rust-disk-intent.json", {
            "fixture_id": fixture["id"],
            "case_sha256": control.witness_digest(case / "case.json"),
        })
        receipt = case / "rust-disk-complete.json"
        control.seal_json(receipt, {"files": control.rust_disk_witnesses(case)})
        fixture["rust_disk_cases"] = {case.name: control.witness_digest(receipt)}
        return case

    def test_rust_reader_receipt_requires_controlled_stop_and_exact_request_count(self):
        path = self.base / "reader.json"
        with self.assertRaisesRegex(RuntimeError, "Missing or linked Rust reader completion"):
            control.rust_reader_complete(self.base, 5)
        for count, stopped in ((5, False), (4, True), (True, True), ("5", True)):
            with self.subTest(count=count, stopped=stopped):
                control.save(path, {"requests": count, "stopped_by_controller": stopped})
                with self.assertRaisesRegex(RuntimeError, "reader did not complete"):
                    control.rust_reader_complete(self.base, 5)
        control.save(path, {"requests": 5, "stopped_by_controller": True})
        control.rust_reader_complete(self.base, 5)

    def test_rust_disk_ownership_witness_preserves_failure(self):
        fixture = {"id": "bound"}
        self.assertEqual(control.completed_rust_disks(fixture), {})
        case = self.completed_disk_case(fixture)
        with self.assertRaisesRegex(RuntimeError, "Interrupted Rust disk case"):
            control.completed_rust_disks({"id": fixture["id"]})
        evidence = control.completed_rust_disks(fixture)
        for name in (
            "case.json", "churn.jsonl", "reader.jsonl", "reader.json", "reconciliation.json",
        ):
            with self.subTest(name=name):
                path = case / name
                original = path.read_bytes()
                self.assertEqual(
                    evidence[f"{case.name}/{name}"], hashlib.sha256(original).hexdigest()
                )
                path.write_bytes(b"")
                with self.assertRaisesRegex(RuntimeError, "Rust disk witness changed"):
                    control.completed_rust_disks(fixture)
                path.write_bytes(original)
        receipt = case / "rust-disk-complete.json"
        (case / "churn.jsonl").write_bytes(b"")
        control.save(receipt, {"files": control.rust_disk_witnesses(case)})
        with self.assertRaisesRegex(RuntimeError, "Rust disk completion receipt changed"):
            control.completed_rust_disks(fixture)

    def test_missing_completed_disk_case_blocks_teardown_and_replay(self):
        _, resources, _ = self.teardown_fixture(completed_disk=True)
        with (
            patch.object(control, "rust_resources", return_value=resources),
            patch.object(control, "rust_daemon", return_value=resources["daemon"]) as daemon,
            patch.object(control, "rust_project_empty", return_value=True),
            patch.object(control, "confirm_rust_absence"),
            patch.object(control, "compose") as compose,
        ):
            case = self.base / "fault-disk-test"
            hidden = self.base / "lost"
            case.rename(hidden)
            with self.assertRaisesRegex(RuntimeError, "Recorded Rust disk case missing"):
                control.teardown()
            compose.assert_not_called()
            hidden.rename(case)
            control.teardown()
            marker = (self.base / "teardown.json").read_bytes()
            daemon.reset_mock()
            reader_receipt = case / "reader.json"
            original = reader_receipt.read_bytes()
            reader_receipt.write_bytes(b"{}")
            with self.assertRaisesRegex(RuntimeError, "Rust disk witness changed: .*reader.json"):
                control.teardown()
            reader_receipt.write_bytes(original)
            case.rename(hidden)
            with self.assertRaisesRegex(RuntimeError, "Recorded Rust disk case missing"):
                control.teardown()
            daemon.assert_not_called()
            compose.assert_called_once()
            self.assertEqual((self.base / "teardown.json").read_bytes(), marker)

    def cold_reopen_fixture(self):
        """Model the same bound runtime through healthy, stopped and restarted."""

        def containers(running, started):
            return {
                name: {
                    "Id": "bound-" + name,
                    "State": {
                        "Running": running,
                        "StartedAt": started,
                        "Health": {"Status": "healthy"},
                    },
                }
                for name in sorted(control.SERVICES)
            }

        before, offline, after = (
            containers(True, "original"),
            containers(False, "original"),
            containers(True, "restarted"),
        )
        state = before
        events = []

        def run(args, **kwargs):
            nonlocal state
            events.append(args)
            state = offline if args[1] == "stop" else after

        def resources(current):
            return {"containers": [entry["Id"] for entry in current.values()]}

        def binding(identity):
            if identity != resources(before):
                raise RuntimeError("replaced fixture")
            return {"resources": identity, "files": {"physical-recovery.json": "timed"}}

        for name in (
            "fixture",
            "reconciliation",
            "physical-baseline",
            "physical-recovery",
            "native-ring",
            "native-health",
            "native-statistics",
            "native-workers",
        ):
            (self.base / (name + ".json")).write_text("{}")
        self.enterContext(patch.object(control, "inventory", side_effect=lambda: state))
        self.enterContext(
            patch.object(control, "fixture_check", side_effect=lambda: state)
        )
        self.enterContext(
            patch.object(control, "rust_resources", side_effect=resources)
        )
        self.enterContext(patch.object(control, "rust_binding", side_effect=binding))
        self.enterContext(
            patch.object(
                control, "rust_receipt_paths", return_value=(self.base / "drop", None)
            )
        )
        verify = self.enterContext(
            patch.object(
                control, "verify", side_effect=lambda _: events.append("verified")
            )
        )
        command = self.enterContext(patch.object(control, "run", side_effect=run))
        compose = self.enterContext(patch.object(control, "compose"))
        return before, after, events, verify, command, compose

    def cold_reopen_result(self):
        (case,) = self.base.glob("reopen-*")
        return json.loads((case / "result.json").read_text())

    def test_cold_reopen_only_touches_bound_ids_and_verifies_before_and_after(self):
        before, after, events, _, _, compose = self.cold_reopen_fixture()
        ids = [entry["Id"] for entry in before.values()]
        cold_reopen.main()
        self.assertEqual(
            events,
            [
                "verified",
                ["docker", "stop", "--time", "30", *ids],
                ["docker", "start", *ids],
                "verified",
            ],
        )
        compose.assert_not_called()
        (case,) = self.base.glob("reopen-*")
        self.assertEqual(json.loads((case / "after.json").read_text()), after)
        self.assertTrue(self.cold_reopen_result()["passed"])

    def test_cold_reopen_refuses_linked_cleanup_intent_without_mutation(self):
        _, _, events, _, command, compose = self.cold_reopen_fixture()
        (self.base / "drop").symlink_to("missing")
        with self.assertRaisesRegex(RuntimeError, "cleanup already started"):
            cold_reopen.main()
        self.assertEqual(events, [])
        command.assert_not_called()
        compose.assert_not_called()

    def test_cold_reopen_preserves_both_original_and_restart_errors(self):
        _, _, _, _, command, compose = self.cold_reopen_fixture()
        real_run = command.side_effect

        def fail(args, **kwargs):
            if args[1] == "stop":
                real_run(args, **kwargs)
                raise RuntimeError("stop response lost")
            raise RuntimeError("restart rejected")

        command.side_effect = fail
        with self.assertRaisesRegex(RuntimeError, "stop response lost"):
            cold_reopen.main()
        result = self.cold_reopen_result()
        self.assertFalse(result["passed"])
        self.assertIn("stop response lost", result["error"])
        self.assertIn("restart rejected", result["restart_error"])
        compose.assert_not_called()

    def test_cold_reopen_never_accepts_failed_native_readback(self):
        _, _, _, verify, command, _ = self.cold_reopen_fixture()
        verify.side_effect = [None, RuntimeError("missing native block")]
        with self.assertRaisesRegex(RuntimeError, "missing native block"):
            cold_reopen.main()
        self.assertEqual(command.call_count, 2)
        self.assertFalse(self.cold_reopen_result()["passed"])
        (case,) = self.base.glob("reopen-*")
        self.assertTrue((case / "after.json").is_file())
        self.assertEqual((case / "prior-physical-recovery.json").read_text(), "{}")

    def test_cold_reopen_rejects_foreign_replacement_before_any_start(self):
        before, _, _, _, command, compose = self.cold_reopen_fixture()
        replaced = before | {"s3": {"Id": "unbound-replacement"}}
        control.inventory.side_effect = lambda: replaced if command.called else before
        with self.assertRaisesRegex(RuntimeError, "replaced fixture"):
            cold_reopen.main()
        command.assert_called_once()
        self.assertEqual(command.call_args.args[0][1], "stop")
        self.assertIn("replaced fixture", self.cold_reopen_result()["restart_error"])
        compose.assert_not_called()

    def test_cold_reopen_rejects_other_running_project_workers(self):
        _, _, _, _, command, compose = self.cold_reopen_fixture()
        control.rust_resources.side_effect = RuntimeError("Unreceipted project worker")
        with self.assertRaisesRegex(RuntimeError, "Unreceipted project worker"):
            cold_reopen.main()
        command.assert_not_called()
        compose.assert_not_called()


class MakeDriverContracts(unittest.TestCase):
    def make(self, driver, action):
        return subprocess.run(
            [
                "make",
                "-n",
                "S3_DRIVER=" + driver,
                "RESULTS_DIR=results/rust-contract",
                action,
            ],
            cwd=ROOT,
            env={"PATH": os.environ["PATH"]},
            text=True,
            capture_output=True,
            timeout=10,
        )

    def test_default_test_stays_python_and_rust_test_keeps_physical_verification(self):
        old = self.make("python", "test")
        self.assertEqual(old.returncode, 0, old.stderr)
        self.assertIn(" tools unit", old.stdout)
        self.assertIn(" tools test", old.stdout)
        self.assertNotIn("rust-lifecycle-workload", old.stdout)
        rust = self.make("rust", "test")
        self.assertEqual(rust.returncode, 0, rust.stderr)
        self.assertIn("control.py rust-test\n", rust.stdout)
        self.assertNotIn(" tools unit", rust.stdout)
        self.assertNotIn(" rust-lifecycle-workload test", rust.stdout)

    def test_rust_down_verifies_before_drop(self):
        result = self.make("rust", "down")
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertLess(
            result.stdout.index("control.py prepare-rust-drop"),
            result.stdout.index(" rust-lifecycle-workload drop"),
        )

    def test_rust_up_dry_run_does_not_execute_stage_preparation(self):
        result = self.make("rust", "up")
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn("control.py rust-prepare-runtime", result.stdout)
        self.assertIn("control.py up", result.stdout)
        self.assertNotIn("scripts/config.py", result.stdout)

    def test_cold_reopen_make_routes_remain_separate(self):
        python = self.make("python", "cold-reopen")
        rust = self.make("rust", "cold-reopen")
        self.assertEqual(python.returncode, 0, python.stderr)
        self.assertEqual(rust.returncode, 0, rust.stderr)
        self.assertNotIn("prepare_rust_workload.sh", python.stdout)
        self.assertLess(
            rust.stdout.index("prepare_rust_workload.sh"),
            rust.stdout.index("cold_reopen.py"),
        )

    def test_unqualified_workflows_and_unknown_driver_fail_during_make_parsing(self):
        for action in [
            "benchmark",
            "failover",
            "disk-failure",
            "gateway-failure",
            "multipart-failure",
            "test-production",
        ]:
            with self.subTest(action=action):
                result = self.make("rust", action)
                self.assertNotEqual(result.returncode, 0)
                self.assertIn("parity is unqualified", result.stderr)
                self.assertNotIn("docker compose", result.stdout)
        for driver in ["typo", "python rust", ""]:
            self.assertNotEqual(self.make(driver, "test").returncode, 0)

    def test_rust_disk_make_target_keeps_the_default_disk_path(self):
        result = self.make("rust", "rust-disk-failure")
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertLess(result.stdout.index("control.py driver-check"), result.stdout.index("control.py rust-disk"))
        python = self.make("python", "disk-failure")
        self.assertEqual(python.returncode, 0, python.stderr)
        self.assertIn("control.py disk", python.stdout)
        self.assertNotIn("control.py rust-disk", python.stdout)


if __name__ == "__main__":
    unittest.main()
