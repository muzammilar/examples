"""Registration and teardown selection without Docker or guest mutation."""

import json
import os
from pathlib import Path
import unittest
from unittest.mock import patch

import production
from test_production import fixture_directory


class FixtureSelection(unittest.TestCase):
    def setUp(self):
        self.binary = production.native_audit_binary()
        digest = production.audit_source_sha256()
        temporary = fixture_directory(prefix="selection-")
        self.addCleanup(temporary.cleanup)
        self.root = Path(temporary.name)
        (self.root / "results").mkdir()
        self.identity = {
            "primary": {"CreatedAt": "today"},
            "standby": {"CreatedAt": "today"},
        }
        self.enterContext(patch.object(production, "ROOT", self.root))
        self.enterContext(
            patch.object(production, "native_audit_binary", return_value=self.binary)
        )
        self.enterContext(
            patch.object(production, "audit_source_sha256", return_value=digest)
        )

    def registration(self, base="results/run", name="one"):
        path = self.root / "results" / ("fixture-registration-" + name + ".json")
        path.write_text(json.dumps(dict(volumes=self.identity, results_base=base)))
        return path

    def select(self, mode="teardown", **fields):
        return production.reduce_audit(
            "fixture-selection",
            dict(mode=mode, volumes=self.identity, **fields),
            paths=(self.root,),
        )

    def archive(self, base="results/run", name="archive-verification-one"):
        path = self.root / base / name
        path.mkdir(parents=True)
        (path / "result.json").write_text("{}")
        return path

    def test_owner_is_checked_before_erasing_missing_or_linked_components(self):
        request = {"mode": "registered-bases", "volumes": self.identity}
        missing = self.root.parent / "missing-owner-component" / ".." / self.root.name
        self.assertFalse((self.root.parent / "missing-owner-component").exists())
        with self.assertRaisesRegex(RuntimeError, "physical owner"):
            production.reduce_audit("fixture-selection", request, paths=(missing,))

        owner = self.root / "owned"
        (owner / "results").mkdir(parents=True)
        foreign = self.root / "foreign"
        (foreign / "child").mkdir(parents=True)
        (foreign / "owned" / "results").mkdir(parents=True)
        (self.root / "link").symlink_to(foreign / "child", target_is_directory=True)
        alias = self.root / "link" / ".." / "owned"
        with self.assertRaisesRegex(RuntimeError, "physical owner"):
            production.reduce_audit("fixture-selection", request, paths=(alias,))
        self.assertEqual(
            production.reduce_audit("fixture-selection", request, paths=(owner,))[
                "bases"
            ],
            [],
        )

    def test_registration_absent_base_and_unrelated_fixture_preserve_old_selection(
        self,
    ):
        self.assertEqual(production.registered_bases(self.identity), set())
        self.registration()
        self.registration("results/other", "old").write_text(
            json.dumps(dict(volumes={"old": True}, results_base="../foreign"))
        )
        self.assertEqual(
            production.registered_bases(self.identity), {self.root / "results/run"}
        )
        with self.assertRaises(RuntimeError):
            self.select(active_base="results/empty")

    def test_linked_registration_or_results_ancestry_and_escape_refuse(self):
        path = self.registration()
        original = path.read_bytes()
        outside = self.root / "outside.json"
        outside.write_bytes(original)
        path.unlink()
        path.symlink_to(outside)
        with self.assertRaisesRegex(RuntimeError, "linked"):
            production.registered_bases(self.identity)
        path.unlink()
        self.registration("../foreign")
        with self.assertRaisesRegex(RuntimeError, "escape"):
            production.registered_bases(self.identity)
        path.unlink()
        self.registration("results/link/base")
        directory = self.root / "outside"
        directory.mkdir()
        (self.root / "results/link").symlink_to(directory, target_is_directory=True)
        with self.assertRaisesRegex(RuntimeError, "linked"):
            production.registered_bases(self.identity)

    def test_latest_archive_selection_and_complete_obligation_roster(self):
        self.registration()
        older = self.archive(name="archive-verification-old")
        newer = self.archive(name="archive-verification-new")
        os.utime(older / "result.json", ns=(1_000_000_000, 1_000_000_000))
        os.utime(newer / "result.json", ns=(2_000_000_000, 2_000_000_000))
        suite = self.root / "results/run/full-suite-good"
        suite.mkdir()
        (suite / "config.json").write_text("{}")
        (suite / "result.json").write_text("{}")
        live = self.root / "results/run/live/case"
        live.mkdir(parents=True)
        (live / "config.json").write_text("{}")
        plan = self.select(active_base="results/empty")
        self.assertEqual(
            plan["obligations"],
            [
                dict(kind="archive", path=str(newer)),
                dict(kind="archive", path=str(newer)),
                dict(kind="live", path=str(live)),
            ],
        )
        self.assertIn(
            "results/run/full-suite-good/config.json", plan["evidence_sha256"]
        )

    def test_failed_and_partial_suite_require_authoritative_retirement(self):
        suite = self.root / "results/run/full-suite-failed"
        suite.mkdir(parents=True)
        (suite / "config.json").write_text("{}")
        (suite / "failure.json").write_text('{"passed":false}')
        with self.assertRaisesRegex(RuntimeError, "preserve native state"):
            self.select(active_base="results/empty")
        (suite / "retirement.json").write_text("{}")
        self.assertEqual(
            self.select(active_base="results/empty")["obligations"],
            [dict(kind="retirement", path=str(suite))],
        )
        original = production.run

        def transport(command, **kwargs):
            return (
                original(command, **kwargs)
                if str(command[0]) == str(self.binary)
                else ""
            )

        with patch.object(production, "cleanup_compose_check"), patch.object(
            production, "fixture_identity", return_value=self.identity
        ), patch.object(production, "run", side_effect=transport), patch.dict(
            os.environ, RESULTS_DIR="results/empty"
        ), patch.object(
            production,
            "validate_retirement",
            side_effect=RuntimeError("unverified retirement"),
        ) as verify:
            with self.assertRaisesRegex(RuntimeError, "unverified retirement"):
                production.teardown_guard()
        verify.assert_called_once_with(suite)

    def test_current_active_journal_cannot_bypass_archive_requirement(self):
        active = self.root / "results/active"
        active.mkdir()
        (active / "disk-0.jsonl").write_text("{}\n")
        with self.assertRaises(RuntimeError):
            self.select(active_base="results/active")
        archive = self.archive(base="results/active")
        self.assertEqual(
            self.select(active_base="results/active")["obligations"],
            [dict(kind="archive", path=str(archive))],
        )

    def test_oversized_metadata_and_stale_binary_fail_before_selection(self):
        path = self.registration()
        path.write_bytes(b" " * (4 * 1024 * 1024 + 1))
        with self.assertRaisesRegex(RuntimeError, "oversized"):
            production.registered_bases(self.identity)
        with patch.object(production, "run", return_value="0" * 64), patch.object(
            production.subprocess, "run"
        ) as invoke:
            with self.assertRaisesRegex(RuntimeError, "differs from current source"):
                production.registered_bases(self.identity)
        invoke.assert_not_called()

    def test_mutated_selection_after_readonly_replay_refuses_teardown(self):
        registration = self.registration()
        self.archive()
        original = production.run

        def transport(command, **kwargs):
            return (
                original(command, **kwargs)
                if str(command[0]) == str(self.binary)
                else ""
            )

        def replay(_):
            value = json.loads(registration.read_text())
            value["changed"] = True
            registration.write_text(json.dumps(value))

        with patch.object(production, "cleanup_compose_check"), patch.object(
            production, "fixture_identity", return_value=self.identity
        ), patch.object(production, "run", side_effect=transport), patch.dict(
            os.environ, RESULTS_DIR="results/empty"
        ), patch.object(
            production, "replay_archive", side_effect=replay
        ):
            with self.assertRaisesRegex(RuntimeError, "selection changed"):
                production.teardown_guard()
