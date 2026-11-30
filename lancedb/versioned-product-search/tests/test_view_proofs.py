"""Offline adversarial SDK export controls; no LanceDB or network needed."""

import gzip
import hashlib
import json
import os
import shutil
from types import SimpleNamespace
from pathlib import Path
import tempfile
import unittest
from unittest.mock import patch

import view_proofs


class CatalogViewControls(unittest.TestCase):
    def setUp(self):
        pin = patch.object(view_proofs, "_PIN", None)
        pin.start()
        self.addCleanup(pin.stop)
        self.temporary = tempfile.TemporaryDirectory()
        self.addCleanup(self.temporary.cleanup)
        self.root = Path(self.temporary.name).resolve()
        self.rows = [
            {
                "id": "0",
                "version": 0,
                "vector_sha256": "a" * 64,
                "name": 'café 😀\u007f\nquoted"',
                "tenant": 1,
            }
        ]
        self.report = {"scope": "views-of-one-shared-catalog", "views": {}}
        for host in ("writer", "reader1"):
            self.export(host)

    def export(self, host, rows=None, raw=None):
        path = self.root / (host + ".gz")
        if raw is None:
            # Deliberately noncanonical spacing/order must normalize exactly.
            raw = gzip.compress(
                "".join(
                    json.dumps(row, ensure_ascii=False) + "\n"
                    for row in (self.rows if rows is None else rows)
                ).encode()
            )
        path.write_bytes(raw)
        self.report["views"][host] = {
            "rows": len(self.rows),
            "vector_coordinates": len(self.rows) * 384,
            "raw": path.name,
            "raw_sha256": hashlib.sha256(raw).hexdigest(),
        }

    def audit(self):
        return view_proofs.audit_views(
            self.report, self.root, ["writer", "reader1"], len(self.rows)
        )

    def witness(self, events):
        path = self.root / "cases/first/writer.jsonl"
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text("".join(json.dumps(event) + "\n" for event in events))
        return path

    def test_canonical_unicode_and_integer_hash_matches_python(self):
        expected = hashlib.sha256(
            (
                json.dumps(self.rows[0], sort_keys=True, separators=(",", ":")) + "\n"
            ).encode()
        ).hexdigest()
        self.assertEqual(self.audit()["views"]["writer"]["logical_sha256"], expected)

    def test_ack_floor_is_exact_above_double_integer_precision(self):
        version = 2**53 + 3
        self.rows[0]["version"] = version
        for host in self.report["views"]:
            self.export(host)
        self.witness([{"stage": "ack", "rows": [{"id": "0", "version": version}]}])
        self.assertEqual(
            self.audit()["views"]["writer"]["visible_latest_nonack_versions"], 0
        )
        self.witness([{"stage": "ack", "rows": [{"id": "0", "version": version + 1}]}])
        with self.assertRaisesRegex(ValueError, "acknowledged version"):
            self.audit()

    def test_visible_ambiguous_version_does_not_become_an_ack(self):
        self.rows[0]["version"] = 3
        for host in self.report["views"]:
            self.export(host)
        self.witness(
            [
                {"stage": "ack", "rows": [{"id": "0", "version": 1}]},
                {"stage": "ambiguous", "rows": [{"id": "0", "version": 3}]},
            ]
        )
        self.assertEqual(
            self.audit()["views"]["writer"]["visible_latest_nonack_versions"], 1
        )

    def test_bad_members_raw_hash_and_order_reject(self):
        for changes in (
            {"scope": "replicas"},
            {"views": {"writer": self.report["views"]["writer"]}},
        ):
            with patch.dict(self.report, changes):
                with self.assertRaises(ValueError):
                    self.audit()
        self.report["views"]["writer"]["raw_sha256"] = "0" * 64
        with self.assertRaisesRegex(ValueError, "bytes changed"):
            self.audit()
        self.export("writer", [self.rows[0] | {"id": "1"}])
        with self.assertRaisesRegex(ValueError, "reordered"):
            self.audit()

    def test_complete_gzip_members_accept_and_damage_rejects(self):
        body = json.dumps(self.rows[0]).encode()
        joined = gzip.compress(body[:20]) + gzip.compress(body[20:] + b"\n")
        for host in self.report["views"]:
            self.export(host, raw=joined)
        self.audit()
        for raw in (joined[:-1], joined + b"garbage", b"not gzip\n"):
            self.export("writer", raw=raw)
            with self.assertRaises(ValueError):
                self.audit()

    def test_zero_padding_preserves_python_gzip_framing_and_raw_hash(self):
        body = json.dumps(self.rows[0]).encode() + b"\n"
        member = gzip.compress(body)
        for padding in (16, 65536 + 16):
            padded = member + b"\0" * padding
            self.assertEqual(gzip.decompress(padded), body)
            for host in self.report["views"]:
                self.export(host, raw=padded)
            self.audit()
        split = gzip.compress(body[:20]) + b"\0" * 16 + gzip.compress(body[20:])
        self.assertEqual(gzip.decompress(split), body)
        for host in self.report["views"]:
            self.export(host, raw=split)
        self.audit()
        self.report["views"]["writer"]["raw_sha256"] = hashlib.sha256(
            member
        ).hexdigest()
        with self.assertRaisesRegex(ValueError, "bytes changed"):
            self.audit()
        corrupt = bytearray(member)
        corrupt[-8] ^= 1
        for damaged in (member + b"\0" * 16 + b"garbage", bytes(corrupt) + b"\0" * 16):
            with self.assertRaises((OSError, EOFError)):
                gzip.decompress(damaged)
            self.export("writer", raw=damaged)
            with self.assertRaisesRegex(ValueError, "corrupt gzip"):
                self.audit()

    def test_torn_journal_unsafe_paths_and_linked_files_reject(self):
        path = self.witness([{"stage": "ack", "rows": []}])
        path.write_text('{"stage":"ack"')
        with self.assertRaisesRegex(ValueError, "incomplete"):
            self.audit()
        path.unlink()
        self.report["views"]["writer"]["raw"] = "../escape.gz"
        with self.assertRaisesRegex(ValueError, "unsafe"):
            self.audit()
        self.export("writer")
        self.report["views"]["writer"]["raw"] = "writer.gz\0ignored"
        with self.assertRaisesRegex(ValueError, "NUL"):
            self.audit()
        self.export("writer")
        path = self.root / "writer.gz"
        path.unlink()
        path.symlink_to(self.root / "reader1.gz")
        with self.assertRaisesRegex(ValueError, "linked"):
            self.audit()

    def test_linked_history_parent_and_incomplete_export_lines_reject(self):
        cases = self.root / "cases"
        cases.symlink_to(self.root / "missing-cases", target_is_directory=True)
        with self.assertRaisesRegex(ValueError, "linked"):
            self.audit()
        cases.unlink()
        self.export("writer", raw=gzip.compress(json.dumps(self.rows[0]).encode()))
        with self.assertRaisesRegex(ValueError, "incomplete"):
            self.audit()

    def test_oversized_rows_and_duplicate_json_fields_reject(self):
        self.export("writer", [self.rows[0] | {"large": "x" * view_proofs.LIMIT}])
        with self.assertRaisesRegex(ValueError, "oversized"):
            self.audit()
        row = '{"id":"0","version":0,"version":1,"vector_sha256":"' + "a" * 64 + '"}\n'
        self.export("writer", raw=gzip.compress(row.encode()))
        with self.assertRaisesRegex(ValueError, "duplicate"):
            self.audit()

    def test_link_parent_traversal_is_rejected_before_root_normalization(self):
        foreign = self.root / "foreign"
        (foreign / "child").mkdir(parents=True)
        for host in self.report["views"]:
            shutil.copyfile(self.root / (host + ".gz"), foreign / (host + ".gz"))
        witness = foreign / "cases/previous/writer.jsonl"
        witness.parent.mkdir(parents=True)
        witness.write_text(
            json.dumps({"stage": "ack", "rows": [{"id": "0", "version": 1}]}) + "\n"
        )
        (self.root / "link").symlink_to(foreign / "child", target_is_directory=True)
        selected = self.root / "link" / ".."
        self.assertEqual(selected.resolve(), foreign)
        with self.assertRaisesRegex(ValueError, "normalized absolute"):
            view_proofs.audit_views(self.report, selected, ["writer", "reader1"], 1)

    def test_noninteger_or_overflowing_versions_fail_closed(self):
        for version in (True, 1.0, -1, 2**64):
            self.export("writer", [self.rows[0] | {"version": version}])
            with self.assertRaises(ValueError):
                self.audit()

    def test_floating_extra_fields_are_explicitly_unsupported(self):
        self.export("writer", [self.rows[0] | {"unknown_float": 1e-6}])
        with self.assertRaisesRegex(ValueError, "outside the SDK export schema"):
            self.audit()

    def test_edited_source_with_older_mtime_cannot_use_old_binary(self):
        checkout = self.root / "checker"
        source = checkout / "catalog-view-audit"
        source.mkdir(parents=True)
        for name in view_proofs.SOURCES:
            shutil.copyfile(
                view_proofs.ROOT / "catalog-view-audit" / name, source / name
            )
        binary = checkout / ".build/catalog-view-audit/lancedb-view-audit"
        binary.parent.mkdir(parents=True)
        shutil.copy2(view_proofs.BINARY, binary)
        main = source / "main.cpp"
        main.write_bytes(main.read_bytes() + b"\n")
        os.utime(main, (1, 1))
        with patch.object(view_proofs, "ROOT", checkout), patch.object(
            view_proofs, "BINARY", binary
        ):
            with self.assertRaisesRegex(ValueError, "stale catalog verifier"):
                self.audit()

    def test_failed_or_invalid_native_output_cannot_be_published(self):
        source, _ = view_proofs.identity()
        for response in (
            SimpleNamespace(returncode=2, stderr="refused", stdout=""),
            SimpleNamespace(returncode=0, stderr="", stdout="true"),
            SimpleNamespace(returncode=0, stderr="", stdout="{}"),
            SimpleNamespace(returncode=0, stderr="", stdout="{broken"),
        ):
            with patch.object(
                view_proofs.subprocess, "check_output", return_value=source
            ), patch.object(view_proofs.subprocess, "run", return_value=response):
                with self.assertRaises(ValueError):
                    self.audit()

    def test_changed_binary_cannot_pass_preflight(self):
        identity = view_proofs.identity()
        with patch.object(
            view_proofs, "identity", side_effect=[identity, ("changed", "changed")]
        ):
            with self.assertRaisesRegex(ValueError, "stale"):
                self.audit()


if __name__ == "__main__":
    unittest.main()
