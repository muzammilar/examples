"""Offline checks for rendered producer knobs and real outage-progress gates."""

import importlib
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest
from unittest.mock import patch

SCRIPTS = Path(__file__).resolve().parents[1] / "scripts"
sys.path.insert(0, str(SCRIPTS))
original_directory = Path.cwd()
with patch.dict(
    os.environ, {"KUBECTL": "kubectl --context kind-pinot-helm -n pinot-lab"}
):
    with patch(
        "subprocess.run",
        return_value=subprocess.CompletedProcess(
            [], 0, "unix:///offline-test.sock\n", ""
        ),
    ):
        pods = importlib.import_module("pods")
        scenarios = importlib.import_module("scenarios")
os.chdir(original_directory)


class FaultWiring(unittest.TestCase):
    def test_producer_environment_is_applied_without_command_override(self):
        with patch.object(pods, "apply") as apply:
            pods.pod(
                "producer-test",
                ["produce", "123"],
                extra_env={"PRODUCER_BATCH_ROWS": "1", "PRODUCER_PAUSE_MS": "0"},
            )
        container = apply.call_args.args[0]["spec"]["containers"][0]
        self.assertNotIn("command", container)
        values = {entry["name"]: entry["value"] for entry in container["env"]}
        self.assertEqual(values["PRODUCER_BATCH_ROWS"], "1")
        self.assertEqual(values["PRODUCER_PAUSE_MS"], "0")

    def test_fault_cannot_run_after_the_only_batch_already_finished(self):
        for rows in (1, 128):
            with self.subTest(rows=rows), patch.object(scenarios, "owner") as owner:
                with self.assertRaises(ValueError):
                    scenarios.trial("worker-loss", rows, 128)
                owner.assert_not_called()

    def test_only_complete_ack_records_inside_outage_prove_progress(self):
        with tempfile.TemporaryDirectory() as directory:
            journal = Path(directory) / "producer.jsonl"
            records = [
                {"outcome": "ack", "at_ns": 99, "events": [1]},
                {"outcome": "invoked", "at_ns": 110, "events": [1]},
                {"outcome": "ack", "at_ns": 200, "events": [1]},
            ]
            text = "".join(json.dumps(record) + "\n" for record in records)
            journal.write_text(text)
            with self.assertRaises(RuntimeError):
                scenarios.outage_acknowledgements(journal, 100, 200)
            journal.write_text(
                text + json.dumps({"outcome": "ack", "at_ns": 120, "events": [1]})
            )
            with self.assertRaises(RuntimeError):
                scenarios.outage_acknowledgements(journal, 100, 200)
            journal.write_text(
                text
                + json.dumps({"outcome": "ack", "at_ns": 120, "events": [1, 2]})
                + "\n"
            )
            proof = scenarios.outage_acknowledgements(journal, 100, 200)
            self.assertEqual(proof["acknowledged_batches"], 1)
            self.assertEqual(proof["acknowledged_events"], 2)
