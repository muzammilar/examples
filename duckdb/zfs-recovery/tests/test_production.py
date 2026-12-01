import csv
import hashlib
import json
import os
import shutil
import subprocess
from pathlib import Path
import tempfile
import unittest
from unittest.mock import patch

import production


def fixture_directory(prefix="controller-test-"):
    parent = production.ROOT / ".build/controller-tests"
    if any(path.is_symlink() for path in (production.ROOT / ".build", parent)):
        raise RuntimeError("refuse symlinked controller fixture parent")
    parent.mkdir(parents=True, exist_ok=True)
    if parent.resolve() != production.ROOT.resolve() / ".build/controller-tests":
        raise RuntimeError("controller fixtures escaped owned build space")
    return tempfile.TemporaryDirectory(prefix=prefix, dir=parent)


class FixtureDirectoryTests(unittest.TestCase):
    def test_clean_checkout_fixture_parent_and_link_rejection(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory).resolve()
            with patch.object(production, "ROOT", root):
                self.assertFalse((root / "results").exists())
                with fixture_directory() as fixture:
                    self.assertTrue(
                        Path(fixture).is_relative_to(root / ".build/controller-tests")
                    )
                self.assertFalse((root / "results").exists())
            for linked in (".build", ".build/controller-tests"):
                checkout = root / ("checkout-" + str(len(linked)))
                checkout.mkdir()
                outside = root / ("outside-" + str(len(linked)))
                outside.mkdir()
                link = checkout / linked
                link.parent.mkdir(parents=True, exist_ok=True)
                link.symlink_to(outside, target_is_directory=True)
                with patch.object(production, "ROOT", checkout):
                    with self.assertRaisesRegex(RuntimeError, "symlinked"):
                        fixture_directory()
                self.assertEqual(list(outside.iterdir()), [])


class ArchiveImageTests(unittest.TestCase):
    def test_ownership_is_checked_on_the_listed_image_id(self):
        identity = "sha256:" + "a" * 64
        for label in ("true", "false"):
            with self.subTest(label=label), patch.object(
                production, "run", side_effect=[identity, label]
            ) as run:
                if label == "true":
                    self.assertEqual(production.archive_image_id(), identity)
                else:
                    with self.assertRaisesRegex(RuntimeError, "unowned"):
                        production.archive_image_id()
                self.assertEqual(run.call_args.args[0][-1], identity)
        with patch.object(production, "run", return_value="") as run:
            self.assertEqual(production.archive_image_id(), "")
            self.assertEqual(run.call_count, 1)

    def test_no_guest_is_started_without_a_selected_local_image(self):
        with (
            patch.dict(os.environ, ARCHIVE_RUNTIME="cpp"),
            patch.object(production, "archive_image_id", return_value=""),
            patch.object(production, "run") as run,
        ):
            with self.assertRaisesRegex(RuntimeError, "build the archive controller"):
                production.verify_archives()
            run.assert_not_called()

    def test_lost_launch_response_reconciles_and_fences_exact_container(self):
        primary = {"State": {"Running": True}}
        controller = {"Id": "controller-id", "State": {"Running": True}}
        stopped = {**controller, "State": {"Running": False}}
        identity = "sha256:" + "a" * 64
        with (
            tempfile.TemporaryDirectory() as directory,
            patch.object(production, "ROOT", Path(directory).resolve()),
            patch.dict(os.environ, ARCHIVE_RUNTIME="cpp", RESULTS_DIR="results/control"),
            patch.object(production, "archive_image_id", return_value=identity),
            patch.object(production, "wait_healthy"),
            patch.object(production, "state", side_effect=lambda value: value),
            patch.object(production, "inspect", side_effect=[primary, controller, stopped]),
            patch.object(production, "archive_launch_identity", return_value=controller) as find,
            patch.object(production.subprocess, "run"),
            patch.object(
                production,
                "run",
                side_effect=["primary-id", subprocess.TimeoutExpired("compose run", 60), ""],
            ) as run,
        ):
            with self.assertRaises(subprocess.TimeoutExpired):
                production.verify_archives()
            (root,) = (Path(directory) / "results/control").iterdir()
            launch = json.loads((root / "launch.json").read_text())
            self.assertEqual(launch["image"], identity)
            find.assert_called_once_with(launch["name"], "archive-controller", identity)
            self.assertEqual(run.call_args.args[0], ["docker", "stop", "-t", "30", "controller-id"])
            self.assertTrue((root / "failure.json").is_file())
            self.assertTrue((root / "launch-reconciled.json").is_file())
            self.assertFalse((root / "result.json").exists())


class BootProfileTests(unittest.TestCase):
    legacy = ["python3", "/opt/lab/boot.py"]
    native = ["/opt/lab/ducklab-vm-boot", "--run"]

    def test_selected_profile_requires_matching_existing_owners(self):
        for target, expected in (
            ("default", self.legacy),
            ("native-runtime", self.native),
        ):
            compose = {
                "name": production.PROJECT,
                "services": {
                    role: {"build": {"target": target}}
                    for role in ("primary", "standby")
                },
            }
            for actual in (self.legacy, self.native):
                with self.subTest(target=target, actual=actual):
                    config = {
                        "Entrypoint": actual,
                        "Labels": {"com.docker.compose.service": "primary"},
                    }
                    native_run = production.run
                    answers = iter([json.dumps(compose), "id"])

                    def run(command, *args, **kwargs):
                        if command[0] == "docker":
                            return next(answers)
                        return native_run(command, *args, **kwargs)

                    with (
                        patch.object(production, "run", side_effect=run),
                        patch.object(
                            production, "inspect", return_value={"Config": config}
                        ),
                    ):
                        if expected == actual:
                            production.boot_profile_check()
                        else:
                            with self.assertRaisesRegex(RuntimeError, "explicit handoff"):
                                production.boot_profile_check()

    def test_inconsistent_profile_fails_before_inspecting_owners(self):
        compose = {
            "name": production.PROJECT,
            "services": {
                "primary": {"build": {"target": "native-runtime"}},
                "standby": {"build": {"target": "python-runtime"}},
            },
        }
        native_run = production.run

        def command(argv, *args, **kwargs):
            if argv[0] == "docker":
                return json.dumps(compose)
            return native_run(argv, *args, **kwargs)

        with patch.object(production, "run", side_effect=command) as run:
            with self.assertRaisesRegex(RuntimeError, "same selected boot profile"):
                production.boot_profile_check()
            self.assertEqual(
                sum(call.args[0][0] == "docker" for call in run.call_args_list), 1
            )


class AvailabilityTests(unittest.TestCase):
    def test_outage_window_uses_start_time_and_recovery_uses_completion(self):
        with fixture_directory() as directory:
            root = Path(directory)

            def save(name, rows):
                (root / name).write_text(
                    "".join(json.dumps(row) + "\n" for row in rows)
                )

            def event(kind, start, end):
                return dict(kind=kind, started_ns=start * 10**9, ended_ns=end * 10**9)

            phases = [
                {"name": "fault", "monotonic_ns": 2 * 10**9},
                {"name": "native-recovery", "monotonic_ns": 4 * 10**9},
            ]
            records = [
                event("ok", 4, 5),
                event("ok", 1, 2),
                event("ok", 3, 4),
                event("ambiguous", 2, 3),
                event("fail", 4, 5),
                {"kind": "intent"},
            ]
            save("phases.jsonl", phases)
            save("reader.jsonl", records)
            save("writer-one.jsonl", records[:3])
            save("writer-two.jsonl", records[3:])
            result = production.availability(root)
            for role in ("writer", "reader"):
                self.assertEqual(
                    result[role],
                    {
                        "first_success_after_vm_restart_seconds_since_fault": 2.0,
                        "longest_observed_success_completion_gap_seconds": 2.0,
                        "outage_attempts": 2,
                        "outage_failed_or_ambiguous": 1,
                    },
                )

            save("reader.jsonl", records[:3])
            with self.assertRaisesRegex(
                RuntimeError, "outage/recovery observations for reader"
            ):
                production.availability(root)
            save("reader.jsonl", [*records, event("ok", 5, 4)])
            with self.assertRaisesRegex(RuntimeError, "completion precedes invocation"):
                production.availability(root)
            save("phases.jsonl", [*phases, phases[0]])
            with self.assertRaisesRegex(RuntimeError, "duplicate availability phase"):
                production.availability(root)


class ResourceTests(unittest.TestCase):
    def test_counter_rates_and_generation_reset_are_measured_separately(self):
        with fixture_directory() as directory:
            root = Path(directory)
            samples = []
            for ns, cpu, io, generation in (
                (1, 100, 20, "old"),
                (3, 500, 60, "old"),
                (4, 900, 80, "new"),
                (6, 1100, 100, "new"),
            ):
                samples.append(
                    {
                        "role": "primary",
                        "sample": {
                            "monotonic_ns": ns * 10**9,
                            "cpu.stat": f"usage_usec {cpu}\nuser_usec {cpu}\nsystem_usec 0\n",
                            "memory.current": "4096",
                            "memory.peak": "8192",
                            "process_started_ticks": generation,
                            "io.stat": f"254:0 rbytes={io} wbytes={io} rios={io} wios={io}\n",
                            "storage": {},
                        },
                    }
                )
            (root / "resources.jsonl").write_text(
                "\n".join(map(json.dumps, samples)) + "\n"
            )
            result = production.resource_summary(root)
            self.assertEqual(result["primary"]["counter_resets_excluded"], 1)
            self.assertAlmostEqual(
                result["primary"]["observed_cpu_core_seconds"], 0.0006
            )
            self.assertEqual(
                result["primary"]["block_io_by_device_counter"]["254:0:wios"],
                {"observed_delta": 60, "observed_seconds": 4, "per_second": 15},
            )
            self.assertIsNone(result["standby"]["observed_cpu_core_seconds"])
            self.assertIsNone(result["standby"]["memory_sampled_max_bytes"])

    def test_bare_device_means_zero_but_missing_device_is_unavailable(self):
        with fixture_directory() as directory:
            root = Path(directory)
            samples = [
                {
                    "role": "controller",
                    "sample": {
                        "monotonic_ns": ns * 10**9,
                        "cpu.stat": "usage_usec 0\nuser_usec 0\nsystem_usec 0\n",
                        "memory.current": "4096",
                        "memory.peak": "8192",
                        "process_started_ticks": "same",
                        "io.stat": "254:0\n",
                        "storage": {},
                    },
                }
                for ns in (1, 2)
            ]
            (root / "resources.jsonl").write_text(
                "\n".join(map(json.dumps, samples)) + "\n"
            )
            result = production.resource_summary(root)
            self.assertEqual(
                result["controller"]["block_io_by_device_counter"]["254:0:rbytes"][
                    "observed_delta"
                ],
                0,
            )
            self.assertNotIn(
                "252:0:rbytes", result["controller"]["block_io_by_device_counter"]
            )


class FixtureTests(unittest.TestCase):
    def setUp(self):
        self.binary = production.native_audit_binary()
        self.source = production.audit_source_sha256()
        self.original_run = production.run
        self.enterContext(
            patch.object(production, "native_audit_binary", return_value=self.binary)
        )
        self.enterContext(
            patch.object(production, "audit_source_sha256", return_value=self.source)
        )

    def transport(self, command, **kwargs):
        if str(command[0]) == str(self.binary):
            return self.original_run(command, **kwargs)
        self.assertEqual(command[0], "docker")
        return ""

    def test_other_results_base_is_not_skipped_for_current_fixture(self):
        with fixture_directory() as directory:
            base = Path(directory)
            result_root = base / "results"
            result_root.mkdir()
            current = {
                "primary": {"CreatedAt": "today"},
                "standby": {"CreatedAt": "today"},
            }
            (result_root / "fixture-registration-one.json").write_text(
                json.dumps({"volumes": current, "results_base": "results/runA"})
            )
            (result_root / "fixture-registration-old.json").write_text(
                json.dumps({"volumes": {"old": True}, "results_base": "results/old"})
            )
            with (
                patch.object(production, "ROOT", base),
                patch.object(production, "run", side_effect=self.transport),
                patch.object(production, "cleanup_compose_check"),
                patch.object(production, "fixture_identity", return_value=current),
                patch.dict(production.os.environ, {"RESULTS_DIR": "results/manual"}),
            ):
                self.assertEqual(
                    production.registered_bases(current), {result_root / "runA"}
                )
                with self.assertRaisesRegex(RuntimeError, "legacy ACK histories"):
                    production.teardown_guard()

    def test_registered_path_escape_is_rejected(self):
        with fixture_directory() as directory:
            base = Path(directory)
            (base / "results").mkdir()
            (base / "results" / "fixture-registration-escape.json").write_text(
                json.dumps({"volumes": {}, "results_base": "../outside"})
            )
            with patch.object(production, "ROOT", base):
                with self.assertRaisesRegex(RuntimeError, "escape"):
                    production.registered_bases({})


class RetirementTests(unittest.TestCase):
    def setUp(self):
        binary = production.native_audit_binary()
        digest = production.audit_source_sha256()
        directory = fixture_directory()
        self.addCleanup(directory.cleanup)
        root = Path(directory.name)
        (root / "results").mkdir()
        self.enterContext(patch.object(production, "ROOT", root))
        self.enterContext(
            patch.object(production, "native_audit_binary", return_value=binary)
        )
        self.enterContext(
            patch.object(production, "audit_source_sha256", return_value=digest)
        )

    def create_failed_suite(self):
        root = production.ROOT / "results/run"
        suite = root / "full-suite-case"
        suite.mkdir(parents=True)
        production.history.save(
            suite / "failure.json",
            {
                "passed": False,
                "steps": [
                    {"target": target, "exit_code": code}
                    for target, code in zip(
                        ("disk-test", "crash-test", "replica-test", "verify-archives"),
                        (0, 0, 0, 2),
                    )
                ],
            },
        )
        archive = root / "archive-verification-local"
        archive.mkdir()
        (archive / "complete.csv").write_bytes(b"header\r\ncomplete-body\r\n")
        production.history.save(
            archive / "result.json",
            {"passed": True, "csv_files": {"case": "complete.csv"}},
        )
        exports = root / "failed-native-export-partials"
        exports.mkdir()
        partial = exports / "live_case.csv"
        partial.write_bytes(b"header\r\ncomplete")
        observed = {
            "path": "/tmp/failed-export/live_case.csv",
            "bytes": partial.stat().st_size,
        }
        fenced = {
            "passed": True,
            "proc_listing_succeeded": True,
            "partial_files": [observed],
        }
        production.history.save(root / "old-export-fenced.json", fenced)
        production.history.save(
            root / "old-export-partials-preserved.json",
            fenced
            | {
                "partial_files": [
                    observed
                    | {
                        "external_path": str(partial.relative_to(production.ROOT)),
                        "sha256": production.file_sha256(partial),
                    }
                ]
            },
        )
        source = root / "failed-source"
        source.mkdir()
        freeze = root / "final-freeze.json"
        freeze.write_text("{}\n")
        original = source / "original.py"
        original.write_text("pass\n")
        production.history.save(
            source / "complete-source-provenance.json",
            {
                "passed": True,
                "original_freeze_sha256": production.file_sha256(freeze),
                "files": {"original.py": production.file_sha256(original)},
            },
        )
        return suite, archive, partial

    @staticmethod
    def native(action, suite):
        return production.reduce_audit(action, paths=(production.ROOT, suite))

    def test_changed_failed_csv_prefix_is_rejected(self):
        suite, archive, partial = self.create_failed_suite()
        evidence = self.native("prepare-retirement", suite)
        self.assertEqual(
            evidence["failed_prefixes_verified"][0]["bytes"], partial.stat().st_size
        )
        complete = archive / "complete.csv"
        complete.write_bytes(complete.read_bytes().replace(b"complete", b"altered!"))
        with self.assertRaisesRegex(RuntimeError, "differs from verified"):
            self.native("prepare-retirement", suite)

    def test_replay_checks_completeness_scope_and_original_negative_verdict(self):
        suite, _, _ = self.create_failed_suite()
        first = suite.parent / "archive-controller-first"
        first.mkdir()
        production.history.save(first / "failure.json", {"passed": False})
        evidence = self.native("prepare-retirement", suite)
        volumes = {
            "primary": {"Name": "lab_primary"},
            "standby": {"Name": "lab_standby"},
        }
        registration = production.ROOT / "results/fixture-registration-test.json"
        production.history.save(
            registration, {"volumes": volumes, "results_base": "results/run"}
        )
        relative = str(registration.relative_to(production.ROOT))
        evidence["evidence_sha256"][relative] = production.file_sha256(registration)
        node = {
            "main_pid": "0",
            "service": "inactive",
            "processes": {
                "helpers": [],
                "servers": [],
                "healthy_proc_listing": True,
            },
        }
        receipt = evidence | {
            "status": "failed-but-archived",
            "passed": False,
            "utc_ns": 100,
            "suite": str(suite.relative_to(production.ROOT)),
            "volumes": volumes,
            "registrations": [relative],
            "native_fences": {
                "passed": True,
                "nodes": {"primary": node, "standby": node},
            },
        }
        path = suite / "retirement.json"
        production.history.save(path, receipt)
        self.assertEqual(self.native("validate-retirement", suite), receipt)
        later = suite.parent / "archive-verification-later"
        later.mkdir()
        production.history.save(later / "failure.json", {"passed": False})
        with self.assertRaisesRegex(RuntimeError, "evidence inventory differs"):
            self.native("validate-retirement", suite)
        production.history.save(later / "started.json", {"utc_ns": 100})
        with self.assertRaisesRegex(RuntimeError, "evidence inventory differs"):
            self.native("validate-retirement", suite)
        (later / "started.json").write_text(json.dumps({"utc_ns": 101}))
        self.assertEqual(self.native("validate-retirement", suite), receipt)
        other = later.rename(suite.parent / "archive-unrecognized-later")
        with self.assertRaisesRegex(RuntimeError, "evidence inventory differs"):
            self.native("validate-retirement", suite)
        other.rename(later)
        (later / "failure.json").unlink()
        (later / "failure.json").symlink_to(first / "failure.json")
        with self.assertRaisesRegex(RuntimeError, "linked retirement evidence"):
            self.native("validate-retirement", suite)
        (later / "failure.json").unlink()
        production.history.save(later / "failure.json", {"passed": False})
        production.history.save(first / "started.json", {"utc_ns": 101})
        with self.assertRaisesRegex(RuntimeError, "evidence inventory differs"):
            self.native("validate-retirement", suite)
        (first / "started.json").unlink()
        with self.assertRaisesRegex(RuntimeError, "already has a retirement receipt"):
            self.native("prepare-retirement", suite)
        omitted = {
            k: v
            for k, v in evidence["evidence_sha256"].items()
            if not k.endswith("old-export-fenced.json")
        }
        path.write_text(json.dumps(receipt | {"evidence_sha256": omitted}))
        with self.assertRaisesRegex(RuntimeError, "evidence inventory differs"):
            self.native("validate-retirement", suite)
        path.write_text(json.dumps(receipt | {"passed": True}))
        with self.assertRaisesRegex(RuntimeError, "invalid failed-suite retirement"):
            self.native("validate-retirement", suite)

    def test_changed_failed_suite_evidence_blocks_retirement_replay(self):
        with tempfile.TemporaryDirectory(dir=production.ROOT / "results") as directory:
            suite = Path(directory)
            source = suite / "failure.json"
            source.write_text("original failure")
            value = {
                "status": "failed-but-archived",
                "passed": False,
                "suite": str(suite.relative_to(production.ROOT)),
                "evidence_sha256": {
                    str(source.relative_to(production.ROOT)): production.file_sha256(
                        source
                    )
                },
            }
            (suite / "retirement.json").write_text(json.dumps(value))
            source.write_text("hidden failure")
            with self.assertRaisesRegex(RuntimeError, "failure evidence changed"):
                production.validate_retirement(suite)

    def test_retirement_cannot_dispose_an_earlier_stage_failure(self):
        with tempfile.TemporaryDirectory(
            prefix="full-suite-", dir=production.ROOT / "results"
        ) as directory:
            suite = Path(directory)
            (suite / "failure.json").write_text(
                json.dumps({"steps": [{"target": "disk-test", "exit_code": 1}]})
            )
            with (
                patch.object(production, "fixture_identity") as identity,
                self.assertRaisesRegex(RuntimeError, "diagnosed final export"),
            ):
                production.retire_failed_suite(suite)
            identity.assert_not_called()


class NativeLiveCaseTests(unittest.TestCase):
    def test_qualified_body_and_controller_receipt_must_match(self):
        binary = production.native_audit_binary()
        with fixture_directory() as temporary:
            owner = Path(temporary)
            case = owner / "results/manual/live" / ("a" * 32)
            case.mkdir(parents=True)
            config = {
                "rows": 2,
                "customers": 2,
                "clients": 1,
                "batch_rows": 1,
                "source_sha256": {"fixture.py": "b" * 64},
            }
            config_path = case / "config.json"
            production.history.save(config_path, config)
            config_bytes = config_path.read_bytes()
            (case / "writer-0.jsonl").touch()
            (case / "reader.jsonl").touch()
            csv_path = case / "rows.csv"
            with csv_path.open("w", newline="") as stream:
                writer = csv.writer(stream)
                writer.writerow(
                    [
                        "event_id",
                        "customer_id",
                        "amount_cents",
                        "payload",
                        "batch_start",
                        "batch_end",
                    ]
                )
                writer.writerows(
                    production.history.body(identity, 0, 2, 2) for identity in range(2)
                )
            proof = production.history.reconcile(csv_path, case, config)
            result = case / "result.json"
            host = case / "host-result.json"

            def save_result(value):
                result.write_text(json.dumps(value) + "\n")
                host.write_text(
                    json.dumps(
                        {
                            "passed": True,
                            "source_sha256": config["source_sha256"],
                            "config_sha256": hashlib.sha256(config_bytes).hexdigest(),
                            "result_sha256": hashlib.sha256(
                                result.read_bytes()
                            ).hexdigest(),
                        }
                    )
                    + "\n"
                )

            def replay():
                return subprocess.run(
                    [binary, "verify-live-case", owner, case],
                    capture_output=True,
                    text=True,
                )

            def publication():
                return subprocess.run(
                    [binary, "live-publication", owner, case],
                    input=json.dumps({"source_sha256": config["source_sha256"]}),
                    capture_output=True,
                    text=True,
                )

            saved = {"passed": True, "proof": proof}
            save_result(saved)
            passed = replay()
            self.assertEqual(passed.returncode, 0, passed.stderr)
            self.assertEqual(json.loads(passed.stdout)["rows_verified"], 2)
            self.assertIn("at least one million seed rows", publication().stderr)
            config_path.write_text(
                json.dumps(dict(config, source_sha256={"other.py": "c" * 64}))
            )
            self.assertIn("recorded live sources differ", replay().stderr)
            config_path.write_text(json.dumps(dict(config, delay_seconds=3)))
            self.assertIn("recorded live configuration changed", replay().stderr)
            config_path.write_bytes(config_bytes)
            drift = case / "configuration-drift.json"
            drift.write_text('{"passed":false,"functional_proof_preserved":true}\n')
            self.assertTrue(json.loads(replay().stdout)["configuration_drift"])
            self.assertIn("configuration drift blocks publication", publication().stderr)
            drift.unlink()
            result.write_bytes(result.read_bytes() + b" ")
            self.assertIn("controller result changed", replay().stderr)
            self.assertIn("controller result changed", publication().stderr)

            save_result(dict(saved, passed=False))
            self.assertIn("failed live case", replay().stderr)
            save_result(
                dict(saved, prior_cases=[{"case": "../foreign", "proof": proof}])
            )
            self.assertIn("invalid or duplicate prior", replay().stderr)
            save_result(saved)
            (case / "reader.jsonl").write_bytes(b'{"kind":"fail"}\0invalid\n')
            self.assertIn("invalid history record bytes", replay().stderr)


class NativePublicationTests(unittest.TestCase):
    def test_source_change_during_qualification_refuses_to_write(self):
        case = production.ROOT / "results/manual/live" / ("a" * 32)
        sources = {"scripts/production.py": "a" * 64}
        changed = {"scripts/production.py": "b" * 64}
        with (
            patch.object(production, "source_hashes", side_effect=[sources, changed]),
            patch.object(production, "reduce_audit", return_value={"passed": True}) as verify,
            patch.object(production.history, "save") as write,
        ):
            with self.assertRaisesRegex(RuntimeError, "tested sources changed"):
                production.publish(case)
        verify.assert_called_once_with(
            "live-publication", {"source_sha256": sources},
            paths=(production.ROOT, case), timeout=900,
        )
        write.assert_not_called()

    def test_failed_replacement_preserves_the_previous_report(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory).resolve()
            reports = root / "reports"
            reports.mkdir()
            previous = reports / "LIVE_RECOVERY_RESULTS.json"
            previous.write_text('{"historical":true}\n')
            with (
                patch.object(production, "ROOT", root),
                patch.object(production, "source_hashes", return_value={}),
                patch.object(production, "reduce_audit", return_value={"passed": True}),
                patch.object(Path, "replace", side_effect=OSError("interrupted")),
            ):
                with self.assertRaisesRegex(OSError, "interrupted"):
                    production.publish(root / "results/case")
            self.assertEqual(previous.read_text(), '{"historical":true}\n')
            self.assertEqual(list(reports.iterdir()), [previous])


class NativeArchiveReplayTests(unittest.TestCase):
    def fixture(self, base):
        archive = base / "archive"
        archive.mkdir()
        ranges = {
            "disk": [(0, 40)],
            "seed": [(0, 20)],
            "live": [(20, 30)],
            "fault": [(30, 32), (34, 36)],
            "promoted": [(40, 60)],
        }
        for label, intervals in ranges.items():
            (base / (label + "-0.jsonl")).write_text(
                "".join(
                    json.dumps({"first_id": first, "end_id": end}) + "\n"
                    for first, end in intervals
                )
            )
        (base / "replica-test.json").write_text(
            json.dumps(
                {
                    "configured_rows": 40,
                    "batch_rows": 2,
                    "promoted": {"missing_by_phase": {"fault": 4}},
                }
            )
        )
        columns = [
            "event_id",
            "customer_id",
            "amount_cents",
            "batch_start",
            "batch_end",
        ]
        for name, intervals in (
            ("disk", ranges["disk"]),
            ("source", ranges["seed"] + ranges["live"] + ranges["fault"]),
            ("destination", ranges["seed"] + ranges["live"] + ranges["promoted"]),
        ):
            with (archive / (name + ".csv")).open("w", newline="") as stream:
                writer = csv.writer(stream)
                writer.writerow(columns)
                writer.writerows(
                    (identity, identity % 2, identity + 1, first, end)
                    for first, end in intervals
                    for identity in range(first, end)
                )
        case = "0123456789abcdef0123456789abcdef"
        live = base / "live" / case
        live.mkdir(parents=True)
        config = {
            "rows": 4,
            "customers": 2,
            "clients": 1,
            "batch_rows": 2,
            "table": "live_" + case,
        }
        (live / "config.json").write_text(json.dumps(config))
        (live / "generation.json").write_text('{"dataset_guid":"fixture"}')
        intent = {"kind": "intent", "first": 4, "end": 6, "worker": 0, "seq": 1}
        ack = dict(intent, kind="ok", ended_ns=10)
        (live / "writer-0.jsonl").write_text(
            json.dumps(intent) + "\n" + json.dumps(ack) + "\n"
        )
        (live / "reader.jsonl").write_text("")
        with (archive / "live.csv").open("w", newline="") as stream:
            writer = csv.writer(stream)
            writer.writerow(columns[:3] + ["payload"] + columns[3:])
            writer.writerows(
                production.history.body(i, 0 if i < 4 else 4, 4 if i < 4 else 6, 2)
                for i in range(6)
            )
        data = {
            "passed": True,
            "history_sha256": production.history.witness_hashes(base),
            "parameters": {"customers": 2, "rows": 40},
            "csv_files": {
                "legacy-disk": "disk.csv",
                case: "live.csv",
                "fenced-primary-source": "source.csv",
                "promoted-standby": "destination.csv",
            },
            "historical_cases": [
                {
                    "case": "legacy-disk",
                    "proof": production.history.reconcile_legacy(
                        archive / "disk.csv", base, ["disk"], 2
                    ),
                },
                {
                    "case": case,
                    "proof": production.history.reconcile(
                        archive / "live.csv", live, config
                    ),
                },
            ],
            "fenced_primary_source": production.history.reconcile_legacy(
                archive / "source.csv", base, ["seed", "live", "fault"], 2
            ),
            "promoted_standby": production.history.reconcile_legacy(
                archive / "destination.csv",
                base,
                ["seed", "live", "fault", "promoted"],
                2,
                missing_labels=["fault"],
            ),
        }
        (archive / "result.json").write_text(json.dumps(data))
        return archive, data

    def test_native_entry_replays_and_rejects_corruption_or_omitted_case(self):
        with fixture_directory() as directory:
            archive, data = self.fixture(Path(directory))
            production.history.verify_replica_witnesses(archive.parent, 40)
            self.assertIs(production.replay_archive(archive)["passed"], True)
            body = (archive / "live.csv").read_bytes()
            (archive / "live.csv").write_bytes(body.replace(b"0,0,1,", b"0,0,9,", 1))
            with self.assertRaisesRegex(RuntimeError, "native archive replay exited"):
                production.replay_archive(archive)
            (archive / "live.csv").write_bytes(body)
            data["historical_cases"].pop()
            del data["csv_files"]["0123456789abcdef0123456789abcdef"]
            (archive / "live.csv").unlink()
            (archive / "result.json").write_text(json.dumps(data))
            with self.assertRaisesRegex(RuntimeError, "native archive replay exited"):
                production.replay_archive(archive)
            self.assertTrue(
                (
                    archive.parent
                    / "live/0123456789abcdef0123456789abcdef/writer-0.jsonl"
                ).exists()
            )

    def test_native_entry_rejects_disk_only_archive_with_empty_replica_exports(self):
        with fixture_directory() as directory:
            archive, data = self.fixture(Path(directory))
            for label in ("seed", "live", "fault", "promoted"):
                (archive.parent / (label + "-0.jsonl")).unlink()
            for role, name, labels in (
                ("fenced_primary_source", "source", ["seed", "live", "fault"]),
                (
                    "promoted_standby",
                    "destination",
                    ["seed", "live", "fault", "promoted"],
                ),
            ):
                path = archive / (name + ".csv")
                path.write_bytes(path.read_bytes().splitlines(keepends=True)[0])
                data[role] = production.history.reconcile_legacy(
                    path, archive.parent, labels, 2
                )
            data["history_sha256"] = production.history.witness_hashes(archive.parent)
            (archive / "result.json").write_text(json.dumps(data))
            with self.assertRaisesRegex(RuntimeError, "incomplete replica seed"):
                production.history.verify_replica_witnesses(archive.parent, 40)
            with self.assertRaisesRegex(RuntimeError, "incomplete replica seed"):
                production.replay_archive(archive)

    def test_native_entry_rejects_failed_or_escaped_archive(self):
        with fixture_directory() as directory:
            archive, data = self.fixture(Path(directory))
            (archive / "failure.json").write_text('{"passed":false}')
            with self.assertRaisesRegex(RuntimeError, "native archive replay exited"):
                production.replay_archive(archive)
            (archive / "failure.json").unlink()
            data["csv_files"]["legacy-disk"] = "../disk-0.jsonl"
            (archive / "result.json").write_text(json.dumps(data))
            with self.assertRaisesRegex(RuntimeError, "native archive replay exited"):
                production.replay_archive(archive)

    def test_native_entry_requires_an_executable(self):
        with fixture_directory() as directory:
            root = Path(directory)
            with patch.object(production, "ROOT", root), patch.object(
                production.subprocess, "run"
            ) as run:
                with self.assertRaisesRegex(RuntimeError, "native-build"):
                    production.replay_archive(root)
                run.assert_not_called()

    def test_edited_source_bytes_fail_with_equal_or_older_mtime(self):
        original = production.ROOT
        for name, delta in (
            (name, delta)
            for name in (
                "history.cpp",
                "history.hpp",
                "CMakeLists.txt",
                "resource_summary.cpp",
            )
            for delta in (0, -1_000_000_000)
        ):
            with self.subTest(name=name, delta=delta), fixture_directory() as directory:
                root = Path(directory)
                source = root / "recovery-audit"
                source.mkdir()
                for input_name in production.AUDIT_SOURCES:
                    shutil.copy2(
                        original / "recovery-audit" / input_name, source / input_name
                    )
                binary = root / ".build/recovery-audit/ducklab-history"
                binary.parent.mkdir(parents=True)
                shutil.copy2(original / ".build/recovery-audit/ducklab-history", binary)
                archive, _ = self.fixture(root)
                with patch.object(production, "ROOT", root):
                    self.assertIs(production.replay_archive(archive)["passed"], True)
                    self.assertEqual(
                        production.resource_summary(root, [])["primary"]["samples"], 0
                    )
                    edited = source / name
                    previous = edited.stat()
                    edited.write_bytes(
                        edited.read_bytes() + b"\n// changed source fixture\n"
                    )
                    os.utime(
                        edited, ns=(previous.st_atime_ns, previous.st_mtime_ns + delta)
                    )
                    self.assertEqual(
                        edited.stat().st_mtime_ns, previous.st_mtime_ns + delta
                    )
                    with self.assertRaisesRegex(RuntimeError, "source content differs"):
                        production.replay_archive(archive)
                    with self.assertRaisesRegex(
                        RuntimeError, "differs from current source"
                    ):
                        production.resource_summary(root, [])

    def test_make_refuses_linked_build_parents_before_cmake(self):
        makefile = production.ROOT / "Makefile"
        for linked in (".build", ".build/recovery-audit"):
            with self.subTest(linked=linked), fixture_directory() as directory:
                base = Path(directory)
                root, outside, tools = (
                    base / name for name in ("example", "outside", "bin")
                )
                root.mkdir()
                outside.mkdir()
                tools.mkdir()
                marker = outside / "cmake-was-invoked"
                cmake = tools / "cmake"
                cmake.write_text('#!/bin/sh\n: > "$DUCKLAB_TEST_CMAKE_MARKER"\n')
                cmake.chmod(0o755)
                link = root / linked
                link.parent.mkdir(exist_ok=True)
                link.symlink_to(outside, target_is_directory=True)
                environment = dict(
                    os.environ,
                    PATH=str(tools) + os.pathsep + os.environ["PATH"],
                    DUCKLAB_TEST_CMAKE_MARKER=str(marker),
                )
                result = subprocess.run(
                    ["make", "-f", str(makefile), "native-build"],
                    cwd=root,
                    env=environment,
                    text=True,
                    capture_output=True,
                    timeout=10,
                )
                self.assertNotEqual(result.returncode, 0)
                self.assertIn(
                    "Refuse linked native build path", result.stdout + result.stderr
                )
                self.assertFalse(marker.exists())
                self.assertEqual(list(outside.iterdir()), [])

    def test_direct_native_entry_rejects_linked_runner_and_parents(self):
        for linked in (
            ".build",
            ".build/recovery-audit",
            ".build/recovery-audit/ducklab-history",
        ):
            with self.subTest(linked=linked), fixture_directory() as directory:
                base = Path(directory)
                root, outside = base / "example", base / "outside"
                root.mkdir()
                outside.mkdir()
                link = root / linked
                link.parent.mkdir(parents=True, exist_ok=True)
                target = outside
                if linked.endswith("ducklab-history"):
                    target = outside / "runner"
                    target.write_text("not executed")
                    target.chmod(0o755)
                link.symlink_to(target, target_is_directory=target.is_dir())
                with patch.object(production, "ROOT", root), patch.object(
                    production.subprocess, "run"
                ) as run:
                    with self.assertRaisesRegex(RuntimeError, "symlinked"):
                        production.replay_archive(root)
                    run.assert_not_called()

    def test_native_entry_requires_exact_json_and_successful_bounded_exit(self):
        scope = "Offline replay only; no native fencing, fixture registration or teardown authorization."
        with fixture_directory() as directory:
            archive, _ = self.fixture(Path(directory))
            response = production.replay_archive(archive)
            valid = json.dumps(response)
            for stdout, stderr in (
                ("not json", ""),
                ("[]", ""),
                (json.dumps(dict(response, passed=1)), ""),
                (json.dumps(dict(response, passed=False)), ""),
                (json.dumps(dict(response, scope="wrong")), ""),
                (json.dumps(dict(response, extra=True)), ""),
                (
                    '{"passed":false,"passed":true,"scope":' + json.dumps(scope) + "}",
                    "",
                ),
                (json.dumps(dict(response, source_sha256="0" * 64)), ""),
                (valid, "unexpected stderr"),
            ):
                with self.subTest(stdout=stdout), patch.object(
                    production.subprocess,
                    "run",
                    return_value=subprocess.CompletedProcess([], 0, stdout, stderr),
                ):
                    with self.assertRaises((RuntimeError, ValueError)):
                        production.replay_archive(archive)
            for failure in (
                subprocess.CalledProcessError(
                    1, ["native"], output=valid, stderr="proof mismatch"
                ),
                subprocess.TimeoutExpired(["native"], 120),
            ):
                with patch.object(production.subprocess, "run", side_effect=failure):
                    expected = (
                        RuntimeError
                        if isinstance(failure, subprocess.CalledProcessError)
                        else subprocess.TimeoutExpired
                    )
                    with self.assertRaises(expected) as caught:
                        production.replay_archive(archive)
                    if isinstance(failure, subprocess.CalledProcessError):
                        self.assertIn("proof mismatch", str(caught.exception))
            with patch.object(
                production.subprocess,
                "run",
                return_value=subprocess.CompletedProcess([], 0, valid, ""),
            ) as run:
                self.assertIs(production.replay_archive(archive)["passed"], True)
                self.assertTrue(run.call_args.kwargs["check"])
                self.assertEqual(run.call_args.kwargs["timeout"], 120)
                self.assertEqual(
                    run.call_args.args[0][1:],
                    ["replay-archive", str(archive.resolve())],
                )


if __name__ == "__main__":
    unittest.main()
