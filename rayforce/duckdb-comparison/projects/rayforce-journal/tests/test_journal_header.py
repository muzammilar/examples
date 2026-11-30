"""Keep the interior-fault location and unsafe-recovery oracle honest."""

import tempfile
from pathlib import Path
import unittest

from journal_header import compare_prefix_restore
from test_journal_corruption import fixture, history
from write_journal_results import apply_edit, fault_plan


class HeaderFaultGuards(unittest.TestCase):
    def test_single_header_bit_changes_no_payload_or_suffix(self):
        data, acknowledged = fixture()
        with tempfile.TemporaryDirectory() as temporary:
            witness = history(Path(temporary).resolve() / "history.jsonl", acknowledged)
            plan = fault_plan(data, witness)
            selected = plan["selected"]
            for mode in ("magic", "version"):
                with self.subTest(mode=mode):
                    fault = plan["edits"][mode]
                    changed = apply_edit(data, fault)
                    self.assertEqual(len(changed), len(data))
                    self.assertEqual(
                        sum(a != b for a, b in zip(data, changed, strict=True)), 1
                    )
                    self.assertEqual(
                        (fault["old_byte"] ^ fault["new_byte"]).bit_count(), 1
                    )
                    self.assertEqual(
                        changed[selected["payload_offset"] :],
                        data[selected["payload_offset"] :],
                    )
                    with self.assertRaisesRegex(ValueError, "unsupported pinned frame"):
                        fault_plan(changed, witness)
        self.assertEqual(plan["suffix_acknowledged_ids"], [3, 5])

    def test_loss_oracle_rejects_wrong_bodies_and_unpredicted_missing_rows(self):
        with tempfile.TemporaryDirectory() as directory:
            good, cut = Path(directory) / "good.csv", Path(directory) / "cut.csv"
            good.write_text("id,price\n1,10\n2,20\n3,30\n")
            cut.write_text("id,price\n1,10\n")
            result = compare_prefix_restore(good, cut, {2, 3})
            self.assertEqual(result["acknowledged_loss"], 2)
            self.assertEqual(result["surviving_bodies_verified"], 1)
            for body in ("id,price\n1,11\n", "id,price\n", "id,price\n1,10\n2,20\n"):
                cut.write_text(body)
                with self.assertRaises(RuntimeError):
                    compare_prefix_restore(good, cut, {2, 3})


if __name__ == "__main__":
    unittest.main()
