"""Only the declared metadata members may be selected as a fault victim."""

import importlib.util
from pathlib import Path
import sys
from types import ModuleType
import unittest
from unittest.mock import patch

fake = ModuleType("lab")
fake.command = lambda *args: None
fake.owned = lambda *args: None
spec = importlib.util.spec_from_file_location(
    "metadata_under_test", Path(__file__).absolute().parents[1] / "scripts/metadata.py"
)
metadata = importlib.util.module_from_spec(spec)
with patch.dict(sys.modules, {"lab": fake}):
    spec.loader.exec_module(metadata)


def status(primaries):
    return {
        "set": "lab",
        "members": [
            {
                "name": name + ":27017",
                "health": 1,
                "stateStr": "PRIMARY" if name in primaries else "SECONDARY",
            }
            for name in ["mongo1", "mongo2", "mongo3"]
        ],
    }


class MetadataVictim(unittest.TestCase):
    def test_discovers_current_primary_and_no_primary(self):
        self.assertEqual(metadata.primary(status({"mongo2"})), "mongo2")
        self.assertIsNone(metadata.primary(status(set())))

    def test_unknown_members_and_wrong_set_fail_closed(self):
        for key, value in [
            ("set", "foreign"),
            ("members", [{"name": "foreign:27017"}]),
        ]:
            with self.subTest(key=key), self.assertRaises(RuntimeError):
                metadata.primary(dict(status({"mongo1"}), **{key: value}))

    def test_two_primaries_fail_closed(self):
        with self.assertRaisesRegex(RuntimeError, "Multiple"):
            metadata.primary(status({"mongo1", "mongo2"}))
