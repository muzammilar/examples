"""Teardown must fail before mutation when acknowledgement/ownership checks fail."""

import hashlib
import copy
import importlib.util
import json
from pathlib import Path
import subprocess
import sys
import tempfile
from types import SimpleNamespace
import unittest
from unittest.mock import Mock, patch


class TeardownSafety(unittest.TestCase):
    def setUp(self):
        self.native_run = subprocess.run
        self.native_output = subprocess.check_output
        self.temporary = tempfile.TemporaryDirectory()
        self.root = Path(self.temporary.name).resolve()
        self.command = Mock(
            side_effect=lambda *args: SimpleNamespace(
                stdout=(
                    ""
                    if any(
                        str(arg).startswith(("clickstack-", "signoz-", "grafana"))
                        or str(arg) in ["prometheus", "loki", "tempo"]
                        for arg in args
                    )
                    else "a" * 64
                )
            )
        )
        self.readback = Mock()
        self.fence = Mock()
        self.owned = Mock(
            return_value={
                "Id": "a" * 64,
                "RestartCount": 0,
                "State": {
                    "Running": False,
                    "Restarting": False,
                    "Paused": False,
                    "Dead": False,
                    "Pid": 0,
                    "Status": "exited",
                    "StartedAt": "2026-11-01T00:00:00Z",
                    "FinishedAt": "2026-11-01T00:01:00Z",
                },
                "Mounts": [],
            }
        )
        control = SimpleNamespace(
            ROOT=self.root,
            PROJECT="isolated-test",
            SERVICE="openobserve-sync",
            DOCKER=["never-docker"],
            command=self.command,
            owned=self.owned,
            save=Mock(),
            retired=lambda _: False,
            active_backend=self.owned,
        )
        experiments = SimpleNamespace(
            fence=self.fence,
            readback=self.readback,
            running_actors=Mock(return_value=[]),
        )
        spec = importlib.util.spec_from_file_location(
            "tested_lifecycle",
            Path(__file__).resolve().parents[1] / "scripts/lifecycle.py",
        )
        self.module = importlib.util.module_from_spec(spec)
        with patch.dict(sys.modules, control=control, experiments=experiments):
            spec.loader.exec_module(self.module)

    def tearDown(self):
        self.temporary.cleanup()

    def case(self, fenced=True):
        case = self.root / "results/cases/bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb"
        (case / "openobserve/metrics").mkdir(parents=True)
        (case / "case.json").write_text(json.dumps({"service": "openobserve-sync"}))
        for signal in ("metrics", "logs", "traces"):
            (case / "openobserve" / signal).mkdir(exist_ok=True)
            (case / "openobserve" / signal / "requests.jsonl").write_text("{}\n")
        if fenced:
            (case / "openobserve/fenced.json").write_text(
                json.dumps(
                    {
                        "actors_stopped": True,
                        "histories": {
                            signal: hashlib.sha256(b"{}\n").hexdigest()
                            for signal in ("metrics", "logs", "traces")
                        },
                    }
                )
            )
        return case

    def test_failed_oracle_cannot_stop_or_delete_backend(self):
        self.case()
        self.readback.side_effect = RuntimeError("missing acknowledged span")
        with self.assertRaisesRegex(RuntimeError, "missing acknowledged"):
            self.module.remove()
        self.command.assert_not_called()

    def test_interrupted_publication_is_not_implicitly_fenced(self):
        self.case(fenced=False)
        with self.assertRaisesRegex(RuntimeError, "Unfenced"):
            self.module.remove()
        self.fence.assert_not_called()
        self.command.assert_not_called()

    def test_missing_receipt_blocks_destructive_compose_command(self):
        with patch.object(
            self.module.subprocess, "check_output", side_effect=self.output("")
        ):
            with self.assertRaisesRegex(RuntimeError, "No verified teardown receipt"):
                self.module.destroy()
        self.assertFalse(
            any("down" in call.args for call in self.command.call_args_list)
        )

    def test_missing_container_does_not_authorize_deleting_preserved_volume(self):
        self.case()
        self.command.side_effect = None
        self.command.return_value = SimpleNamespace(stdout="")
        with patch.object(
            self.module.subprocess, "run", side_effect=self.inspect_failed
        ):
            with self.assertRaisesRegex(RuntimeError, "Preserved cases lack"):
                self.module.destroy()
        self.assertFalse(
            any("down" in call.args for call in self.command.call_args_list)
        )

    def test_other_platform_state_blocks_project_destruction(self):
        self.command.side_effect = None
        self.command.return_value = SimpleNamespace(stdout="other-platform")
        with self.assertRaisesRegex(RuntimeError, "Native platform state requires"):
            self.module.destroy()
        self.assertFalse(
            any("down" in call.args for call in self.command.call_args_list)
        )

    def test_preserving_stop_never_issues_destruction_receipt(self):
        self.module.stop_preserving()
        saved = self.module.save.call_args.args[1]
        self.assertIs(saved["verified_for_destruction"], False)
        self.assertFalse(
            any("down" in call.args for call in self.command.call_args_list)
        )

    def inspect_failed(self, argv, **kwargs):
        if str(argv[0]).endswith("incident-compose-case-report"):
            return self.native_run(argv, **kwargs)
        self.assertEqual(argv[:3], ["never-docker", "volume", "inspect"])
        return SimpleNamespace(returncode=1)

    def output(self, response):
        def collect(argv, **kwargs):
            if str(argv[0]).endswith("incident-compose-case-report"):
                return self.native_output(argv, **kwargs)
            self.assertEqual(argv[0], "never-docker")
            if isinstance(response, Exception):
                raise response
            return response

        return collect

    def absent(self):
        self.command.side_effect = None
        self.command.return_value = SimpleNamespace(stdout="")

    def test_failed_inspect_and_failed_listing_cannot_prove_absence(self):
        self.absent()
        with patch.object(
            self.module.subprocess, "run", side_effect=self.inspect_failed
        ), patch.object(
            self.module.subprocess,
            "check_output",
            side_effect=self.output(subprocess.CalledProcessError(1, "volume ls")),
        ):
            with self.assertRaises(subprocess.CalledProcessError):
                self.module.destroy()
        self.assertFalse(
            any("down" in call.args for call in self.command.call_args_list)
        )

    def test_positive_empty_inventory_allows_fresh_empty_cleanup(self):
        self.absent()
        with patch.object(
            self.module.subprocess, "run", side_effect=self.inspect_failed
        ), patch.object(
            self.module.subprocess, "check_output", side_effect=self.output("")
        ):
            self.module.destroy()
        self.assertTrue(
            any("down" in call.args for call in self.command.call_args_list)
        )

    def test_failed_inspect_cannot_hide_listed_owned_volume(self):
        self.absent()
        with patch.object(
            self.module.subprocess, "run", side_effect=self.inspect_failed
        ), patch.object(
            self.module.subprocess,
            "check_output",
            side_effect=self.output("isolated-test_openobserve\n"),
        ):
            with self.assertRaisesRegex(RuntimeError, "detached volume"):
                self.module.destroy()
        self.assertFalse(
            any("down" in call.args for call in self.command.call_args_list)
        )

    def receipt(self):
        checker = self.module.Checker(self.root)
        plan = checker.check("down-plan", service="openobserve-sync", actors=[])
        return checker.check(
            "down-receipt",
            service="openobserve-sync",
            actors=[],
            plan=plan,
            container=self.module.incarnation_row(self.owned()),
        )

    def destroy_request(self):
        return dict(
            project="isolated-test",
            actors=[],
            foreign_roles=[],
            volume_names=[],
            project_volume_names=[],
            backends=[
                dict(
                    service="openobserve-sync",
                    container=self.module.incarnation_row(self.owned()),
                    volumes=[],
                ),
                dict(service="openobserve", container=None, volume_present=False),
            ],
        )

    def save_receipt(self, value):
        path = self.root / "results/verified-down/openobserve-sync.json"
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(json.dumps(value))

    def test_current_exact_incarnation_receipt_allows_synthetic_cleanup(self):
        self.save_receipt(self.receipt())
        value = self.module.Checker(self.root).check(
            "destroy", **self.destroy_request()
        )
        self.assertEqual(value, dict(active_cases=[], witnesses={}))

    def test_inspected_volume_must_remain_in_both_positive_listings(self):
        self.save_receipt(self.receipt())
        request = self.destroy_request()
        name = "isolated-test_openobserve-sync"
        request["backends"][0]["container"]["Mounts"] = [dict(Type="volume", Name=name)]
        request["backends"][0]["volumes"] = [dict(Name=name, project="isolated-test")]
        request["volume_names"] = [name]
        request["project_volume_names"] = [name]
        checker = self.module.Checker(self.root)
        self.assertEqual(checker.check("destroy", **request)["active_cases"], [])
        for field in ("volume_names", "project_volume_names"):
            changed = copy.deepcopy(request)
            changed[field] = []
            with self.subTest(field=field), self.assertRaises(RuntimeError):
                checker.check("destroy", **changed)

    def test_truthy_legacy_or_restarted_receipt_never_authorizes(self):
        original = self.receipt()
        for change in (
            dict(verified="true"),
            dict(incarnation=None),
            dict(incarnation=dict(original["incarnation"], restart_count=1)),
        ):
            with self.subTest(change=change):
                self.save_receipt(dict(original, **change))
                with self.assertRaisesRegex(RuntimeError, "Stale teardown receipt"):
                    self.module.Checker(self.root).check(
                        "destroy", **self.destroy_request()
                    )

    def test_sparse_or_false_retirement_cannot_hide_case_witnesses(self):
        case = self.case()
        checker = self.module.Checker(self.root)
        witnesses = checker.check("witnesses")
        directory = self.root / "results/teardowns"
        directory.mkdir()
        proof = directory / "proof.json"
        registry = self.root / "results/retired-cases.json"
        registry.write_text(json.dumps({case.name: "results/teardowns/proof.json"}))
        for hashes, absent in (({}, True), (witnesses, "true")):
            proof.write_text(
                json.dumps(dict(witnesses=hashes, owned_resources_absent=absent))
            )
            with self.assertRaises(RuntimeError):
                checker.check("retired", case=str(case.relative_to(self.root)))
        proof.write_text(
            json.dumps(dict(witnesses=witnesses, owned_resources_absent=True))
        )
        self.assertIs(
            checker.check("retired", case=str(case.relative_to(self.root))), True
        )
        proof.unlink()
        proof.symlink_to(directory / "absent")
        with self.assertRaises(RuntimeError):
            checker.check("retired", case=str(case.relative_to(self.root)))

    def test_missing_case_metadata_preserves_existing_journals(self):
        case = self.case()
        (case / "case.json").unlink()
        with self.assertRaisesRegex(RuntimeError, "lacks case.json"):
            self.module.Checker(self.root).check("cases", service="openobserve-sync")

    def test_linked_results_ancestry_is_refused(self):
        with tempfile.TemporaryDirectory() as target:
            (self.root / "results").symlink_to(
                Path(target).resolve(), target_is_directory=True
            )
            with self.assertRaises(RuntimeError):
                self.module.Checker(self.root).check("witnesses")

    def test_successful_down_stops_only_original_immutable_id(self):
        self.case()
        calls = []

        def transport(argv, **kwargs):
            if str(argv[0]).endswith("incident-compose-case-report"):
                return self.native_run(argv, **kwargs)
            calls.append(argv)
            return SimpleNamespace(returncode=0)

        with patch.object(self.module.subprocess, "run", side_effect=transport):
            self.module.remove()
        self.assertEqual(calls, [["never-docker", "stop", "--time", "10", "a" * 64]])
        self.command.assert_not_called()
        self.assertIs(self.module.save.call_args.args[1]["verified"], True)

    def test_restart_during_stop_cannot_publish_success(self):
        original = self.owned()
        changed = copy.deepcopy(original)
        changed["RestartCount"] = 1
        self.owned.side_effect = [original, original, changed]

        def transport(argv, **kwargs):
            if str(argv[0]).endswith("incident-compose-case-report"):
                return self.native_run(argv, **kwargs)
            return SimpleNamespace(returncode=0)

        with patch.object(self.module.subprocess, "run", side_effect=transport):
            with self.assertRaisesRegex(RuntimeError, "restarted during stop"):
                self.module.remove()
        self.module.save.assert_not_called()

    def test_declared_publication_without_any_journals_cannot_stop_or_verify(self):
        case = self.case()
        for signal in ("metrics", "logs", "traces"):
            (case / "openobserve" / signal / "requests.jsonl").unlink()
        with self.assertRaises(RuntimeError):
            self.module.remove()
        self.module.save.assert_not_called()
        self.readback.assert_not_called()
        self.command.assert_not_called()
        checker = self.module.Checker(self.root)
        with self.assertRaises(RuntimeError):
            checker.check(
                "down-receipt",
                service="openobserve-sync",
                actors=[],
                plan=dict(cases=[], witnesses=checker.check("witnesses")),
                container=self.module.incarnation_row(self.owned()),
            )

    def test_missing_one_declared_journal_and_manifest_only_publication_refuse(self):
        case = self.case()
        (case / "openobserve/logs/requests.jsonl").unlink()
        with self.assertRaises(RuntimeError):
            self.module.remove()
        self.module.save.assert_not_called()
        for signal in ("metrics", "traces"):
            (case / "openobserve" / signal / "requests.jsonl").unlink()
        (case / "openobserve/fenced.json").unlink()
        (case / "openobserve/configuration.json").write_text("{}")
        with self.assertRaisesRegex(RuntimeError, "Unfenced"):
            self.module.remove()
        self.module.save.assert_not_called()

    def test_truly_unstarted_case_has_no_readback_obligation(self):
        case = self.root / ("results/cases/" + "b" * 32)
        case.mkdir(parents=True)
        (case / "case.json").write_text(json.dumps(dict(service="openobserve-sync")))
        (case / "fixture.json").write_text("{}")
        (case / "openobserve").mkdir()
        self.assertEqual(
            self.module.Checker(self.root).check(
                "down-plan", service="openobserve-sync", actors=[]
            )["cases"],
            [],
        )

    def test_stale_source_pin_stops_before_native_transport(self):
        with patch(
            "lifecycle_evidence.identity", return_value=("0" * 64, "1" * 64)
        ), patch("lifecycle_evidence.subprocess.check_output", return_value="2" * 64):
            with self.assertRaisesRegex(RuntimeError, "Stale lifecycle"):
                self.module.destroy()
        self.command.assert_not_called()


if __name__ == "__main__":
    unittest.main()
