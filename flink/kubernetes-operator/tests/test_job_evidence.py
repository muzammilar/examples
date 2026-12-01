import copy
import json
from pathlib import Path
import subprocess
import tempfile
import unittest
from unittest.mock import patch

import job
from job_evidence import JobEvidence

OWNER = "01234567-1234-5678-90ab-cdef12345678"
WORKER = "11234567-1234-5678-90ab-cdef12345678"
JOB_ID = "a" * 32


def capture():
    return {
        "job": {"state": "RUNNING", "jobName": "orders", "jobId": JOB_ID},
        "checkpoints": {"counts": {"completed": 2, "restored": 3}},
        "manager": {"name": "orders", "namespace": "flink-lab", "uid": OWNER},
        "pods": {
            "items": [
                {
                    "metadata": {
                        "name": "orders-taskmanager-1-1",
                        "uid": WORKER,
                        "namespace": "flink-lab",
                        "labels": {"component": "taskmanager", "app": "orders"},
                        "ownerReferences": [
                            {
                                "name": "orders",
                                "kind": "Deployment",
                                "uid": OWNER,
                                "controller": True,
                            }
                        ],
                    },
                    "status": {"phase": "Running"},
                },
            ]
        },
    }


class CheckpointEvidence(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.native = JobEvidence()

    def test_victim_requires_checkpoint_and_current_deployment_uid(self):
        fixture = capture()
        worker = self.native.check("victim", **fixture)
        self.assertEqual(
            worker,
            {
                "pod": "orders-taskmanager-1-1",
                "uid": WORKER,
                "job_id": JOB_ID,
                "restored_before": 3,
            },
        )
        fixture["checkpoints"]["counts"]["completed"] = 0
        self.assertIsNone(self.native.check("victim", **fixture))
        fixture["checkpoints"]["counts"]["completed"] = 2
        fixture["pods"]["items"][0]["metadata"]["ownerReferences"][0]["uid"] = WORKER
        with self.assertRaisesRegex(ValueError, "No running worker owned"):
            self.native.check("victim", **fixture)

    def test_old_restoration_or_a_different_job_cannot_qualify(self):
        source = capture()
        fault = self.native.check("victim", **source)
        request = {
            "job": source["job"],
            "fault": fault,
            "checkpoints": copy.deepcopy(source["checkpoints"]),
        }
        self.assertFalse(self.native.check("restoration", **request)["recovered"])
        request["checkpoints"]["counts"]["restored"] = 4
        self.assertTrue(self.native.check("restoration", **request)["recovered"])
        request["job"]["jobId"] = "b" * 32
        with self.assertRaisesRegex(ValueError, "job identity changed"):
            self.native.check("restoration", **request)

    def test_force_delete_has_uid_precondition_and_proves_old_uid_gone(self):
        victim = self.native.check("victim", **capture())
        with tempfile.TemporaryDirectory() as directory:
            path = Path(directory) / "case.jsonl"
            response = json.dumps({"metadata": {"uid": OWNER}})
            with patch.object(job, "call", side_effect=["{}", response]) as call:
                self.assertEqual(
                    job.delete_worker(path, victim, job.time.monotonic())["uid"], WORKER
                )
            expected_path = "/api/v1/namespaces/flink-lab/pods/orders-taskmanager-1-1"
            args, kwargs = call.call_args_list[0]
            self.assertEqual(args, ("delete", "--raw", expected_path, "-f", "-"))
            options = json.loads(kwargs["data"])
            self.assertEqual(options["preconditions"], {"uid": WORKER})
            self.assertEqual(options["gracePeriodSeconds"], 0)
            self.assertEqual(
                json.loads(path.with_suffix(".fault.json").read_text())["request"],
                options,
            )
            self.assertEqual(
                call.call_args_list[1].args[0:3], ("get", "pod", victim["pod"])
            )

    def test_ambiguous_delete_preserves_intent_without_retry(self):
        victim = self.native.check("victim", **capture())
        with tempfile.TemporaryDirectory() as directory:
            path = Path(directory) / "case.jsonl"
            with (
                patch.object(
                    job, "call", side_effect=subprocess.TimeoutExpired("delete", 60)
                ) as call,
                self.assertRaises(subprocess.TimeoutExpired),
            ):
                job.delete_worker(path, victim, job.time.monotonic())
            self.assertEqual(call.call_count, 1)
            self.assertEqual(
                json.loads(path.with_suffix(".fault.json").read_text())["uid"], WORKER
            )

    def test_direct_fault_entry_preflights_tool_before_cluster_reads(self):
        with (
            patch.object(job.sys, "argv", ["job.py", "task-recovery"]),
            patch.object(
                job, "JobEvidence", side_effect=RuntimeError("bad evidence tool")
            ),
            patch.object(job, "call") as call,
            self.assertRaisesRegex(RuntimeError, "bad evidence tool"),
        ):
            job.main()
        call.assert_not_called()


if __name__ == "__main__":
    unittest.main()
