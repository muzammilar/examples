import copy
import json
from pathlib import Path
import subprocess
import tempfile
import unittest
from unittest.mock import patch

import events
import lifecycle


WRITER = "Logging events to hdfs://namenode:9000/lab/events/orders-write-0.inprogress"
FAULT = {
    "pod": "example-exec-1",
    "uid": "executor-uid",
    "executor_id": "1",
    "elapsed_s": 3,
}


def history():
    return [
        {"Event": "SparkListenerApplicationStart", "App ID": "orders-write-0"},
        {"Event": "SparkListenerExecutorRemoved", "Executor ID": "1", "Timestamp": 200},
        {
            "Event": "SparkListenerTaskEnd",
            "Task Info": {"Executor ID": "1", "Finish Time": 201},
            "Task End Reason": {"Reason": "ExecutorLostFailure", "Executor ID": "1"},
        },
    ]


class EventEvidenceTests(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.evidence = events.EventEvidence()

    def check(self, rows):
        return self.evidence.check(
            "proof",
            history="\n".join(map(json.dumps, rows)),
            driver=WRITER,
            fault=FAULT,
            injected_at_ms=100,
        )

    def test_only_matching_native_post_fault_events_form_proof(self):
        rows = history()
        earlier = copy.deepcopy(rows[1])
        earlier["Timestamp"] = 99
        result = self.check([rows[0], earlier, *rows[1:]])
        self.assertEqual(result["matching_executor_removals"], [rows[1]])
        self.assertEqual(result["matching_failed_tasks"], [rows[2]])
        self.assertEqual(result["application_id"], "orders-write-0")

    def test_old_failure_and_wrong_application_refuse(self):
        rows = history()
        rows[2]["Task Info"]["Finish Time"] = 99
        with self.assertRaisesRegex(ValueError, "post-fault"):
            self.check(rows)
        rows = history()
        rows[2]["Task End Reason"]["Reason"] = "ExceptionFailure"
        with self.assertRaisesRegex(ValueError, "post-fault"):
            self.check(rows)
        rows = history()
        rows.append({"Event": "SparkListenerApplicationStart", "App ID": "reader"})
        with self.assertRaisesRegex(ValueError, "wrong Spark application"):
            self.check(rows)

    def test_unique_writer_path_is_required_before_hdfs_read(self):
        self.assertEqual(
            self.evidence.check("application", driver=WRITER), "orders-write-0"
        )
        with self.assertRaisesRegex(ValueError, "one native writer"):
            self.evidence.check(
                "application",
                driver=WRITER + "\n" + WRITER.replace("write-0", "write-1"),
            )

    def test_fault_time_comes_from_single_matching_observation(self):
        with tempfile.TemporaryDirectory() as directory:
            path = Path(directory) / "writer.jsonl"
            row = {
                "injection": FAULT,
                "elapsed_s": 2,
                "utc": "1970-01-01T00:00:00.123+00:00",
            }
            path.write_text(json.dumps(row) + "\n")
            self.assertEqual(events.injection_time(path, FAULT), 1123)
            explicit = dict(FAULT, injected_at_ms=1317)
            path.write_text(json.dumps(dict(row, injection=explicit)) + "\n")
            self.assertEqual(events.injection_time(path, explicit), 1317)
            with path.open("a") as stream:
                stream.write(json.dumps(dict(row, injection=explicit)) + "\n")
            with self.assertRaisesRegex(ValueError, "one matching executor fault"):
                events.injection_time(path, explicit)

    def test_delete_uses_uid_and_does_not_retry_unknown_result(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            with (
                patch.object(lifecycle.kube, "run") as delete,
                patch.object(
                    lifecycle.kube,
                    "get",
                    return_value={"metadata": {"uid": "replacement"}},
                ),
            ):
                self.assertGreater(lifecycle.delete_executor(root, FAULT), 0)
            self.assertEqual(
                delete.call_args.args,
                (
                    "delete",
                    "--raw",
                    "/api/v1/namespaces/spark-lab/pods/example-exec-1",
                    "-f",
                    "-",
                ),
            )
            options = json.loads(delete.call_args.kwargs["data"])
            self.assertEqual(options["preconditions"], {"uid": FAULT["uid"]})
            self.assertEqual(
                json.loads((root / "executor-fault-intent.json").read_text())[
                    "request"
                ],
                options,
            )
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            with (
                patch.object(
                    lifecycle.kube,
                    "run",
                    side_effect=subprocess.TimeoutExpired("delete", 60),
                ) as delete,
                self.assertRaises(subprocess.TimeoutExpired),
            ):
                lifecycle.delete_executor(root, FAULT)
            self.assertEqual(delete.call_count, 1)
            self.assertTrue((root / "executor-fault-intent.json").is_file())


if __name__ == "__main__":
    unittest.main()
