"""Synthetic offline publication controls; these are not native recovery results."""

import hashlib
import importlib.util
import json
import os
from pathlib import Path
import subprocess
import tempfile
import unittest
from unittest.mock import patch

PROJECT = Path(__file__).resolve().parents[1]
BINARY = PROJECT / ".build/journal-report/journal-report"


def save(path, value):
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(json.dumps(value) + "\n")


def fixture(root, *, storage="volume", scenario="process-crash", label=None):
    """Small declared inputs with known rates, restarts and independent digests."""
    case = root / "results/journal-live" / (label or storage + "-" + scenario)
    case.mkdir(parents=True)
    source = case / "tested-controller.py"
    source.write_text("# independent synthetic executed source\n")
    data = root / "results/data" / (case.name + "-synthetic.csv")
    data.parent.mkdir(parents=True, exist_ok=True)
    data.write_text("id,qty\n1,2\n")
    save(
        case / "setup.json",
        {
            "scenario": scenario,
            "storage": storage,
            "source_sha256": {
                str(source.relative_to(root)): hashlib.sha256(
                    source.read_bytes()
                ).hexdigest()
            },
            "fixture": {
                "sha256": {data.name: hashlib.sha256(data.read_bytes()).hexdigest()}
            },
        },
    )
    save(
        case / "result.json",
        {
            "passed": True,
            "finalized_after_cleanup": True,
            "proof": {"acknowledged_loss": 0},
        },
    )
    save(case / "costs.json", {"cleanup_errors": []})
    if scenario == "writer-lock":
        save(
            case / "fencing-proof.json",
            {
                "passed": True,
                "image_id": "synthetic-image",
                "attempts": [
                    {"attempt": i, "rejected_by_lock": True} for i in range(10)
                ],
            },
        )
    else:
        for cycle in (1, 2):
            save(
                case / f"cycle-{cycle}-killed.json",
                {
                    "Id": "synthetic-server",
                    "Image": "synthetic-image",
                    "State": {
                        "Running": False,
                        "ExitCode": 137,
                        "StartedAt": "generation-" + str(cycle),
                    },
                },
            )
    for checkpoint, generation, cpu in (
        ("a", "generation-1", 1000000),
        ("b", "generation-1", 2000000),
        ("c", "generation-2", 500000),
    ):
        records = {}
        for role in ("server", "control", "writer", "reader"):
            memory = 4 * 1024**3 if role == "server" else 512 * 1024**2
            records[role] = {
                "Id": "synthetic-" + role,
                "Image": "synthetic-image",
                "HostConfig": {
                    "NanoCpus": 10**9,
                    "Memory": memory,
                    "MemorySwap": memory,
                },
                "State": {"StartedAt": generation, "Running": True},
            }
            (case / f"{checkpoint}-{role}-native.txt").write_text(
                f"usage_usec {cpu}\nuser_usec 500000\nsystem_usec 200000\n__MEMORY__\n1048576\nVmHWM: 100 kB\n__IO__\n8:0 rbytes=10 wbytes=20 rios=1 wios=2\n8:1\n"
            )
        save(case / f"{checkpoint}-inspect.json", records)
    if scenario == "process-crash":
        for cycle, source_checkpoint in ((1, "a"), (2, "c")):
            checkpoint = f"cycle-{cycle}-before"
            (case / f"{checkpoint}-inspect.json").write_bytes(
                (case / f"{source_checkpoint}-inspect.json").read_bytes()
            )
            for role in ("server", "control", "writer", "reader"):
                (case / f"{checkpoint}-{role}-native.txt").write_bytes(
                    (case / f"{source_checkpoint}-{role}-native.txt").read_bytes()
                )
    samples = []
    for phase, generation, stamp, cpu, memory in (
        ("baseline", "generation-1", 1, 100, 10),
        ("baseline", "generation-1", 3, 1000000100, 20),
        ("outage", "generation-1", 4, 2000000100, 30),
        ("recovery", "generation-2", 5, 100, 40),
        ("recovery", "generation-2", 7, 2000000100, 50),
    ):
        samples.append(
            {
                "phase": phase,
                "disk": {
                    "files": {
                        "journal.log": {"bytes": stamp * 10},
                        "export.csv": {"bytes": 9999},
                    }
                },
                "roles": {
                    role: {
                        "started_at": generation,
                        "sample": {
                            "time": stamp,
                            "cpu_ns": cpu,
                            "charged_memory_bytes": memory,
                            "network_bytes": {"rx": stamp},
                        },
                    }
                    for role in ("server", "control", "writer", "reader")
                },
            }
        )
    (case / "resources.jsonl").write_text(
        "".join(json.dumps(s) + "\n" for s in samples)
    )
    events = [
        {"kind": "phase", "phase": "baseline"},
        {
            "kind": "write",
            "phase": "baseline",
            "status": "ok",
            "invocation_ns": 1000000000,
            "monotonic_ns": 2000000000,
        },
        {
            "kind": "write",
            "phase": "baseline",
            "status": "error",
            "invocation_ns": 2500000000,
            "monotonic_ns": 3000000000,
        },
        {
            "kind": "read",
            "phase": "baseline",
            "status": "ok",
            "invocation_ns": 1000000000,
            "monotonic_ns": 4000000000,
        },
    ]
    (case / "history.jsonl").write_text("".join(json.dumps(e) + "\n" for e in events))
    if storage == "volume":
        save(case / "volume-initialization.json", {"owned": "synthetic"})
        state = case / "state"
        state.mkdir()
        (state / "journal.log").write_bytes(b"synthetic-native-journal" * 3)
        size = (state / "journal.log").stat()
        save(
            case / "volume-export.json",
            {
                "monotonic_ns": 100,
                "files": {
                    "journal.log": {
                        "bytes": size.st_size,
                        "allocated_bytes": size.st_blocks * 512,
                    }
                },
                "raced_paths": [],
                "logical_bytes": size.st_size,
                "allocated_bytes": size.st_blocks * 512,
            },
        )
        save(
            case / "volume-export-fenced.json",
            {
                "Id": "synthetic-server",
                "Image": "synthetic-image",
                "State": {"Running": False, "StartedAt": "generation-2"},
            },
        )
    return case


class JournalPublisher(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        if not BINARY.is_file():
            raise unittest.SkipTest("Run project make check-journal-report")

    def setUp(self):
        self.temporary = tempfile.TemporaryDirectory()
        self.addCleanup(self.temporary.cleanup)
        self.root = Path(self.temporary.name).resolve()
        self.case = fixture(self.root)

    def invoke(self, case=None):
        return subprocess.run(
            [str(BINARY), str(self.root), str(case or self.case)],
            text=True,
            capture_output=True,
            timeout=15,
        )

    def result(self, case=None):
        result = self.invoke(case)
        self.assertEqual(result.returncode, 0, result.stderr)
        return json.loads(result.stdout)

    def change(self, name, transform):
        path = self.case / name
        value = json.loads(path.read_text())
        transform(value)
        save(path, value)

    def test_bind_volume_and_lock_positive_rates_and_generation_bounds(self):
        for storage, scenario in (
            ("bind", "process-crash"),
            ("volume", "process-crash"),
            ("volume", "writer-lock"),
        ):
            case = (
                self.case
                if (storage, scenario) == ("volume", "process-crash")
                else fixture(self.root, storage=storage, scenario=scenario)
            )
            result = self.result(case)
            self.assertEqual(
                result["native_generation_counters"]["server"]["generation-1"][
                    "cpu_core_seconds"
                ],
                2,
            )
            self.assertEqual(
                result["native_generation_counters"]["server"]["generation-2"][
                    "cpu_core_seconds"
                ],
                0.5,
            )
            baseline = result["phase_sample_summaries"]["baseline"]["server"]
            self.assertEqual(baseline["cpu_observed_core_seconds"], 1)
            self.assertEqual(baseline["sampled_memory_mean_bytes"], 15)
            self.assertEqual(
                result["phase_sample_summaries"]["outage"]["server"][
                    "cpu_observed_window_s"
                ],
                0,
            )
            peak = result["phase_sample_summaries"]["outage"]["server"][
                "cpu_utilization_peak_percent_one_core_100"
            ]
            self.assertIs(type(peak), int)
            self.assertEqual(peak, 0)
            self.assertEqual(result["sampled_native_file_bytes_max"], 70)
            rate = result["observed_completion_rates"]["baseline/write"]
            self.assertEqual(rate["successful_per_second"], 0.5)
            self.assertEqual(rate["failed_per_second"], 0.5)

    def test_failure_finalization_cleanup_and_wrong_kill_refuse(self):
        for name, change in (
            ("result.json", lambda v: v.update(passed=False)),
            ("result.json", lambda v: v.update(finalized_after_cleanup=False)),
            ("costs.json", lambda v: v.update(cleanup_errors=["preserved failure"])),
            ("cycle-1-killed.json", lambda v: v["State"].update(ExitCode=0)),
        ):
            path = self.case / name
            original = path.read_bytes()
            with self.subTest(name=name):
                self.change(name, change)
                self.assertNotEqual(self.invoke().returncode, 0)
                self.assertEqual(self.invoke().stdout, "")
            path.write_bytes(original)

    def test_current_source_and_independent_fixture_changes_refuse(self):
        for path in (
            self.case / "tested-controller.py",
            self.root / "results/data" / (self.case.name + "-synthetic.csv"),
        ):
            original = path.read_bytes()
            path.write_bytes(original + b"changed")
            self.assertNotEqual(self.invoke().returncode, 0)
            path.write_bytes(original)

    def test_budget_image_and_incomplete_native_checkpoints_refuse(self):
        for transform in (
            lambda v: v["server"]["HostConfig"].update(Memory=1),
            lambda v: v["server"].update(Image="replacement-image"),
        ):
            path = self.case / "a-inspect.json"
            original = path.read_bytes()
            self.change(path.name, transform)
            self.assertNotEqual(self.invoke().returncode, 0)
            path.write_bytes(original)
        (self.case / "a-server-native.txt").write_text("missing native counters")
        self.assertNotEqual(self.invoke().returncode, 0)

    def test_same_generation_counter_reset_and_zero_window_refuse(self):
        path = self.case / "resources.jsonl"
        original = path.read_text()
        rows = list(map(json.loads, original.splitlines()))
        for key, value in (("time", 1), ("cpu_ns", 0)):
            changed = json.loads(json.dumps(rows))
            changed[1]["roles"]["server"]["sample"][key] = value
            path.write_text("".join(json.dumps(r) + "\n" for r in changed))
            self.assertNotEqual(self.invoke().returncode, 0)
        path.write_text(original)
        history = self.case / "history.jsonl"
        history.write_text(
            json.dumps(
                {
                    "kind": "write",
                    "phase": "x",
                    "status": "ok",
                    "invocation_ns": 1,
                    "monotonic_ns": 1,
                }
            )
            + "\n"
        )
        self.assertNotEqual(self.invoke().returncode, 0)

    def test_lock_attempts_image_and_export_fencing_refuse(self):
        case = fixture(self.root, scenario="writer-lock")
        path = case / "fencing-proof.json"
        original = path.read_bytes()
        for key, value in (
            ("passed", False),
            ("attempts", [{"rejected_by_lock": True}] * 9),
            ("attempts", [{"rejected_by_lock": False}] * 10),
            ("image_id", "another-image"),
        ):
            proof = json.loads(original)
            proof[key] = value
            save(path, proof)
            self.assertNotEqual(self.invoke(case).returncode, 0)
        path.write_bytes(original)
        save(case / "volume-export-fenced.json", {"State": {"Running": True}})
        self.assertNotEqual(self.invoke(case).returncode, 0)

    def test_symlinked_or_escaped_evidence_and_partial_json_refuse(self):
        path = self.case / "result.json"
        outside = self.root / "outside.json"
        outside.write_bytes(path.read_bytes())
        path.unlink()
        path.symlink_to(outside)
        self.assertNotEqual(self.invoke().returncode, 0)
        path.unlink()
        path.write_text('{"passed":')
        self.assertNotEqual(self.invoke().returncode, 0)

    def test_io_unavailable_zero_and_duplicate_devices(self):
        path = self.case / "a-server-native.txt"
        original = path.read_text()
        prefix = original.split("__IO__\n")[0] + "__IO__\n"
        for raw, available in (("unavailable\n", False), ("8:0\n", True)):
            path.write_text(prefix + raw)
            result = self.result()["native_generation_counters"]["server"][
                "generation-1"
            ]["io_checkpoints"]["a-inspect.json"]
            self.assertEqual(result["available"], available)
        for raw in (
            "8:0\n8:0\n",
            "8:0 rbytes=1\n",
            "8:0 rbytes=-1 wbytes=0 rios=0 wios=0\n",
        ):
            path.write_text(prefix + raw)
            self.assertNotEqual(self.invoke().returncode, 0)

    def test_atomic_publication_preserves_identical_and_refuses_other_or_failed_link(
        self,
    ):
        spec = importlib.util.spec_from_file_location(
            "journal_publisher", PROJECT / "scripts/write_journal_results.py"
        )
        module = importlib.util.module_from_spec(spec)
        spec.loader.exec_module(module)
        output = self.root / "out.json"
        with patch.object(module, "ROOT", self.root):
            module.publish(self.case, output)
            original = output.read_bytes()
            module.publish(self.case, output)
            self.assertEqual(output.read_bytes(), original)
            forged = json.loads(original)
            forged["result"]["passed"] = 1
            output.write_text(json.dumps(forged))
            with self.assertRaisesRegex(RuntimeError, "differs"):
                module.publish(self.case, output)
            output.write_text('{"existing":"failure"}\n')
            with self.assertRaisesRegex(RuntimeError, "differs"):
                module.publish(self.case, output)
            self.assertEqual(output.read_text(), '{"existing":"failure"}\n')
            fresh = self.root / "interrupted.json"
            with patch.object(
                module.os, "link", side_effect=OSError("injected publish interruption")
            ), self.assertRaises(OSError):
                module.publish(self.case, fresh)
            self.assertFalse(fresh.exists())
            self.assertFalse(list(self.root.glob(".interrupted.json-*")))
            module.publish(self.case, fresh)

    def test_forged_success_empty_inventory_and_absent_actor_observations_refuse(self):
        for name, transform in (
            ("result.json", lambda v: v.update(passed="yes")),
            ("result.json", lambda v: v.update(finalized_after_cleanup=1)),
            ("costs.json", lambda v: v.update(cleanup_errors=None)),
            ("setup.json", lambda v: v.update(source_sha256={})),
            ("setup.json", lambda v: v["fixture"].update(sha256={})),
            ("a-inspect.json", lambda v: v.pop("control")),
        ):
            path = self.case / name
            original = path.read_bytes()
            self.change(name, transform)
            self.assertNotEqual(self.invoke().returncode, 0, name)
            path.write_bytes(original)
        for name in ("resources.jsonl", "history.jsonl"):
            path = self.case / name
            original = path.read_bytes()
            path.write_text("")
            self.assertNotEqual(self.invoke().returncode, 0, name)
            path.write_bytes(original)

    def test_wrapper_preserves_symlink_case_rejection(self):
        spec = importlib.util.spec_from_file_location(
            "journal_link_publisher", PROJECT / "scripts/write_journal_results.py"
        )
        module = importlib.util.module_from_spec(spec)
        spec.loader.exec_module(module)
        link = self.root / "results/journal-live/alias"
        link.symlink_to(self.case, target_is_directory=True)
        with patch.object(module, "ROOT", self.root), self.assertRaises(
            subprocess.CalledProcessError
        ):
            module.reduce(link)

    def test_sampled_epoch_must_belong_to_native_actor_and_text_framing_matches(self):
        path = self.case / "resources.jsonl"
        original = path.read_bytes()
        rows = list(map(json.loads, original.splitlines()))
        rows[0]["roles"]["server"]["started_at"] = "unrecorded-generation"
        path.write_text("".join(json.dumps(row) + "\n" for row in rows))
        self.assertNotEqual(self.invoke().returncode, 0)
        path.write_bytes(original)
        expected = self.result()
        for path in [
            self.case / "resources.jsonl",
            self.case / "history.jsonl",
            *self.case.glob("*-native.txt"),
        ]:
            path.write_bytes(path.read_bytes().replace(b"\n", b"\r\n"))
        observed = self.result()
        for key in ("resource_history_sha256", "history_sha256"):
            self.assertNotEqual(observed.pop(key), expected.pop(key))
        self.assertEqual(observed, expected)

    def test_each_sample_validates_time_and_cpu_even_without_a_preceding_interval(self):
        path = self.case / "resources.jsonl"
        original = path.read_bytes()
        for index in (0, 2, 3):
            for key, value in (
                ("time", "bad-time"),
                ("time", -1),
                ("cpu_ns", "bad-cpu"),
                ("cpu_ns", -1),
            ):
                rows = list(map(json.loads, original.splitlines()))
                rows[index]["roles"]["server"]["sample"][key] = value
                path.write_text("".join(json.dumps(row) + "\n" for row in rows))
                self.assertNotEqual(self.invoke().returncode, 0, (index, key, value))
        path.write_bytes(original)

    def test_individual_completion_cannot_precede_invocation_inside_a_valid_aggregate(
        self,
    ):
        path = self.case / "history.jsonl"
        rows = list(map(json.loads, path.read_text().splitlines()))
        rows[2]["invocation_ns"] = 5000000000
        rows[2]["monotonic_ns"] = 3000000000
        path.write_text("".join(json.dumps(row) + "\n" for row in rows))
        self.assertNotEqual(self.invoke().returncode, 0)

    def test_volume_export_receipt_inventory_and_fenced_server_must_be_genuine(self):
        path = self.case / "volume-export.json"
        original = path.read_bytes()
        for transform in (
            lambda v: v.clear(),
            lambda v: v.update(files={}),
            lambda v: v.update(raced_paths=["journal.log"]),
            lambda v: v.update(logical_bytes=1),
            lambda v: v.update(allocated_bytes=1),
            lambda v: v.update(monotonic_ns=0),
            lambda v: v["files"]["journal.log"].update(bytes=1),
        ):
            value = json.loads(original)
            transform(value)
            save(path, value)
            self.assertNotEqual(self.invoke().returncode, 0)
        path.write_bytes(original)
        fence_path = self.case / "volume-export-fenced.json"
        fence = json.loads(fence_path.read_text())
        fence["Id"] = "another-container"
        save(fence_path, fence)
        self.assertNotEqual(self.invoke().returncode, 0)
        fence["Id"] = "synthetic-server"
        save(fence_path, fence)
        (self.case / "state/unexported-extra").write_text("unexpected")
        self.assertNotEqual(self.invoke().returncode, 0)

    def test_duplicate_lock_ids_and_mismatched_kill_epoch_or_container_refuse(self):
        case = fixture(self.root, scenario="writer-lock")
        proof_path = case / "fencing-proof.json"
        proof = json.loads(proof_path.read_text())
        proof["attempts"] = [proof["attempts"][0]] * 10
        save(proof_path, proof)
        self.assertNotEqual(self.invoke(case).returncode, 0)
        path = self.case / "cycle-1-killed.json"
        original = path.read_bytes()
        for key, value in (("Id", "another-container"), ("Image", "another-image")):
            killed = json.loads(original)
            killed[key] = value
            save(path, killed)
            self.assertNotEqual(self.invoke().returncode, 0)
        killed = json.loads(original)
        killed["State"]["StartedAt"] = "another-generation"
        save(path, killed)
        self.assertNotEqual(self.invoke().returncode, 0)
