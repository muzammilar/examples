"""Native fault policy and controller argv using bounded fake transport only."""

import copy
import json
from pathlib import Path
import subprocess
import tempfile
import unittest
from unittest.mock import patch
import failure
import phase_evidence


def process(running=False, code=0):
    return dict(
        Running=running,
        Status="running" if running else "exited",
        Paused=False,
        Restarting=False,
        Dead=False,
        OOMKilled=False,
        Pid=123 if running else 0,
        ExitCode=code,
        Error="",
        StartedAt="2026-11-27T23:51:59.477371212Z",
        FinishedAt="2026-11-27T23:58:24.789776543Z",
    )


class FaultEvidence(unittest.TestCase):

    def setUp(self):
        self.proof = dict(
            app="app-owned",
            observed_ns=1795823904507269000,
            active_executors=[
                dict(id="1", hostPort="worker1:1234", activeTasks=1, isActive=True)
            ],
            publication_jobs=[
                dict(jobGroup="executor-publication-write", status="RUNNING")
            ],
        )
        self.event = {
            "Event": "SparkListenerTaskEnd",
            "Task End Reason": {"Reason": "ExecutorLostFailure", "Executor ID": "1"},
            "Task Info": {
                "Executor ID": "1",
                "Host": "worker1",
                "Finish Time": 1795823904792,
            },
        }
        self.events = [
            dict(Event="SparkListenerApplicationStart", **{"App ID": "app-owned"}),
            self.event,
        ]
        self.request = dict(
            phase="executor-failure",
            task_proof=self.proof,
            victim="worker1",
            bindings={},
            before=process(True),
            killed=process(False, 137),
            driver_state=process(),
            driver_exit=0,
            driver_log="PIPELINE_RESULT exact",
            events="\n".join(map(json.dumps, self.events)),
        )

    def check(self, mode, request):
        return phase_evidence.check(mode, request=request)

    def complete(self, **changes):
        return self.check("fault-complete", self.request | changes)

    def test_exact_task_and_millisecond_floor(self):
        self.assertEqual(self.complete(), [self.event])
        for stamp, valid in ((1795823904789, True), (1795823904788, False)):
            event = copy.deepcopy(self.event)
            event["Task Info"]["Finish Time"] = stamp
            events = [self.events[0], event]
            if valid:
                self.assertEqual(
                    self.complete(events="\n".join(map(json.dumps, events))), [event]
                )
            else:
                with self.assertRaisesRegex(ValueError, "post-fault loss"):
                    self.complete(events="\n".join(map(json.dumps, events)))

    def test_wrong_reason_executor_host_or_application_cannot_prove_fault(self):
        for section, field, wrong in (
            ("Task End Reason", "Reason", "FetchFailed"),
            ("Task End Reason", "Executor ID", "2"),
            ("Task Info", "Executor ID", "2"),
            ("Task Info", "Host", "worker2"),
            ("Task Info", "Finish Time", True),
        ):
            events = copy.deepcopy(self.events)
            events[1][section][field] = wrong
            with self.subTest(field=field, wrong=wrong), self.assertRaises(ValueError):
                self.complete(events="\n".join(map(json.dumps, events)))
        events = copy.deepcopy(self.events)
        events[0]["App ID"] = "foreign"
        with self.assertRaisesRegex(ValueError, "post-fault loss"):
            self.complete(events="\n".join(map(json.dumps, events)))

    def test_datanode_job_needs_no_executor_loss(self):
        proof = copy.deepcopy(self.proof)
        proof["publication_jobs"][0]["jobGroup"] = "datanode-publication-write"
        self.assertEqual(
            self.complete(
                phase="datanode-failure",
                task_proof=proof,
                victim="dn1",
                events=json.dumps(self.events[0]),
            ),
            [],
        )

    def test_owned_ipv4_executor_and_native_task_host_keep_the_same_identity(self):
        proof = copy.deepcopy(self.proof)
        proof["active_executors"][0]["hostPort"] = "172.18.0.3:1234"
        event = copy.deepcopy(self.event)
        event["Task Info"]["Host"] = "172.18.0.3"
        bindings = {"worker1": ["172.18.0.3"], "worker2": ["172.18.0.4"]}
        self.assertEqual(
            self.complete(
                task_proof=proof,
                bindings=bindings,
                events="\n".join(map(json.dumps, [self.events[0], event])),
            ),
            [event],
        )
        for worker in ("worker1", "worker2"):
            changed = copy.deepcopy(bindings)
            changed[worker] = ["foreign-hostname"]
            with self.subTest(worker=worker), self.assertRaises(ValueError):
                self.complete(task_proof=proof, bindings=changed)

    def test_kill_requires_same_incarnation_and_non_oom_137(self):
        for field, wrong in (
            ("ExitCode", 0),
            ("ExitCode", 137.0),
            ("OOMKilled", True),
            ("Running", True),
            ("Pid", 1),
            ("StartedAt", "replaced"),
        ):
            dead = self.request["killed"] | {field: wrong}
            with self.subTest(field=field), self.assertRaises(ValueError):
                self.check(
                    "fault-killed", dict(before=self.request["before"], killed=dead)
                )

    def test_active_publication_and_unique_owned_address_mapping(self):
        request = dict(
            phase="executor-failure",
            applications=[{"id": "app-owned"}],
            jobs=self.proof["publication_jobs"],
            executors=self.proof["active_executors"],
        )
        selected = self.check("fault-active", request)
        self.assertEqual(selected["app"], "app-owned")
        self.assertIsNone(self.check("fault-active", request | {"jobs": []}))
        proof = copy.deepcopy(self.proof)
        proof["active_executors"][0]["hostPort"] = "dn1:1234"
        self.assertIsNone(
            self.check(
                "fault-victim",
                dict(phase="executor-failure", task_proof=proof, bindings={}),
            )
        )
        for addresses in (
            {"worker1": ["dn1"]},
            {"worker1": ["dn1"], "worker2": ["dn1"]},
        ):
            with self.assertRaises(ValueError):
                self.check(
                    "fault-victim",
                    dict(
                        phase="executor-failure", task_proof=proof, bindings=addresses
                    ),
                )

    def test_direct_entry_preflight_and_unknown_hdfs_probe_precede_launch(self):
        with tempfile.TemporaryDirectory() as tmp:
            for answer in (2, 125):
                with patch.object(
                    failure.subprocess,
                    "run",
                    return_value=subprocess.CompletedProcess([], answer),
                ), patch.object(failure.subprocess, "Popen") as launch:
                    with self.assertRaisesRegex(RuntimeError, "existence is unknown"):
                        failure.exercise(Path(tmp), "executor-failure")
                    launch.assert_not_called()
            with patch.object(
                failure.phase_evidence, "checker", side_effect=ValueError("stale")
            ), patch.object(failure.subprocess, "run") as command:
                with self.assertRaisesRegex(ValueError, "stale"):
                    failure.exercise(Path(tmp), "executor-failure")
                command.assert_not_called()

    def test_actual_controller_targets_only_inspected_immutable_id(self):
        self.run_controller()

    def test_ambiguous_kill_preserves_primary_error_and_still_stops_driver(self):
        self.run_controller(failing=True)

    def test_truncated_container_id_cannot_reach_kill(self):
        self.run_controller(wrong_id=True)

    def run_controller(self, failing=False, wrong_id=False):
        phase_evidence.checker()
        (real_run, real_popen) = (subprocess.run, subprocess.Popen)

        class Driver:
            ended = False

            def poll(self):
                return 0 if self.ended else None

            def wait(self, timeout):
                self.ended = True
                return 0

        child = Driver()
        identifier = "a" * 64

        def launch(*args, **kwargs):
            if str(args[0][0]) == str(phase_evidence.BINARY):
                return real_popen(*args, **kwargs)
            kwargs["stdout"].write("PIPELINE_RESULT exact\n")
            kwargs["stdout"].flush()
            return child

        def compose(*args, **kwargs):
            if args[0] == "ps":
                return "truncated" if wrong_id else identifier
            self.assertEqual(args, ("start", "worker1"))
            if failing:
                raise RuntimeError("restore failed")
            return ""

        def owned(name, role):
            if role == "orders":
                return {"State": process()}
            self.assertEqual((name, role), (identifier, "worker1"))
            return {
                "Id": identifier,
                "State": process(not killed[0], 137 if killed[0] else 0),
            }

        killed = [False]

        def output(*args):
            if args[1] == "kill":
                self.assertEqual(
                    args, ("docker", "kill", "--signal", "SIGKILL", identifier)
                )
                if failing:
                    raise RuntimeError("ambiguous kill")
                killed[0] = True
            return ""

        def rest(path):
            if path == "/applications":
                return [{"id": "app-owned"}]
            return (
                self.proof["publication_jobs"]
                if "jobs?" in path
                else self.proof["active_executors"]
            )

        def run(args, **kwargs):
            if str(args[0]) == str(phase_evidence.BINARY):
                return real_run(args, **kwargs)
            return subprocess.CompletedProcess(args, 1)

        with tempfile.TemporaryDirectory() as temporary:
            path = Path(temporary).resolve()
            with patch.object(failure.subprocess, "run", side_effect=run), patch.object(
                failure.subprocess, "Popen", side_effect=launch
            ), patch.object(failure, "rest", side_effect=rest), patch.object(
                failure.lab, "compose", side_effect=compose
            ), patch.object(
                failure.lab, "owned", side_effect=owned
            ), patch.object(
                failure.lab, "counters", return_value={}
            ), patch.object(
                failure.lab, "actor"
            ), patch.object(
                failure.lab, "output", side_effect=output
            ) as commands, patch.object(
                failure.lab,
                "hdfs",
                side_effect=lambda *a: (
                    self.request["events"] if a[0] == "dfs" else "degraded diagnostic"
                ),
            ), patch.object(
                failure.time, "monotonic", side_effect=[0, 0, 0, 1, 2, 16, 30]
            ), patch.object(
                failure.time, "sleep"
            ):
                if wrong_id:
                    with self.assertRaisesRegex(ValueError, "full fault victim"):
                        failure.exercise(path, "executor-failure")
                elif failing:
                    with self.assertRaisesRegex(RuntimeError, "ambiguous kill"):
                        failure.exercise(path, "executor-failure")
                else:
                    self.assertEqual(
                        failure.exercise(path, "executor-failure"), "executor"
                    )
            if wrong_id:
                self.assertTrue(child.ended)
                self.assertFalse(killed[0])
                self.assertFalse((path / "fault-intent.json").exists())
                self.assertTrue(
                    all(call.args[1] != "kill" for call in commands.call_args_list)
                )
                return
            if failing:
                self.assertTrue(child.ended)
                self.assertTrue((path / "fault-intent.json").is_file())
                self.assertTrue((path / "cleanup-error.json").is_file())
                self.assertFalse((path / "recovery.json").exists())
                self.assertTrue(
                    any(call.args[1] == "stop" for call in commands.call_args_list)
                )
            else:
                self.assertTrue(killed[0])
                self.assertEqual(
                    json.loads((path / "recovery.json").read_text())["failed_tasks"],
                    [self.event],
                )
            self.assertEqual(
                commands.call_args_list[0].args,
                ("docker", "kill", "--signal", "SIGKILL", identifier),
            )


if __name__ == "__main__":
    unittest.main()
