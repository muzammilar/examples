import unittest

from checkpoint_probe import parse_checkpoints


def record(partition, upstream=10, downstream=12, group="dr-test", topic="orders-123"):
    return (
        f"Checkpoint{{consumerGroupId={group}, topicPartition={topic}-{partition}, "
        f"upstreamOffset={upstream}, downstreamOffset={downstream}, metadata=}}"
    )


class CheckpointTests(unittest.TestCase):
    def test_uses_latest_native_record_per_partition(self):
        body = "\n".join([record(p) for p in range(6)] + [record(2, 20, 25)])
        self.assertEqual(parse_checkpoints(body, "dr-test", "orders-123")[2], (20, 25))

    def test_does_not_mix_groups_or_prefixed_topics(self):
        body = "\n".join(
            [record(p) for p in range(5)]
            + [record(5, group="dr-other"), record(5, topic="east.orders-123")]
        )
        with self.assertRaises(ValueError):
            parse_checkpoints(body, "dr-test", "orders-123")

    def test_rejects_malformed_and_unknown_partition(self):
        valid = "\n".join(record(p) for p in range(6))
        for body in [
            valid + "\nnot a checkpoint",
            valid + "\n" + record(6),
            valid.replace("upstreamOffset=10", "upstreamOffset=-1"),
        ]:
            with self.assertRaises(ValueError):
                parse_checkpoints(body, "dr-test", "orders-123")

    def test_idle_timeout_is_the_only_accepted_logged_error(self):
        body = "\n".join(record(p) for p in range(6))
        idle = (
            "[2026-11-19 14:38:25,970] ERROR Error processing message, "
            "terminating consumer process:  (org.apache.kafka.tools.consumer.ConsoleConsumer)\n"
            "org.apache.kafka.common.errors.TimeoutException\n"
        )
        offsets = parse_checkpoints(body, "dr-test", "orders-123", diagnostics=idle)
        self.assertEqual(len(offsets), 6)
        self.assertEqual(
            parse_checkpoints(
                body.replace("\n", "\r\n"),
                "dr-test",
                "orders-123",
                diagnostics=idle.replace("\n", "\r\n"),
            ),
            offsets,
        )
        with self.assertRaisesRegex(ValueError, "logged an unexpected error"):
            parse_checkpoints(
                body, "dr-test", "orders-123", diagnostics=idle + "ERROR broker lost\n"
            )
        wrong_cause = idle.replace("TimeoutException", "TopicAuthorizationException")
        with self.assertRaisesRegex(ValueError, "logged an unexpected error"):
            parse_checkpoints(
                body,
                "dr-test",
                "orders-123",
                diagnostics=(
                    "WARN unrelated org.apache.kafka.common.errors.TimeoutException\n"
                    + wrong_cause
                ),
            )

if __name__ == "__main__":
    unittest.main()
