import unittest

from completion import require_complete_writer


class CompletionGate(unittest.TestCase):
    def test_durable_partial_set_cannot_qualify_the_full_corpus(self):
        fixture = {"rows": 100, "payload_bytes": 1024}
        for acknowledged in [0, 1, 99, 101]:
            with self.subTest(acknowledged=acknowledged), self.assertRaises(
                RuntimeError
            ):
                require_complete_writer(fixture, {"acknowledged_keys": acknowledged})
        require_complete_writer(fixture, {"acknowledged_keys": 100})
