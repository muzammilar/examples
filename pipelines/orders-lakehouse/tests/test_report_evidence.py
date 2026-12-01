"""Offline native resource/status evidence and safe ignored report publication."""

import datetime
import json
from pathlib import Path
import sys
import tempfile
import unittest
from unittest.mock import patch

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "scripts"))
import curate
import report_evidence as native
import resource_report

START = "2026-11-28T00:00:00.000000000Z"
START_NS = int(
    datetime.datetime.fromisoformat(START.replace("Z", "+00:00")).timestamp() * 10**9
)


def counters(cpu, read=0):
    return f"METRIC:cpu.stat\nusage_usec {cpu}\nMETRIC:memory.current\n3\nMETRIC:memory.peak\n7\nMETRIC:io.stat\n8:0 rbytes={read} wbytes=2 rios=1 wios=1\n"


def member(cpu=1, started=START, role="broker", status=0):
    return dict(started=started, role=role, status=status, output=counters(cpu))


class ReportTests(unittest.TestCase):
    def setUp(self):
        temporary = tempfile.TemporaryDirectory()
        self.addCleanup(temporary.cleanup)
        self.root = Path(temporary.name).resolve()
        self.phase = self.root / "results/test"
        self.phase.mkdir(parents=True)
        self.write(
            "status.json",
            dict(started_ns=START_NS, ended_ns=START_NS + 10**9, passed=False),
        )
        self.write("before-cgroups.json", {"id": member()})
        self.write("after-cgroups.json", {"id": member(5)})
        (self.phase / "resources.jsonl").write_text('{"stats":[]}\n')

    def write(self, name, value):
        (self.phase / name).write_text(json.dumps(value))

    def summary(self):
        return resource_report.summarize(self.phase)

    def test_counter_units_and_device_sums(self):
        value = resource_report.parse(
            counters(10, 40) + "8:1 rbytes=2 wbytes=3 rios=4 wios=5\n"
        )
        self.assertEqual((value["cpu_us"], value["rbytes"], value["wios"]), (10, 42, 6))
        self.assertEqual(resource_report.memory_bytes("1.5MiB"), 1572864.0)
        self.assertEqual(
            resource_report.parse(counters(10).replace("\n", "\r\n"))["cpu_us"], 10
        )

    def test_duplicate_native_counter_fields_or_devices_refuse(self):
        for text in (
            "METRIC:cpu.stat\nusage_usec 1\nusage_usec 1000\n",
            "METRIC:io.stat\n8:1 rbytes=37 rbytes=37 rios=2\n",
            "METRIC:io.stat\n8:1 rbytes=37 rios=2\n8:1 rbytes=37 rios=2\n",
            "METRIC:io.stat\n8:1 dbytes=1 dbytes=2\n",
        ):
            with self.subTest(text=text):
                with self.assertRaisesRegex(RuntimeError, "Duplicate native"):
                    resource_report.parse(text)
        # The old parser joins repeated sections. Distinct fields/devices keep
        # that behavior, while repeated observations of one counter refuse.
        self.assertEqual(
            resource_report.parse("METRIC:cpu.stat\nusage_usec 1\n"
                                  "METRIC:cpu.stat\nuser_usec 2\n")["cpu_us"],
            1,
        )
        self.assertEqual(
            resource_report.parse("METRIC:io.stat\n8:1 rbytes=2\n"
                                  "METRIC:io.stat\n8:2 rbytes=3\n")["rbytes"],
            5,
        )

    def test_same_container_cannot_change_role(self):
        for started in (START, "2026-11-27T00:00:00Z"):
            self.write("after-cgroups.json", {"id": member(5, started=started, role="foreign")})
            with self.subTest(started=started):
                with self.assertRaisesRegex(RuntimeError, "role changed"):
                    self.summary()

    def test_retained_incarnation_and_empty_samples_keep_exact_types(self):
        value = self.summary()
        self.assertEqual(value["native_retained_role_deltas"]["cpu_us"], 4)
        self.assertEqual(value["sampled_cpu_mean_percent_one_core_100"], 0)
        self.assertIs(type(value["sampled_cpu_mean_percent_one_core_100"]), int)
        self.assertEqual(value["sample_count"], 1)

    def test_created_restarted_unavailable_and_stopped_roles_are_distinct(self):
        self.write(
            "before-cgroups.json",
            {"stopped": member(role="gone"), "reset": member(role="restarted")},
        )
        self.write(
            "after-cgroups.json",
            {
                "born": member(9, started="2026-11-28T00:00:01Z", role="new"),
                "reset": member(40, started="2026-11-27T00:00:00Z", role="restarted"),
                "unavailable": member(
                    5, started="2026-11-28T00:00:01Z", role="missing", status=1
                ),
            },
        )
        value = self.summary()
        self.assertEqual(value["native_retained_role_deltas"]["cpu_us"], 9)
        self.assertEqual(
            value["roles_created_within_phase_from_zero"], ["new", "missing"]
        )
        self.assertEqual(value["restarted_roles_excluded_from_delta"], ["restarted"])
        self.assertEqual(value["roles_stopped_before_final_counter"], ["gone"])
        self.assertEqual(value["roles_with_unavailable_native_counters"], ["missing"])

    def test_creation_boundary_keeps_exact_datetime_rounding_above_2_to_53_microseconds(
        self,
    ):
        started = "2256-01-01T00:00:00.000001Z"
        boundary = int(
            datetime.datetime.fromisoformat(started.replace("Z", "+00:00")).timestamp()
            * 10**9
        )
        self.write("before-cgroups.json", {})
        self.write("after-cgroups.json", {"id": member(10, started=started)})
        for offset in (0, 1):
            self.write("status.json", dict(started_ns=boundary + offset))
            value = self.summary()
            with self.subTest(offset=offset):
                self.assertEqual(
                    value["roles_created_within_phase_from_zero"],
                    ["broker"] if offset == 0 else [],
                )
                self.assertEqual(
                    value["restarted_roles_excluded_from_delta"],
                    [] if offset == 0 else ["broker"],
                )

    def test_pre_stop_scope_does_not_invent_shutdown_tail(self):
        self.write("after-cgroups.json", {})
        self.write("pre-stop-cgroups.json", {"id": member(8)})
        value = self.summary()
        self.assertIn("shutdown tail unavailable", value["native_delta_scope"])
        self.assertEqual(value["native_retained_role_deltas"]["cpu_us"], 7)

    def test_actor_counters_and_current_sample_means_are_separate(self):
        actor = {"cpu.stat": "usage_usec 11", "memory.peak": "25"}
        (self.phase / "actor.log").write_text(
            "Compose diagnostic\nACTOR_COUNTERS " + json.dumps(actor) + "\n"
        )
        (self.phase / "resources.jsonl").write_text(
            json.dumps(dict(stats=[dict(MemUsage="1MiB / 2GiB", CPUPerc="2.25%")]))
            + "\n"
        )
        value = self.summary()
        self.assertEqual(
            value["actor_lifetime_counters"],
            [dict(log="actor.log", counters={"cpu_us": 11, "memory.peak": 25})],
        )
        self.assertEqual(value["sampled_aggregate_memory_mean_bytes"], 1048576)
        self.assertIs(type(value["sampled_aggregate_memory_mean_bytes"]), int)
        self.assertEqual(value["sampled_cpu_mean_percent_one_core_100"], 2.25)

    def test_actual_publisher_preserves_failure_and_historical_file(self):
        history = self.root / "reports/QUALIFICATION.json"
        history.parent.mkdir()
        history.write_text('{"historical":true}')
        with patch.object(curate.lab, "ROOT", self.root), patch("builtins.print"):
            curate.main()
        self.assertEqual(history.read_text(), '{"historical":true}')
        report = json.loads((self.root / ".build/qualification.json").read_text())
        self.assertIs(report["phases"][0]["passed"], False)
        self.assertEqual(report["phases"][0]["wall_s"], 1.0)
        self.assertEqual(
            report["native_reporter"]["source_sha256"], native.identity()[0]
        )

    def test_input_mutation_refuses_before_publication(self):
        checker = native.ReportEvidence(self.root)
        answer = checker.check("report")
        self.write("status.json", dict(started_ns=START_NS, passed=True, changed=True))
        with self.assertRaisesRegex(RuntimeError, "changed"):
            native.publish(self.root, {}, answer["inputs"], checker)
        self.assertFalse((self.root / ".build/qualification.json").exists())

    def test_linked_input_or_build_parent_refuses(self):
        original = self.phase / "before-cgroups.json"
        foreign = self.root / "foreign.json"
        original.rename(foreign)
        original.symlink_to(foreign)
        with self.assertRaisesRegex(RuntimeError, "Linked|regular"):
            self.summary()
        original.unlink()
        foreign.rename(original)
        outside = self.root / "outside"
        outside.mkdir()
        (self.root / ".build").symlink_to(outside, target_is_directory=True)
        checker = native.ReportEvidence(self.root)
        answer = checker.check("report")
        with self.assertRaisesRegex(RuntimeError, "linked report publication"):
            native.publish(self.root, {}, answer["inputs"], checker)
        self.assertEqual(list(outside.iterdir()), [])

    def test_replaced_publication_parent_cannot_write_outside_build(self):
        checker = native.ReportEvidence(self.root)
        answer = checker.check("report")
        outside = self.root / "outside"
        outside.mkdir()
        original_check = native.check_inputs

        def replace_parent(inputs):
            original_check(inputs)
            (self.root / ".build").rename(self.root / "saved-build")
            (self.root / ".build").symlink_to(outside, target_is_directory=True)

        with patch.object(native, "check_inputs", side_effect=replace_parent):
            with self.assertRaisesRegex(RuntimeError, "directory changed"):
                native.publish(self.root, {}, answer["inputs"], checker)
        self.assertEqual(list(outside.iterdir()), [])
        self.assertEqual(list((self.root / "saved-build").iterdir()), [])

    def test_counter_regression_and_stale_source_do_not_publish(self):
        self.write("after-cgroups.json", {"id": member(0)})
        self.assertNotIn("cpu_us", self.summary()["native_retained_role_deltas"])
        with patch.object(native, "identity", return_value=("stale", "binary")):
            with self.assertRaisesRegex(RuntimeError, "Stale report checker"):
                native.ReportEvidence(self.root)


if __name__ == "__main__":
    unittest.main()
