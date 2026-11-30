"""Offline completion qualification; saved/fake receipts, no Make or guests."""

import copy
import json
import os
import shutil
from pathlib import Path
from types import SimpleNamespace
from unittest.mock import patch
import unittest

import production
from test_production import fixture_directory


class SuiteCompletionTests(unittest.TestCase):
    def setUp(self):
        self.temporary = fixture_directory("suite-completion-")
        self.addCleanup(self.temporary.cleanup)
        self.owner = Path(self.temporary.name)
        self.suite = self.owner / "results/suite"
        self.suite.mkdir(parents=True)
        self.sources = {"scripts/production.py": "a" * 64}
        self.targets = ["disk-test", "crash-test", "replica-test", "verify-archives"]
        self.config = {
            "source_sha256": self.sources,
            "targets": self.targets,
            "rows": 1,
        }
        self.save("config.json", self.config)
        self.steps = []
        for name in self.targets:
            step = {"target": name, "wall_ns": 1, "exit_code": 0}
            self.steps.append(step)
            self.save(name + ".json", step)
            (self.suite / (name + ".log")).write_text("owned helper completed\n")
        # Use the real native resource fold on ordinary raw sampler records.
        self.records = []
        for index in (1, 2):
            for role in ("primary", "standby", "controller"):
                sample = {
                    "id": role,
                    "utc_ns": index * 1000000000,
                    "monotonic_ns": index * 1000000000,
                    "cpu.stat": f"usage_usec {index * 1000}\nuser_usec {index * 1000}\nsystem_usec 0\n",
                    "memory.current": "1024",
                    "memory.peak": "2048",
                    "memory.events": "oom 0\noom_kill 0\n",
                    "cpu.max": "200000 100000",
                    "memory.max": "4096",
                    "memory.swap.max": "0",
                    "io.stat": "",
                    "network": "",
                    "process_started_ticks": "1",
                    "storage": {},
                }
                self.records.append({"role": role, "sample": sample})
        (self.suite / "resources.jsonl").write_text(
            "".join(json.dumps(row) + "\n" for row in self.records)
        )
        self.save("resource-summary.json", production.resource_summary(self.suite))

    def save(self, name, value):
        (self.suite / name).write_text(json.dumps(value))

    def check(self, sources=None):
        return production.reduce_audit(
            "suite-completion",
            {
                "config": self.config,
                "steps": self.steps,
                "source_sha256": self.sources if sources is None else sources,
            },
            paths=(self.owner, self.suite),
        )

    def test_complete_receipts_preserve_exact_result(self):
        self.assertEqual(self.check(), {"passed": True, "steps": self.steps})
        self.assertFalse((self.suite / "result.json").exists())

    def test_failure_artifacts_never_become_success(self):
        for name in ("failure.json", "finalization-failure.json"):
            with self.subTest(name=name):
                self.save(name, {"passed": False, "error": "original failure"})
                with self.assertRaisesRegex(RuntimeError, "preserved failure"):
                    self.check()
                self.assertEqual(
                    json.loads((self.suite / name).read_text())["passed"], False
                )
                (self.suite / name).unlink()

    def test_existing_failed_or_changed_verdict_is_preserved(self):
        self.save("result.json", {"passed": False, "steps": self.steps})
        with self.assertRaisesRegex(RuntimeError, "recorded verdict"):
            self.check()
        self.assertIs(
            json.loads((self.suite / "result.json").read_text())["passed"], False
        )
        self.save("result.json", {"passed": True, "steps": self.steps})
        self.assertEqual(self.check(), {"passed": True, "steps": self.steps})

    def test_source_drift_failed_receipt_and_missing_log_reject(self):
        with self.assertRaisesRegex(RuntimeError, "source changed"):
            self.check({"scripts/production.py": "b" * 64})
        self.save("verify-archives.json", self.steps[-1] | {"exit_code": 2})
        with self.assertRaisesRegex(RuntimeError, "host-observed"):
            self.check()
        self.save("verify-archives.json", self.steps[-1])
        (self.suite / "verify-archives.log").unlink()
        with self.assertRaisesRegex(RuntimeError, "missing or nonregular"):
            self.check()

    def test_target_roster_and_raw_resource_damage_reject(self):
        config = json.loads((self.suite / "config.json").read_text())
        self.save("config.json", config | {"targets": self.targets[:-1]})
        with self.assertRaisesRegex(RuntimeError, "config differs"):
            self.check()
        self.save("config.json", config)
        summary = json.loads((self.suite / "resource-summary.json").read_text())
        changed = copy.deepcopy(summary)
        changed["primary"]["memory_sampled_max_bytes"] = 99
        self.save("resource-summary.json", changed)
        with self.assertRaisesRegex(RuntimeError, "differs from raw"):
            self.check()
        self.save("resource-summary.json", summary)
        with (self.suite / "resources.jsonl").open("ab") as stream:
            stream.write(b'{"role":')
        with self.assertRaisesRegex(RuntimeError, "incomplete history"):
            self.check()

    def test_duplicate_receipt_fields_and_absent_role_reject(self):
        (self.suite / "disk-test.json").write_text(
            '{"target":"disk-test","wall_ns":1,"exit_code":2,"exit_code":0}'
        )
        with self.assertRaisesRegex(RuntimeError, "duplicate suite"):
            self.check()
        self.save("disk-test.json", self.steps[0])
        retained = [row for row in self.records if row["role"] != "controller"]
        (self.suite / "resources.jsonl").write_text(
            "".join(json.dumps(row) + "\n" for row in retained)
        )
        self.save("resource-summary.json", production.resource_summary(self.suite))
        with self.assertRaisesRegex(RuntimeError, "active-role"):
            self.check()

    def test_live_binding_rejects_changed_requested_types_and_receipts(self):
        for field, value in (("rows", 2), ("rows", 1.0), ("archive_runtime", "cpp")):
            self.save("config.json", self.config | {field: value})
            with self.assertRaisesRegex(RuntimeError, "config differs"):
                self.check()
        self.save("config.json", self.config)
        for changes in ({"wall_ns": 2}, {"wall_ns": 1.0}, {"exit_code": 0.0}):
            self.save("disk-test.json", self.steps[0] | changes)
            with self.assertRaisesRegex(RuntimeError, "host-observed"):
                self.check()

    def test_genuine_saved_suite_mutations_reject_live_and_replay_is_explicit(self):
        source = (
            production.ROOT
            / "results/native-packaged-20261129/full-suite-d6776463a61d448fa1087d0c92af3dec"
        )
        if not source.is_dir():
            self.skipTest("authentic ignored suite is unavailable in a clean checkout")
        suite = self.owner / "results/authentic"
        shutil.copytree(source, suite)
        config = json.loads((suite / "config.json").read_text())
        result = json.loads((suite / "result.json").read_text())
        request = {
            "config": config,
            "steps": result["steps"],
            "source_sha256": config["source_sha256"],
        }

        def invoke(action, body):
            return production.reduce_audit(action, body, paths=(self.owner, suite))

        self.assertEqual(
            invoke("suite-replay", {"source_sha256": config["source_sha256"]}), result
        )
        with self.assertRaises(RuntimeError):
            invoke("suite-completion", {"source_sha256": config["source_sha256"]})
        (suite / "config.json").write_text(json.dumps(config | {"rows": 1}))
        with self.assertRaisesRegex(RuntimeError, "config differs"):
            invoke("suite-completion", request)
        (suite / "config.json").write_text(json.dumps(config))
        (suite / "result.json").unlink()
        with self.assertRaisesRegex(RuntimeError, "existing recorded result"):
            invoke("suite-replay", {"source_sha256": config["source_sha256"]})
        step = json.loads((suite / "disk-test.json").read_text())
        (suite / "disk-test.json").write_text(json.dumps(step | {"wall_ns": 1}))
        (suite / "disk-test.log").write_text("simulated failed target diagnostic\n")
        with self.assertRaisesRegex(RuntimeError, "host-observed"):
            invoke("suite-completion", request)

    def test_guest_and_collector_admission_preserve_original_exceptions(self):
        for stage in ("guest", "stopped", "collector"):
            for broken_evidence in (False, True):
                with self.subTest(stage=stage, broken_evidence=broken_evidence):
                    original = RuntimeError(stage + " admission failed")
                    label = stage + str(broken_evidence)
                    real_save = production.history.save

                    def save(path, value):
                        if broken_evidence and path.name == "failure.json":
                            raise OSError("evidence disk failed")
                        real_save(path, value)

                    with (
                        patch.object(production, "ROOT", self.owner),
                        patch.object(production, "key_path_check"),
                        patch.object(production, "history_image_preflight"),
                        patch.object(
                            production, "source_hashes", return_value=self.sources
                        ),
                        patch.object(
                            production,
                            "inspect",
                            side_effect=original if stage == "guest" else None,
                            return_value={"State": {"Running": stage != "stopped"}},
                        ),
                        patch.object(
                            production, "Resources", side_effect=original
                        ) as collector,
                        patch.object(production.history, "save", side_effect=save),
                        patch.dict(
                            os.environ,
                            ARCHIVE_RUNTIME="python",
                            RESULTS_DIR="results/" + label,
                        ),
                    ):
                        with self.assertRaises(RuntimeError) as raised:
                            production.full_test()
                    if stage != "stopped":
                        self.assertIs(raised.exception, original)
                    else:
                        original = raised.exception
                        self.assertIn("requires both provisioned guests", str(original))
                    if stage in ("guest", "stopped"):
                        collector.assert_not_called()
                    (suite,) = (self.owner / "results" / label).iterdir()
                    self.assertTrue((suite / "config.json").is_file())
                    self.assertFalse((suite / "result.json").exists())
                    if broken_evidence:
                        self.assertIn(
                            "could not preserve failure.json", original.__notes__[0]
                        )
                    else:
                        failure = json.loads((suite / "failure.json").read_text())
                        self.assertIs(failure["passed"], False)
                        self.assertEqual(failure["steps"], [])
                        self.assertIn(str(original), failure["error"])

    def test_actual_full_suite_entry_qualifies_fake_make_receipts(self):
        self.full_suite_entry()

    def test_actual_full_suite_entry_preserves_qualification_failure(self):
        self.full_suite_entry(source_drift=True)

    def test_actual_full_suite_entry_preserves_finalization_failure(self):
        self.full_suite_entry(missing_role=True)

    def full_suite_entry(self, missing_role=False, source_drift=False):
        binary = production.native_audit_binary()
        identity = production.audit_identity(binary)
        real_popen = production.subprocess.Popen
        commands = []
        source_calls = 0

        def source_hashes(**_):
            nonlocal source_calls
            source_calls += 1
            if source_drift and source_calls > 1:
                return {"scripts/production.py": "b" * 64}
            return self.sources

        def make(command, **options):
            if command[0] != "make":
                return real_popen(command, **options)
            commands.append(command)
            options["stdout"].write("offline fake target completed\n")
            return SimpleNamespace(returncode=0, wait=lambda **_: 0)

        def resources(root, _names):
            def finish():
                (root / "resources.jsonl").write_text(
                    "".join(
                        json.dumps(row) + "\n"
                        for row in self.records
                        if not missing_role or row["role"] != "controller"
                    )
                )

            return SimpleNamespace(finish=finish)

        with (
            patch.object(production, "ROOT", self.owner),
            patch.object(production, "native_audit_binary", return_value=binary),
            patch.object(production, "audit_identity", return_value=identity),
            patch.object(production, "key_path_check"),
            patch.object(production, "history_image_preflight"),
            patch.object(production, "source_hashes", side_effect=source_hashes),
            patch.object(
                production, "inspect", return_value={"State": {"Running": True}}
            ),
            patch.object(production, "Resources", side_effect=resources),
            patch.object(production.subprocess, "Popen", side_effect=make),
            patch.dict(
                os.environ, ARCHIVE_RUNTIME="python", RESULTS_DIR="results/entry"
            ),
        ):
            if missing_role or source_drift:
                with self.assertRaisesRegex(
                    RuntimeError, "active-role" if missing_role else "source changed"
                ):
                    production.full_test()
            else:
                production.full_test()
        self.assertEqual(commands, [["make", target] for target in self.targets])
        (suite,) = (self.owner / "results/entry").iterdir()
        if missing_role or source_drift:
            name = "finalization-failure.json" if missing_role else "failure.json"
            failure = json.loads((suite / name).read_text())
            self.assertIs(failure["passed"], False)
            self.assertIn(
                "active-role" if missing_role else "source changed", failure["error"]
            )
            self.assertFalse((suite / "result.json").exists())
            return
        result = json.loads((suite / "result.json").read_text())
        self.assertIs(result["passed"], True)
        self.assertEqual([step["target"] for step in result["steps"]], self.targets)
        self.assertFalse((suite / "failure.json").exists())

    def test_linked_evidence_and_parent_reject(self):
        path = self.suite / "disk-test.log"
        path.unlink()
        path.symlink_to(self.suite / "crash-test.log")
        with self.assertRaisesRegex(RuntimeError, "linked suite"):
            self.check()
        path.unlink()
        path.write_text("completed\n")
        real = self.owner / "real-results"
        self.suite.parent.rename(real)
        self.suite.parent.symlink_to(real, target_is_directory=True)
        with self.assertRaisesRegex(RuntimeError, "linked suite"):
            self.check()
        self.suite.parent.unlink()
        real.rename(self.suite.parent)


if __name__ == "__main__":
    unittest.main()
