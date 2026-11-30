"""Offline native topology/CDC contracts and collection-order controls."""

import copy
import json
import unittest
from contextlib import ExitStack
from unittest.mock import patch

import enrichment_control as control
import enrichment_lab as lab
import retained_history
import enrichment_lifecycle as lifecycle


def snapshot():
    topics = {
        "__consumer_offsets": 50, "__transaction_state": 50,
        "connect-configs": 1, "connect-offsets": 25, "connect-status": 5,
        "orders": 6, "orders.enriched": 6, "pg.public.customers": 6,
    }
    rows = [dict(topic=topic, partition=p, leader=4, replicas=[4, 5, 6], isr=[4, 5, 6])
            for topic, count in topics.items() for p in range(count)]
    return dict(
        partitions=rows,
        quorum='LeaderId: 1\nMaxFollowerLag: 0\nCurrentVoters: [{"id":1},{"id":2},{"id":3}]\n',
        logs={"brokers": [dict(broker=broker, logDirs=[{
            "logDir": "/var/lib/kafka/data", "error": None,
            "partitions": [dict(partition=f"{r['topic']}-{r['partition']}",
                                offsetLag=0, isFuture=False) for r in rows],
        }]) for broker in [4, 5, 6]]},
        connector={"name": "postgres-customers", "connector": {"state": "RUNNING"},
                   "tasks": [{"id": 0, "state": "RUNNING"}]},
        postgres=dict(fsync="on", synchronous_commit="on", customers=10000,
                      slot_active=True, probe=7),
        processor=dict(ready=True, customers=10000, cdc_probe=7),
    )


class NativeHealth(unittest.TestCase):
    def test_ready_and_ordinary_degraded_snapshots(self):
        good = snapshot()
        self.assertTrue(retained_history.health("all", snapshot=good))
        changes = [
            ("leader", lambda v: v["partitions"][0].update(leader=-1)),
            ("isr", lambda v: v["partitions"][0].update(isr=[4, 5])),
            ("lag", lambda v: v["logs"]["brokers"][0]["logDirs"][0]["partitions"][0].update(offsetLag=-1)),
            ("future", lambda v: v["logs"]["brokers"][0]["logDirs"][0]["partitions"][0].update(isFuture=True)),
            ("connector", lambda v: v["connector"]["connector"].update(state="PAUSED")),
            ("cdc", lambda v: v["processor"].update(cdc_probe=6)),
            ("durability", lambda v: v["postgres"].update(fsync="off")),
            ("log path", lambda v: v["logs"]["brokers"][0]["logDirs"][0].update(logDir="/tmp/foreign")),
        ]
        for name, change in changes:
            value = copy.deepcopy(good)
            change(value)
            with self.subTest(name=name):
                self.assertFalse(retained_history.health("all", snapshot=value))

    def test_missing_partition_topic_or_log_inventory_is_not_ready(self):
        good = snapshot()
        for mode in ["row", "topic", "logs"]:
            value = copy.deepcopy(good)
            if mode == "row":
                value["partitions"].pop()
            elif mode == "topic":
                value["partitions"] = [r for r in value["partitions"] if r["topic"] != "orders"]
            else:
                value["logs"]["brokers"][0]["logDirs"][0]["partitions"].pop()
            with self.subTest(mode=mode):
                self.assertFalse(retained_history.health("all", snapshot=value))

    def test_duplicates_and_malformed_counters_fail_closed(self):
        good = snapshot()
        changes = [
            lambda v: v["partitions"].append(v["partitions"][0]),
            lambda v: v["partitions"][0].update(replicas=[4, 4, 5, 6]),
            lambda v: v["logs"]["brokers"].append(v["logs"]["brokers"][0]),
            lambda v: v["logs"]["brokers"][0]["logDirs"].append(v["logs"]["brokers"][0]["logDirs"][0]),
            lambda v: v["postgres"].update(slot_active="true"),
            lambda v: v["processor"].update(customers=10000.0),
        ]
        for change in changes:
            value = copy.deepcopy(good)
            change(value)
            with self.subTest(change=change), self.assertRaises(RuntimeError):
                retained_history.health("all", snapshot=value)

    def test_quorum_requires_unique_fields_voters_and_real_leader(self):
        quorum = snapshot()["quorum"]
        for changed in [quorum + "LeaderId: -1\n", quorum.replace('{"id":3}', '{"id":2}'),
                        quorum.replace("LeaderId: 1", "LeaderId: +-1"), quorum + "\0invalid"]:
            with self.subTest(changed=changed), self.assertRaises(RuntimeError):
                retained_history.health("quorum", quorum=changed)
        self.assertFalse(retained_history.health("quorum", quorum=quorum.replace("LeaderId: 1", "LeaderId: -1")))

    def test_quorum_rejects_conflicting_duplicate_voter_identity(self):
        quorum = snapshot()["quorum"].replace('{"id":1}', '{"id":4,"id":1}')
        with self.assertRaisesRegex(RuntimeError, "duplicate native voter field"):
            retained_history.health("quorum", quorum=quorum)

    def test_partition_parser_preserves_sets_but_rejects_duplicate_rows(self):
        text = "Topic: orders Partition: 0 Leader: 4 Replicas: 4,5,6 Isr: 4,5,6"
        self.assertEqual(control.partitions(text)[0]["replicas"], {4, 5, 6})
        with self.assertRaises(ValueError):
            control.partitions(text + "\n" + text)

    def test_degraded_partition_stops_collection_before_quorum_or_sql(self):
        with (
            patch.object(lab, "service", return_value={"State": {"Running": True}}),
            patch.object(lab, "cli", return_value="Topic: connect-configs Partition: 0 Leader: 4 Replicas: 4 Isr: 4") as cli,
            patch.object(lab, "sql") as sql,
        ):
            self.assertIsNone(control.native())
        cli.assert_called_once_with("kafka-topics.sh", "--describe")
        sql.assert_not_called()

    def test_connector_outage_does_not_reach_cdc_wait(self):
        value = snapshot()
        value["connector"]["connector"]["state"] = "PAUSED"
        with self.collection(value), patch.object(lab, "wait") as wait:
            self.assertIsNone(control.native())
        wait.assert_not_called()

    def test_sql_null_for_missing_replication_slot_is_pending(self):
        value = snapshot()
        value["postgres"]["slot_active"] = None
        with self.collection(value), patch.object(
            lab, "wait", side_effect=lambda predicate, *args: predicate()
        ):
            self.assertIsNone(control.native())

    def test_configure_preflight_fails_before_infrastructure_changes(self):
        with (
            patch.object(control.order_report, "require_reporter", return_value=("binary", "source")),
            patch.object(retained_history, "require_reporter", side_effect=RuntimeError("stale")),
            patch.object(lifecycle, "start_infrastructure") as start,
        ):
            with self.assertRaisesRegex(RuntimeError, "stale"):
                lifecycle.configure()
        start.assert_not_called()

    def collection(self, value):
        stack = ExitStack()
        self.addCleanup(stack.close)
        states = {name: dict(Id=name, State={"Running": True, "StartedAt": "same"}, Mounts=[])
                  for name in lab.BASE}
        text = "\n".join(f"Topic: {r['topic']} Partition: {r['partition']} Leader: {r['leader']} Replicas: 4,5,6 Isr: 4,5,6" for r in value["partitions"])
        def cli(tool, *args):
            return text if tool == "kafka-topics.sh" else value["quorum"] if tool == "kafka-metadata-quorum.sh" else json.dumps(value["logs"])
        for obj, name, function in [
            (lab, "service", lambda name: states[name]), (lab, "cli", cli),
            (lab, "connect_status", lambda: value["connector"]),
            (lab, "sql", lambda _: json.dumps(value["postgres"])),
            (lab, "processor_status", lambda: value["processor"]),
        ]:
            stack.enter_context(patch.object(obj, name, function))
        return stack

    def test_successful_collection_retains_cdc_barrier_and_snapshot_shape(self):
        value = snapshot()
        with self.collection(value), patch.object(lab, "wait", side_effect=lambda predicate, *args: predicate()) as wait:
            result = control.native()
        self.assertEqual(result["partitions"], value["partitions"])
        self.assertEqual(result["postgres"], value["postgres"])
        self.assertEqual(result["processor"], value["processor"])
        self.assertEqual(wait.call_args.args[1:], ("captured native CDC barrier", 10))


if __name__ == "__main__":
    unittest.main()
