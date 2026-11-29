import unittest

from completion import require_complete_writer


class CompletionGate(unittest.TestCase):
    def test_partial_or_ambiguous_writes_cannot_qualify_the_full_corpus(self):
        fixture = {"objects": 10, "payload_bytes": 1024}
        complete = {"attempted": 10, "acknowledged": 10, "ambiguous": 0}
        for changed in [
            {"attempted": 1, "acknowledged": 1},
            {"acknowledged": 9},
            {"ambiguous": 1},
        ]:
            with self.subTest(changed=changed), self.assertRaises(RuntimeError):
                require_complete_writer(fixture, complete | changed)
        require_complete_writer(fixture, complete)
