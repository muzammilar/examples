"""Check the exact offset cut before treating the source as reconciled."""

import copy
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest
from unittest.mock import patch

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "scripts"))
import correctness
from correctness_evidence import BINARY, CorrectnessEvidence

CUSTOMERS = "cdc.public.customers"
ORDERS = "cdc.public.orders"
CUSTOMER_GROUP = "postgres-handoff-customers"
ORDER_GROUP = "postgres-handoff-orders"
ENDS = {
    CUSTOMERS: f"{CUSTOMERS}:0:5\n",
    ORDERS: "".join(f"{ORDERS}:{part}:{10 + part}\n" for part in range(4)),
}
POSITIONS = [{"topic": CUSTOMERS, "partition": 0, "end": 5}] + [
    {"topic": ORDERS, "partition": part, "end": 10 + part} for part in range(4)
]
HISTORY = [dict(row, positions=str(row["end"])) for row in POSITIONS]
GROUPS = {
    CUSTOMER_GROUP: f"{CUSTOMER_GROUP} {CUSTOMERS} 0 5 5 0 - - -\n",
    ORDER_GROUP: "".join(
        f"{ORDER_GROUP} {ORDERS} {part} {10 + part} {10 + part} 0 - - -\n"
        for part in range(4)
    ),
}


@unittest.skipUnless(os.getenv("CDC_CHECK_OFFSET_EVIDENCE") == "1", "build offset tool")
class OffsetFence(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.native = CorrectnessEvidence()

    def test_complete_cut_is_independent_of_row_order(self):
        self.assertEqual(
            self.native.check("groups", ends=ENDS, groups=GROUPS),
            {"positions": POSITIONS},
        )
        self.assertIs(
            self.native.check("history", ends=ENDS, history=HISTORY[::-1]), True
        )

    def test_invalid_broker_rosters(self):
        for bad_orders in (
            "",
            "\n".join(ENDS[ORDERS].splitlines()[:3]),
            ENDS[ORDERS] + f"{ORDERS}:0:10\n",
            ENDS[ORDERS].replace(ORDERS, CUSTOMERS),
            ENDS[ORDERS].replace(":3:13", ":4:13"),
            ENDS[ORDERS].replace(":3:13", ":3:-1"),
            ENDS[ORDERS].replace(":3:13", ":3:9223372036854775808"),
            ENDS[ORDERS].replace(":3:13", ":3:18446744073709551616"),
        ):
            with self.subTest(orders=bad_orders), self.assertRaises(ValueError):
                self.native.check("ends", ends={**ENDS, ORDERS: bad_orders})

    def test_incomplete_clickhouse_history_keeps_polling(self):
        self.assertIs(
            self.native.check("history", ends=ENDS, history=HISTORY[:-1]), False
        )
        short = copy.deepcopy(HISTORY)
        short[0]["positions"] = "4"
        self.assertIs(self.native.check("history", ends=ENDS, history=short), False)

    def test_invalid_clickhouse_history_refuses_duplicates_and_bad_types(self):
        for rows in (
            HISTORY + [HISTORY[0]],
            HISTORY + [dict(HISTORY[0], topic="outside")],
            [dict(HISTORY[0], partition=-1)],
            [dict(HISTORY[0], positions=5.0)],
            [dict(HISTORY[0], positions=True)],
        ):
            with self.subTest(rows=rows), self.assertRaises(ValueError):
                self.native.check("history", ends=ENDS, history=rows)

    def test_zero_reported_lag_needs_every_partition_at_the_broker_cut(self):
        for bad_groups in (
            "",
            "\n".join(GROUPS[ORDER_GROUP].splitlines()[:3]),
            GROUPS[ORDER_GROUP] + GROUPS[ORDER_GROUP].splitlines()[0] + "\n",
            GROUPS[ORDER_GROUP].replace(" 3 13 13 ", " 3 12 12 "),
            GROUPS[ORDER_GROUP].replace(" 3 13 13 ", " 3 14 14 "),
            GROUPS[ORDER_GROUP].replace(
                " 3 13 13 ", " 3 9223372036854775808 9223372036854775808 "
            ),
            GROUPS[ORDER_GROUP].replace(" 3 13 13 ", " 3 12 13 "),
            GROUPS[ORDER_GROUP].replace(ORDERS, CUSTOMERS),
        ):
            with self.subTest(groups=bad_groups), self.assertRaises(ValueError):
                self.native.check(
                    "groups", ends=ENDS, groups={**GROUPS, ORDER_GROUP: bad_groups}
                )

    def test_process_refuses_null_trailing_bytes_and_oversized_request(self):
        valid = json.dumps({"ends": ENDS, "groups": GROUPS}).encode()
        for invalid in (
            valid + b"\0trailing",
            valid + b" trailing",
            valid + b" " * (64 * 1024),
        ):
            with self.subTest(size=len(invalid)):
                result = subprocess.run(
                    [BINARY, "groups"],
                    input=invalid,
                    capture_output=True,
                    timeout=10,
                    env={},
                )
                self.assertNotEqual(result.returncode, 0)
                self.assertFalse(result.stdout)

    def test_live_entry_point_never_publishes_on_partial_group(self):
        for groups in (
            {**GROUPS, ORDER_GROUP: GROUPS[ORDER_GROUP].splitlines()[0]},
            GROUPS,
        ):
            with (
                tempfile.TemporaryDirectory() as scratch,
                patch.object(
                    correctness,
                    "kafka",
                    side_effect=lambda *args: (ENDS if "--topic" in args else groups)[
                        args[-3] if "--topic" in args else args[-1]
                    ],
                ),
                patch.object(correctness, "sql", return_value=HISTORY),
            ):
                path = Path(scratch)
                if groups != GROUPS:
                    with self.assertRaisesRegex(ValueError, "exact broker fence"):
                        correctness.offset_fence(path)
                    self.assertFalse((path / "input-fence.json").exists())
                else:
                    correctness.offset_fence(path)
                    self.assertEqual(
                        json.loads((path / "input-fence.json").read_text()),
                        {"positions": POSITIONS},
                    )
                self.assertEqual(
                    json.loads((path / "clickhouse-positions.json").read_text()),
                    HISTORY,
                )
