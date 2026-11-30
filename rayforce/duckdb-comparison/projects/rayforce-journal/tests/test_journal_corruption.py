"""Guard fault location and make sure the integrity oracle rejects wrong bodies."""

import json
import struct
import tempfile
import unittest
from pathlib import Path

from journal_corruption import compare_complete_exports
from write_journal_results import apply_edit, fault_plan

HEADER = struct.Struct("<IBBBBq")


def fixture():
    data = b"RAYJLG1\0" + struct.pack("<q", 1)
    acknowledged = {}
    for identity in range(1, 6):
        row = [identity, 7, 8, 9, 10, 11]
        source = (
            "(insert 'trades (list " + " ".join(f"[{v}]" for v in row) + "))"
        ).encode()
        payload = b"\xf3\0" + struct.pack("<q", len(source)) + source
        data += HEADER.pack(0xCEFADEFA, 3, 0, 0, 1, len(payload)) + payload
        if identity in (1, 3, 5):
            acknowledged[identity] = row
    return data, acknowledged


def history(path, acknowledged):
    with path.open("w") as stream:
        for identity, row in sorted(acknowledged.items()):
            stream.write(
                json.dumps({"kind": "intent", "id": identity, "row": row}) + "\n"
            )
            stream.write(
                json.dumps({"kind": "write", "status": "ok", "id": identity}) + "\n"
            )
    return path


class InteriorFaultGuards(unittest.TestCase):
    def test_only_acknowledged_middle_insert_and_one_payload_byte_change(self):
        data, acknowledged = fixture()
        with tempfile.TemporaryDirectory() as temporary:
            witness = history(Path(temporary).resolve() / "history.jsonl", acknowledged)
            plan = fault_plan(data, witness)
        selected = plan["selected"]
        self.assertEqual(selected["row"][0], 3)
        self.assertEqual(selected["total_frames"], 5)
        for mode in ("invalid-type", "valid-literal"):
            fault = plan["edits"][mode]
            changed = apply_edit(data, fault)
            self.assertEqual(len(changed), len(data))
            self.assertEqual(sum(a != b for a, b in zip(data, changed, strict=True)), 1)
            self.assertEqual(changed[fault["offset"]], fault["new_byte"])
            self.assertEqual(
                changed[selected["offset"] : selected["payload_offset"]],
                data[selected["offset"] : selected["payload_offset"]],
            )
            if mode == "valid-literal":
                self.assertEqual(fault["bits_changed"], 1)
                self.assertEqual(fault["expected_mutated_row"], [3, 7, 8, 9, 10, 10])
            with self.assertRaisesRegex(RuntimeError, "do not match"):
                apply_edit(changed, fault)

    def test_unknown_framing_and_insufficient_acknowledged_rows_fail_closed(self):
        data, acknowledged = fixture()
        with tempfile.TemporaryDirectory() as temporary:
            witness = history(Path(temporary).resolve() / "history.jsonl", acknowledged)
            for broken in (
                b"wrong-preamble",
                data[:-1],
                data + b"x",
                data[:20] + b"\x04" + data[21:],
            ):
                with self.subTest(broken=broken[:25]), self.assertRaises(ValueError):
                    fault_plan(broken, witness)
            history(witness, {1: acknowledged[1]})
            with self.assertRaisesRegex(ValueError, "at least three"):
                fault_plan(data, witness)

    def test_duplicate_or_unbound_acknowledgements_reject_fault_selection(self):
        data, acknowledged = fixture()
        with tempfile.TemporaryDirectory() as temporary:
            witness = history(Path(temporary).resolve() / "history.jsonl", acknowledged)
            for record, diagnostic in (
                (
                    '{"kind":"write","status":"fail","status":"ok","id":1}\n',
                    "duplicate key",
                ),
                ('{"kind":"write","status":"ok","id":1}\n', "duplicate or unbound"),
                ('{"kind":"write","status":"ok","id":42}\n', "duplicate or unbound"),
            ):
                with self.subTest(record=record):
                    history(witness, acknowledged)
                    with witness.open("a") as stream:
                        stream.write(record)
                    with self.assertRaisesRegex(ValueError, diagnostic):
                        fault_plan(data, witness)

    def test_repeated_acknowledged_frame_rejects_the_fault_plan(self):
        data, acknowledged = fixture()
        first_length = HEADER.unpack_from(data, 16)[-1]
        first_frame = data[16 : 16 + HEADER.size + first_length]
        with tempfile.TemporaryDirectory() as temporary:
            witness = history(Path(temporary).resolve() / "history.jsonl", acknowledged)
            with self.assertRaisesRegex(ValueError, "duplicate acknowledged trade"):
                fault_plan(data + first_frame, witness)

    def test_full_export_comparison_catches_body_and_id_errors(self):
        header = "id,customer,symbol,day,qty,price\n"
        with tempfile.TemporaryDirectory() as directory:
            good, bad = Path(directory) / "good.csv", Path(directory) / "bad.csv"
            good.write_text(header + "3,7,8,9,10,11\n")
            bad.write_text(header + "3,7,8,9,10,10\n")
            result = compare_complete_exports(good, bad)
            self.assertEqual(result["wrong_bodies"], 1)
            self.assertEqual(result["samples"][0]["actual"][-1], 10)
            for body in (header, header + "4,7,8,9,10,11\n"):
                bad.write_text(body)
                with self.assertRaises(RuntimeError):
                    compare_complete_exports(good, bad)


if __name__ == "__main__":
    unittest.main()
