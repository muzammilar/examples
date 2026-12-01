"""Negative controls for preserved history and destructive-operation fences."""

import copy
import hashlib
import json
from pathlib import Path
import sys
import tempfile
import unittest
from unittest.mock import patch

import control
from native_evidence import check, summarize
from version_history import EventTail, History, digest, empty, records


ROW = {"id": "0", "version": 1, "tenant": 1, "stock": 1, "price_cents": 101}


def event(stage, **changes):
    return {"stage": stage, "time": 1.0, "rows": [ROW.copy()]} | changes


class HistoryControls(unittest.TestCase):
    def test_ack_requires_exact_intent_and_unique_outcome(self):
        for invalid in [event("ack"), event("rejected"), event("ambiguous")]:
            with self.assertRaises(RuntimeError):
                History(empty()).append(invalid)
        history = History(empty())
        history.append(event("attempt"))
        with self.assertRaises(RuntimeError):
            history.append(event("ack", rows=[ROW | {"stock": 9}]))
        history.append(event("ack"))
        with self.assertRaises(RuntimeError):
            history.append(event("ack"))
        self.assertEqual(history.ack, {"0": 1})

    def test_cross_case_history_follows_versions_instead_of_fault_names(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory).resolve()
            control.save(root / "fixture.json", {"id": "fixture", "mode": control.MODE})
            for kind, version in [("leader", 1), ("follower", 2), ("disk", 3)]:
                case = root / ("fault-" + kind)
                case.mkdir()
                control.save(
                    case / "case.json",
                    {
                        "start_version": version,
                        "fixture_id": "fixture",
                        "mode": control.MODE,
                    },
                )
                row = ROW | {"version": version}
                (case / "writer.jsonl").write_text(
                    "".join(
                        json.dumps(event(stage, rows=[row])) + "\n"
                        for stage in ["attempt", "ack"]
                    )
                )
            with patch.object(control, "BASE", root):
                checked = control.history()
            history = checked["history"]
            self.assertEqual(history["ack_versions"], {"0": 3})
            self.assertEqual(history["acknowledged_rows"], 3)
            self.assertEqual(history["attempted_rows"], 3)
            self.assertEqual(checked["last_version"], 3)

    def test_torn_terminal_history_preserves_prior_witness_and_fault(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory).resolve()
            control.save(root / "fixture.json", {"id": "fixture", "mode": control.MODE})
            case = root / "fault-failed"
            case.mkdir()
            control.save(case / "case.json", {
                "start_version": 1, "fixture_id": "fixture", "mode": control.MODE,
            })
            journal = case / "writer.jsonl"
            old = "".join(json.dumps(event(stage)) + "\n" for stage in ("attempt", "ambiguous"))
            journal.write_text(old)
            with patch.object(control, "BASE", root):
                result = control.history()["history"]
                self.assertEqual(result["attempted_versions"], {"0": [1]})
                self.assertEqual(result["ack_versions"], {})
                prior = (root / "history.json").read_bytes()
                torn = old + json.dumps(event("attempt", rows=[ROW | {"version": 2}]))
                journal.write_text(torn)
                original = RuntimeError("primary case failure")
                with self.assertRaises(RuntimeError) as raised:
                    try:
                        raise original
                    finally:
                        control.finish_fault_evidence(case, False, str(original), [])
                self.assertIs(raised.exception, original)
                self.assertEqual((root / "history.json").read_bytes(), prior)
                self.assertEqual(journal.read_text(), torn)
                status = control.read(case / "status.json")
                self.assertFalse(status["passed"])
                self.assertEqual(status["reason"], "primary case failure")
                self.assertIn("incomplete durable journal", status["cleanup_errors"][0])
                self.assertIn("incomplete durable journal", original.__notes__[0])

    def test_global_versions_cannot_repeat_for_different_ids(self):
        history = History(empty())
        history.append(event("attempt"))
        with self.assertRaises(RuntimeError):
            history.append(event("attempt", rows=[ROW | {"id": "1"}]))

    def test_pending_intents_and_ambiguous_outcomes_are_retained(self):
        history = History(empty())
        history.append(event("attempt"))
        history.append(event("ambiguous"))
        restored = History(history.value())
        self.assertEqual(restored.attempted, {"0": {1}})
        self.assertEqual(restored.ack, {})
        self.assertEqual(restored.last_version, 1)

    def test_incomplete_line_is_never_an_ack(self):
        with tempfile.TemporaryDirectory() as directory:
            path = Path(directory) / "writer.jsonl"
            data = (json.dumps(event("ack")) + "\n").encode()
            path.write_bytes(data[:-1])
            tail = EventTail(path)
            try:
                self.assertEqual(tail.read(), [])
                self.assertEqual(records(path, live=True), [])
                with self.assertRaises(RuntimeError):
                    records(path)
                with path.open("ab") as stream:
                    stream.write(b"\n")
                self.assertEqual(tail.read(), [event("ack")])
                self.assertEqual(tail.read(), [])
            finally:
                tail.close()

    def test_historical_ack_needs_attempt_and_timestamp(self):
        for bad in [
            empty() | {"ack_versions": {"0": 1}},
            empty() | {"ack_versions": {"0": 1}, "attempted_versions": {"0": [1]}},
        ]:
            with self.assertRaises(RuntimeError):
                History(bad)


class StorageFences(unittest.TestCase):
    def test_concurrent_controllers_cannot_acquire_the_same_project(self):
        with (
            tempfile.TemporaryDirectory() as directory,
            patch.object(control, "ROOT", Path(directory)),
        ):
            with control.controller_lock():
                with self.assertRaises(RuntimeError):
                    with control.controller_lock():
                        self.fail("concurrent controller acquired the project")
            with control.controller_lock():
                pass

    def test_missing_disk_does_not_authorize_compose_to_create_an_unplanned_replacement(
        self,
    ):
        with tempfile.TemporaryDirectory() as directory:
            case = Path(directory)
            control.save(
                case / "replacement.json",
                {"old_volume": {"name": "owned", "created": "old"}},
            )
            with (
                patch.object(
                    control,
                    "owned_volume",
                    side_effect=RuntimeError("inspection failed"),
                ),
                patch.object(control, "compose") as compose,
            ):
                with self.assertRaises(RuntimeError):
                    control.restore_target(case, "ts2", 0, "disk", {"ts2": {}})
                compose.assert_not_called()

    def test_replacement_requires_saved_uuid_owner_name_and_new_birth(self):
        before = TopologyControls.containers()["ts2"]
        plan = {
            "old_volume": {"name": f"{control.PROJECT}_ts2", "created": "old"},
            "target": "ts2",
            "old_container": before["Id"],
            "replacement_id": "unique",
        }
        value = {
            "Name": f"{control.PROJECT}_ts2",
            "CreatedAt": "new",
            "Labels": {
                "com.docker.compose.project": control.PROJECT,
                "com.docker.compose.volume": "ts2",
                "examples.replacement": "unique",
            },
        }
        with (
            patch.object(control, "MODE", "cluster"),
            patch.object(control, "inspect_volumes", return_value=[value]) as inspect,
        ):
            self.assertEqual(
                control.replacement_volume(plan, "ts2", 0, before),
                {"name": f"{control.PROJECT}_ts2", "created": "new"},
            )
            inspect.assert_called_once_with(f"{control.PROJECT}_ts2")
            for role, shard in [("ts1", 0), ("ts2", 1)]:
                with self.assertRaisesRegex(RuntimeError, "saved plan"):
                    control.replacement_volume(plan, role, shard, before)
            with self.assertRaisesRegex(RuntimeError, "saved plan"):
                forged = plan | {"old_container": "9" * 64}
                control.replacement_volume(forged, "ts2", 0, before)
        invalid = [value | {"Name": "foreign"}, value | {"CreatedAt": "old"}]
        for label in value["Labels"]:
            wrong = copy.deepcopy(value)
            wrong["Labels"][label] = "foreign"
            invalid.append(wrong)
        for rows in [[wrong] for wrong in invalid] + [[value, value]]:
            with (
                patch.object(control, "MODE", "cluster"),
                patch.object(control, "inspect_volumes", return_value=rows),
                self.assertRaises(RuntimeError),
            ):
                control.replacement_volume(plan, "ts2", 0, before)

    def test_missing_teardown_inventory_cannot_authorize_archival(self):
        with (
            tempfile.TemporaryDirectory() as directory,
            patch.object(control, "BASE", Path(directory)),
        ):
            root = Path(directory)
            control.save(root / "fixture.json", {"id": "fixture"})
            control.save(
                root / "teardown.json",
                {
                    "project": control.PROJECT,
                    "mode": control.MODE,
                    "fixture_id": "fixture",
                    "finished": True,
                    "remaining": {},
                },
            )
            with self.assertRaises(RuntimeError):
                control.retire_removed_fixture()
            self.assertTrue((root / "fixture.json").exists())

    def test_valid_teardown_archives_owned_history_and_preserves_user_files(self):
        with (
            tempfile.TemporaryDirectory() as directory,
            patch.object(control, "BASE", Path(directory)),
        ):
            root = Path(directory)
            control.save(root / "fixture.json", {"id": "fixture"})
            control.save(
                root / "teardown.json",
                {
                    "project": control.PROJECT,
                    "mode": control.MODE,
                    "fixture_id": "fixture",
                    "finished": True,
                    "remaining": {
                        key: []
                        for key in ["containers", "volumes", "networks", "build_tags"]
                    },
                },
            )
            (root / "my-notes.txt").write_text("keep")
            (root / "tenant-benchmark.json").write_text("preserve all tenant samples")
            control.retire_removed_fixture()
            self.assertEqual((root / "my-notes.txt").read_text(), "keep")
            archives = list((root / "previous-runs").iterdir())
            self.assertEqual(len(archives), 1)
            self.assertEqual(
                (archives[0] / "tenant-benchmark.json").read_text(),
                "preserve all tenant samples",
            )
            self.assertEqual(
                json.loads((archives[0] / "fixture.json").read_text()),
                {"id": "fixture"},
            )


class TopologyControls(unittest.TestCase):
    @staticmethod
    def containers(count=3):
        return {
            f"ts{i}": {
                "Id": str(i) * 64,
                "Image": "sha256:" + "a" * 64,
                "RestartCount": 0,
                "State": {"Running": True, "ExitCode": 0, "Pid": i, "StartedAt": "start"},
                "Config": {"Labels": {
                    "com.docker.compose.project": control.PROJECT,
                    "com.docker.compose.service": f"ts{i}",
                    "com.docker.compose.oneoff": "False",
                    "com.docker.compose.project.working_dir": str(control.ROOT),
                }},
                "Mounts": [{
                    "Name": f"{control.PROJECT}_ts{i}",
                    "Destination": "/data",
                    "Type": "volume",
                    "RW": True,
                }],
            }
            for i in range(1, count + 1)
        }

    @staticmethod
    def evaluate(action, mode="cluster", **value):
        return check("topology", mode, control.ROOT, request={"action": action, **value})

    def fixture_inspection(self, stage="ready"):
        containers = self.containers()
        volumes = {f"{control.PROJECT}_{role}": "initial" for role in containers}
        corpus = {"products.jsonl": "c" * 64}
        return {
            "stage": stage,
            "fixture": {
                "id": "d" * 32,
                "project": control.PROJECT,
                "mode": "cluster",
                "stage": stage,
                "volumes": copy.deepcopy(volumes),
                "server_images": {role: row["Image"] for role, row in containers.items()},
                "corpus_sha256": dict(corpus),
            },
            "infrastructure": {
                "project": control.PROJECT,
                "mode": "cluster",
                "removed": False,
                "volumes": copy.deepcopy(volumes),
            } if stage == "ready" else None,
            "containers": containers,
            "volumes": volumes,
            "corpus_sha256": corpus,
            "prior_faults": False,
        }

    def test_ready_fixture_matches_live_infrastructure_and_disks(self):
        inspection = self.fixture_inspection()
        self.assertIsNone(self.evaluate("fixture", inspection=inspection))
        inspection["infrastructure"]["volumes"][f"{control.PROJECT}_ts2"] = "stale"
        with self.assertRaisesRegex(RuntimeError, "matching live infrastructure"):
            self.evaluate("fixture", inspection=inspection)
        inspection = self.fixture_inspection()
        inspection["volumes"][f"{control.PROJECT}_ts2"] = "replacement"
        with self.assertRaisesRegex(RuntimeError, "changed data disks"):
            self.evaluate("fixture", inspection=inspection)
        inspection = self.fixture_inspection()
        inspection["infrastructure"]["project"] = "foreign"
        with self.assertRaisesRegex(RuntimeError, "matching live infrastructure"):
            self.evaluate("fixture", inspection=inspection)

    def test_bootstrap_recovery_binds_corpus_images_and_prior_faults(self):
        inspection = self.fixture_inspection("initializing")
        self.assertIsNone(self.evaluate("fixture", inspection=inspection))
        inspection["prior_faults"] = True
        with self.assertRaisesRegex(RuntimeError, "unexercised initializing fixture"):
            self.evaluate("fixture", inspection=inspection)
        inspection = self.fixture_inspection("initializing")
        inspection["fixture"]["corpus_sha256"] = {"products.jsonl": "1" * 64}
        with self.assertRaisesRegex(RuntimeError, "corpus changed"):
            self.evaluate("fixture", inspection=inspection)
        inspection = self.fixture_inspection("initializing")
        inspection["containers"]["ts1"]["Image"] = "sha256:" + "b" * 64
        with self.assertRaisesRegex(RuntimeError, "server image changed"):
            self.evaluate("fixture", inspection=inspection)

    def test_inventory_binds_exact_runtime_listing_ids_and_roles(self):
        members = list(self.containers().values())[::-1]
        listed = [member["Id"][:12] for member in members]
        self.assertEqual(
            self.evaluate("inventory", containers=members, listed=listed),
            {"ts1": 2, "ts2": 1, "ts3": 0},
        )
        with self.assertRaisesRegex(RuntimeError, "incorrectly bound"):
            self.evaluate("inventory", containers=members, listed=[*listed[:-1], "9" * 12])
        alias = copy.deepcopy(members)
        alias[0]["Id"] = alias[1]["Id"]
        with self.assertRaisesRegex(RuntimeError, "incorrectly bound"):
            self.evaluate("inventory", containers=alias, listed=listed)

    def test_foreign_or_missing_checkout_label_cannot_authorize_topology(self):
        before = self.containers()
        info = before["ts2"]
        mount = f"{control.PROJECT}_ts2"
        label = "com.docker.compose.project.working_dir"
        listed = [node["Id"][:12] for node in before.values()]
        volume = {
            "Name": mount,
            "CreatedAt": "new",
            "Labels": {
                "com.docker.compose.project": control.PROJECT,
                "com.docker.compose.volume": "ts2",
                "examples.replacement": "replacement",
            },
        }
        plan = {
            "target": "ts2", "old_container": info["Id"],
            "old_volume": {"name": mount, "created": "old"},
            "replacement_id": "replacement",
        }
        for working_dir in (None, "/foreign/typesense-copy"):
            after = copy.deepcopy(before)
            wrong = after["ts2"]
            labels = wrong["Config"]["Labels"]
            if working_dir is None:
                del labels[label]
            else:
                labels[label] = working_dir
            killed = wrong | {"State": wrong["State"] | {"Running": False, "Pid": 0, "ExitCode": 137}}
            requests = [
                ("inventory", {"containers": list(after.values()), "listed": listed}),
                ("volumes", {"containers": after, "inspected": []}),
                ("data-volume", {"role": "ts2", "container": wrong, "inspected": [volume]}),
                ("replacement-volume", {"role": "ts2", "shard": 0, "plan": plan, "before": wrong, "inspected": [volume]}),
                ("killed", {"target": "ts2", "before": info, "inspected": [killed]}),
                ("transition", {"case": "survivors", "before": before, "after": after, "target": "ts2"}),
            ]
            for action, payload in requests:
                with self.subTest(working_dir=working_dir, action=action):
                    with self.assertRaisesRegex(RuntimeError, "exact checkout working_dir"):
                        self.evaluate(action, **payload)

    def test_inventory_passes_physical_checkout_to_the_native_checker(self):
        members = list(self.containers().values())
        listed = [node["Id"][:12] for node in members]
        receipt = {f"ts{i + 1}": i for i in range(len(members))}
        with (
            patch.object(control, "run", side_effect=["\n".join(listed), json.dumps(members)]),
            patch.object(control.native_evidence, "check", return_value=receipt) as checker,
        ):
            self.assertEqual(control.inventory(), self.containers())
        checker.assert_called_once_with(
            "topology", control.MODE, control.ROOT,
            request={"action": "inventory", "containers": members, "listed": listed},
        )

    def test_swapped_same_project_disks_do_not_pass_inventory_or_volume_admission(self):
        members = self.containers()
        listed = [member["Id"][:12] for member in members.values()]
        members["ts1"]["Mounts"], members["ts2"]["Mounts"] = (
            members["ts2"]["Mounts"], members["ts1"]["Mounts"],
        )
        with self.assertRaisesRegex(RuntimeError, "exact owned data volume"):
            self.evaluate("inventory", containers=list(members.values()), listed=listed)
        with self.assertRaisesRegex(RuntimeError, "exact owned data volume"):
            self.evaluate("data-volume", role="ts1", container=members["ts1"], inspected=[])

    def test_fence_and_transitions_bind_process_and_preserve_other_peers(self):
        members = self.containers()
        killed = copy.deepcopy(members["ts2"])
        killed["State"].update(Running=False, ExitCode=137, Pid=0)
        self.evaluate("killed", before=members["ts2"], inspected=[killed], target="ts2")
        with self.assertRaisesRegex(RuntimeError, "exact target did not exit"):
            self.evaluate("killed", before=members["ts1"], inspected=[killed], target="ts1")
        with self.assertRaisesRegex(RuntimeError, "exact target did not exit"):
            other_process = killed | {"State": killed["State"] | {"StartedAt": "restart"}}
            self.evaluate("killed", before=members["ts2"], inspected=[other_process], target="ts2")
        restarted = copy.deepcopy(members)
        restarted["ts2"]["State"].update(StartedAt="restart", Pid=11)
        self.evaluate("transition", case="restarted", before=members, after=restarted, target="ts2")
        with self.assertRaisesRegex(RuntimeError, "unproved native recovery"):
            self.evaluate("transition", case="replaced", before=members, after=restarted, target="ts2")
        restarted["ts2"]["Id"] = "9" * 64
        self.evaluate("transition", case="replaced", before=members, after=restarted, target="ts2")
        restarted["ts1"]["RestartCount"] += 1
        with self.assertRaisesRegex(RuntimeError, "unrelated native process"):
            self.evaluate("transition", case="replaced", before=members, after=restarted, target="ts2")

    def test_rebuilt_target_and_native_peers_must_match_the_requested_shard(self):
        peers = {
            f"http://ts{i + 1}:8108": {
                "state": "LEADER" if i % 3 == 0 else "FOLLOWER",
                "shard": i // 3,
                "committed_index": 1,
            }
            for i in range(9)
        }
        inputs = {"mode": "sharded", "kind": "rebuilt", "shard": 0, "peers": peers}
        self.assertEqual(self.evaluate("target", replacements={"0": "ts3"}, **inputs), "ts3")
        with self.assertRaisesRegex(RuntimeError, "another shard"):
            self.evaluate("target", replacements={"0": "ts9"}, **inputs)
        peers["http://ts1:8108"]["shard"] = 1
        with self.assertRaisesRegex(RuntimeError, "not bound to its shard"):
            self.evaluate("target", replacements={"0": "ts3"}, **inputs)

    def test_bootstrap_and_application_teardown_require_checker_before_calling_tools(self):
        for action in ("docker-up", "down"):
            with (
                self.subTest(action=action),
                patch.object(sys, "argv", ["control.py", action]),
                patch.object(control.native_evidence, "require_checker", side_effect=RuntimeError("missing checker")),
                patch.object(control, "run") as run,
                self.assertRaisesRegex(RuntimeError, "missing checker"),
            ):
                control.dispatch()
            run.assert_not_called()


class MetricsControls(unittest.TestCase):
    def test_partial_request_is_not_counted_twice_or_as_fully_successful(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory).resolve()
            files = {
                "phases.jsonl": [
                    {"phase": "baseline", "time": 1},
                    {"phase": "verified", "time": 10},
                ],
                "writer.jsonl": [
                    event("attempt", rows=[ROW, ROW | {"id": "1"}]),
                    event("attempt", time=2.5, rows=[ROW | {"version": 2}]),
                    event("ack", time=2, seconds=0.001, request_id="mixed"),
                    event(
                        "ambiguous",
                        time=2.1,
                        seconds=0.001,
                        request_id="mixed",
                        rows=[ROW | {"id": "1"}],
                    ),
                    event(
                        "ack",
                        time=3,
                        seconds=0.2,
                        request_id="good",
                        rows=[ROW | {"version": 2}],
                    ),
                ],
                "reader.jsonl": [
                    {
                        "stage": "search",
                        "time": 2,
                        "seconds": 0.1,
                        "attempts": 2,
                        "error": "first peer down",
                    },
                    {
                        "stage": "search_error",
                        "time": 3,
                        "seconds": 0.001,
                        "attempts": 3,
                    },
                ],
            }
            for name, values in files.items():
                (root / name).write_text(
                    "".join(json.dumps(value) + "\n" for value in values)
                )
            result = summarize(root)
            phase = result["phases"]["baseline"]
            self.assertEqual(result["write_request_latency_samples"], 2)
            self.assertEqual(phase["successful_write_requests"]["p50_ms"], 200)
            self.assertEqual(phase["unresolved_or_rejected_write_requests"]["count"], 1)
            self.assertEqual(phase["additional_read_attempts"], 3)
            self.assertEqual(phase["successful_operations_with_failed_attempts"], 1)
            self.assertEqual(
                result["longest_successful_completion_gap_seconds"]["search"], 1
            )

    def test_shard_fanout_and_intentional_writer_stop_are_not_failover_gaps(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory).resolve()
            control.save(root / "case.json", {"mode": "sharded"})
            files = {
                "phases.jsonl": [
                    {"phase": "baseline", "time": 1},
                    {"phase": "reconcile", "time": 3.1},
                    {"phase": "verified", "time": 50},
                ],
                "writer.jsonl": [event("ack", time=3, seconds=0.1, request_id="good")],
                "reader.jsonl": [
                    {"stage": "search", "time": 2, "seconds": 0.1, "attempts": 3},
                    {"stage": "search", "time": 4, "seconds": 0.1, "attempts": 4},
                ],
            }
            for name, values in files.items():
                (root / name).write_text(
                    "".join(json.dumps(value) + "\n" for value in values)
                )
            result = summarize(root)
            self.assertEqual(
                sum(p["additional_read_attempts"] for p in result["phases"].values()), 1
            )
            self.assertAlmostEqual(
                result["longest_successful_completion_gap_seconds"]["ack"], 2
            )

    def test_failed_open_phase_keeps_its_last_durable_observations(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory).resolve()
            (root / "phases.jsonl").write_text(
                json.dumps({"phase": "repair", "time": 1}) + "\n"
            )
            (root / "writer.jsonl").write_text(
                json.dumps(event("ack", time=2, seconds=0.1, request_id="request"))
                + "\n"
            )
            result = summarize(root)
            self.assertEqual(result["phases"]["repair"]["ack"]["rows"], 1)


class ProofControls(unittest.TestCase):
    def validate_proof(self, fixture, witness, proof):
        check("validate-proof", request={
            "fixture": fixture, "floor": witness.value(), "proof": proof, "rows": [2],
        })

    def proof(self):
        fixture = {
            "id": "fixture",
            "mode": "cluster",
            "corpus_sha256": {"input": "hash"},
        }
        witness = History(empty())
        copies = {
            f"http://ts{i}:8108": {
                "shard": 0,
                "rows": 2,
                "vector_coordinates": 768,
                "missing_ids": 0,
                "stale_versions": 0,
                "wrong_payloads": 0,
                "misplaced_ids": 0,
            }
            for i in range(1, 4)
        }
        proof = {
            "fixture_id": "fixture",
            "mode": "cluster",
            "fixture_sha256": fixture["corpus_sha256"],
            "acknowledgement_floor_sha256": digest(witness.value()),
            "copies": copies,
            "native_before": {
                peer: {
                    "shard": 0,
                    "state": "LEADER" if peer == "http://ts1:8108" else "FOLLOWER",
                    "committed_index": 100,
                    "queued_writes": 0,
                }
                for peer in copies
            },
            "native_after": {
                peer: {
                    "shard": 0,
                    "state": "LEADER" if peer == "http://ts1:8108" else "FOLLOWER",
                    "committed_index": 100,
                    "queued_writes": 0,
                }
                for peer in copies
            },
            "committed_watermarks": {"0": 100},
            "finished_at": 1,
            "rows_checked": 6,
            "vector_coordinates_checked": 2304,
        }
        return fixture, witness, proof

    def test_current_exact_topology_and_counts_are_required(self):
        fixture, witness, proof = self.proof()
        self.validate_proof(fixture, witness, proof)
        invalid = []
        for key, value in [
            ("fixture_id", "other"),
            ("acknowledgement_floor_sha256", "stale"),
            ("rows_checked", 5),
            ("finished_at", 0),
        ]:
            invalid.append(proof | {key: value})
        missing = copy.deepcopy(proof)
        del missing["copies"]["http://ts2:8108"]
        invalid.append(missing)
        wrong = copy.deepcopy(proof)
        wrong["copies"]["http://ts2:8108"]["rows"] = 1
        invalid.append(wrong)
        for bad in invalid:
            with self.assertRaises(RuntimeError):
                self.validate_proof(fixture, witness, bad)

    def test_new_ack_invalidates_old_proof(self):
        fixture, witness, proof = self.proof()
        witness.append(event("attempt"))
        witness.append(event("ack"))
        with self.assertRaises(RuntimeError):
            self.validate_proof(fixture, witness, proof)

    def test_saved_report_binds_the_actual_prepared_product_bodies(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory).resolve()
            path = root / "products.jsonl"
            products = b'{"tenant":0,"id":"1"}\n{"tenant":1,"id":"2"}\n'
            path.write_bytes(products)
            fixture, _, proof = self.proof()
            fixture["corpus_sha256"] = {"products.jsonl": hashlib.sha256(products).hexdigest()}
            proof["fixture_sha256"] = fixture["corpus_sha256"]
            control.save(root / "fixture.json", fixture)
            control.save(root / "replica-proof.json", proof)
            self.assertEqual(check("report", root, "cluster", path)["report"]["rows_checked"], 6)
            path.write_bytes(products.replace(b'"id":"2"', b'"id":"3"'))
            with self.assertRaisesRegex(RuntimeError, "fixture corpus hash"):
                check("report", root, "cluster", path)


if __name__ == "__main__":
    unittest.main()
