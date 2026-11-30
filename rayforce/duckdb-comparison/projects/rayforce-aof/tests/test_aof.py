"""Guard corruption fixtures and prove the external oracle rejects loss/wrong bodies."""

import tempfile
import hashlib
import json
from pathlib import Path
import unittest
import zlib

import aof_segments
import publish_aof_segments
from publish_aof import verify_fault_outcomes
from aof import (
    COMMIT_LENGTH,
    COMMIT_MAGIC,
    HEADER,
    edited_segment,
    fault_plan,
    native_status,
    payload,
    scan_proof,
)


def fixture():
    data = bytearray()
    for identity in range(300):
        body = payload(identity, 64)
        length = HEADER.pack(len(body), 0)[:4]
        data += HEADER.pack(len(body), zlib.crc32(length + body)) + body
        if (identity + 1) % 100 == 0:
            data += HEADER.pack(COMMIT_LENGTH, COMMIT_MAGIC)
    return bytes(data)


class AofGuards(unittest.TestCase):
    def test_fixture_requires_correct_crcs_and_complete_committed_records(self):
        data = fixture()
        plan = fault_plan(data)
        self.assertEqual(plan["length"]["offset"], 150 * 72 + 8)
        self.assertEqual(plan["payload"]["offset"], 151 * 72 + 7)
        self.assertEqual(plan["middle-commit"]["offset"], 200 * 72 + 8 + 4)
        self.assertEqual(plan["last-commit"]["offset"], 300 * 72 + 16 + 4)
        for bad in (data[:-1], data[:-8], b"wrong", bytes([data[0] ^ 1]) + data[1:]):
            with self.subTest(bytes=len(bad)), self.assertRaises(ValueError):
                fault_plan(bad)

    def test_faults_change_only_the_declared_single_bit_or_known_trailer(self):
        data = fixture()
        for name, detail in fault_plan(data).items():
            changed = edited_segment(data, detail)
            if name == "uncommitted-trailer":
                self.assertEqual(changed, data + b"\x01\x02\x03")
            else:
                self.assertEqual(len(changed), len(data))
                self.assertEqual(
                    sum(a != b for a, b in zip(data, changed, strict=True)), 1
                )
                self.assertEqual(
                    (detail["old_byte"] ^ detail["new_byte"]).bit_count(), 1
                )

    def test_full_body_oracle_separates_missing_wrong_and_duplicate_ids(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory).resolve()
            path = root / "scan.tsv"
            witness = root / "witness.json"
            witness.write_text(
                json.dumps(
                    {
                        "acknowledged_prefix": 3,
                        "bytes_per_payload": 64,
                        "payload_sha256_by_lsn": [
                            hashlib.sha256(payload(i, 64)).hexdigest() for i in range(3)
                        ],
                    }
                )
            )
            path.write_bytes(b"0\t" + payload(0, 64) + b"\n1\t" + b"wrong\n")
            proof = scan_proof(path, 3, 64, witness)
            self.assertEqual(proof["missing_ids"], [2])
            self.assertEqual(proof["wrong_ids"], [1])
            self.assertEqual(proof["bodies_verified"], 1)
            with path.open("ab") as stream:
                stream.write(b"0\t" + payload(0, 64) + b"\n")
            with self.assertRaises(RuntimeError):
                scan_proof(path, 3, 64, witness)

    def test_oracle_uses_saved_witness_and_rejects_mismatched_metadata(self):
        with tempfile.TemporaryDirectory() as directory:
            path, witness = (
                Path(directory).resolve() / "scan.tsv",
                Path(directory).resolve() / "witness.json",
            )
            path.write_bytes(b"0\t" + payload(0, 64) + b"\n")
            saved = {
                "acknowledged_prefix": 1,
                "bytes_per_payload": 64,
                "payload_sha256_by_lsn": [hashlib.sha256(payload(99, 64)).hexdigest()],
            }
            witness.write_text(json.dumps(saved))
            self.assertEqual(scan_proof(path, 1, 64, witness)["wrong_ids"], [0])
            saved["acknowledged_prefix"] = 2
            witness.write_text(json.dumps(saved))
            with self.assertRaises(RuntimeError):
                scan_proof(path, 1, 64, witness)

    def test_torn_export_and_witness_suffix_fail(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory).resolve()
            path, witness = root / "scan.tsv", root / "witness.json"
            body = payload(0, 64)
            proof = json.dumps(
                {
                    "acknowledged_prefix": 1,
                    "bytes_per_payload": 64,
                    "payload_sha256_by_lsn": [hashlib.sha256(body).hexdigest()],
                }
            ).encode()
            path.write_bytes(b"0\t" + body)
            witness.write_bytes(proof)
            with self.assertRaisesRegex(RuntimeError, "incomplete"):
                scan_proof(path, 1, 64, witness)
            path.write_bytes(b"0\t" + body + b"\n")
            witness.write_bytes(proof + b"\0trailing")
            with self.assertRaisesRegex(RuntimeError, "NUL"):
                scan_proof(path, 1, 64, witness)
            witness.write_bytes(b'{"acknowledged_prefix":999,' + proof[1:])
            with self.assertRaisesRegex(RuntimeError, "duplicate key"):
                scan_proof(path, 1, 64, witness)
            witness.write_bytes(proof)
            (root / "alias").symlink_to(root, target_is_directory=True)
            with self.assertRaisesRegex(RuntimeError, "linked AOF evidence ancestry"):
                scan_proof(root / "alias" / path.name, 1, 64, witness)

    def test_commit_markers_must_each_cover_a_new_group(self):
        data = fixture()
        marker = HEADER.pack(COMMIT_LENGTH, COMMIT_MAGIC)
        with self.assertRaisesRegex(ValueError, "no new records"):
            fault_plan(data.replace(marker, b"") + marker * 3)

    def test_native_outcome_requires_exactly_one_complete_row(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory).resolve()
            path = root / "native.log"
            path.write_text("ACK\t100\nOPEN\t10\t-1\n")
            self.assertEqual(native_status(root, "open"), [10, -1])
            for text in ("OPEN\t0\n", "OPEN\t0\t100", "OPEN\t0\t100\nOPEN\t0\t100\n"):
                path.write_text(text)
                with self.subTest(text=text), self.assertRaises(RuntimeError):
                    native_status(root, "open")

    def test_publication_rejects_a_missing_success_proof(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory).resolve()
            case = root / "length"
            for mode in ("open", "scan", "scan-after-open"):
                stage = case / mode
                (stage / "state").mkdir(parents=True)
                text = "OPEN\t0\t1\n" if mode == "open" else "SCAN\t0\t1\t1\n"
                (stage / "native.log").write_text(text)
                (stage / "state/aof-export.tsv").write_bytes(
                    b"0\t" + payload(0, 64) + b"\n"
                )
            witness = root / "witness.json"
            witness.write_text(
                json.dumps(
                    {
                        "acknowledged_prefix": 2,
                        "bytes_per_payload": 64,
                        "payload_sha256_by_lsn": [
                            hashlib.sha256(payload(lsn, 64)).hexdigest()
                            for lsn in range(2)
                        ],
                    }
                )
            )
            proof = scan_proof(case / "scan/state/aof-export.tsv", 2, 64, witness)
            observations = {
                mode: {
                    "native_status": status,
                    "exit_code": 0,
                    "files_changed": False,
                    "proof": proof,
                }
                for mode, status in {"open": [0, 1], "scan": [0, 1, 1]}.items()
            }
            record = {"observations": observations, "damaged_files": {}}
            jobs = {
                f"length/{mode}": {"exit_code": 0}
                for mode in ("open", "scan", "scan-after-open")
            }
            self.assertTrue(verify_fault_outcomes(case, record, jobs, witness, 2, 64))
            del observations["open"]["proof"]
            with self.assertRaisesRegex(RuntimeError, "export differs"):
                verify_fault_outcomes(case, record, jobs, witness, 2, 64)
            del observations["open"]
            with self.assertRaisesRegex(RuntimeError, "both native fault outcomes"):
                verify_fault_outcomes(case, record, jobs, witness, 2, 64)

    def test_tail_loss_requires_exact_missing_sequence(self):
        proof = {
            "acknowledged": 5,
            "bodies_verified": 3,
            "missing_acknowledged": 2,
            "missing_ids": [3, 4],
            "wrong_bodies": 0,
            "wrong_ids": [],
            "duplicate_ids": 0,
        }
        aof_segments.require_tail_loss(proof, 3, 5)
        with self.assertRaisesRegex(RuntimeError, "tail-loss"):
            aof_segments.require_tail_loss({**proof, "missing_ids": [2, 4]}, 3, 5)
        with self.assertRaisesRegex(RuntimeError, "incomplete/corrupt"):
            aof_segments.require_complete(proof)

    def test_segment_inventory_rejects_unrecognized_and_linked_files(self):
        with tempfile.TemporaryDirectory() as temp:
            directory = Path(temp).resolve()
            for lsn in (0, 3, 6):
                (directory / f"{lsn:020d}.aof").write_bytes(b"record")
            inventory = aof_segments.segment_inventory(directory, 7)
            self.assertEqual(inventory["tail_first_lsn"], 6)
            self.assertEqual(inventory["files"]["00000000000000000000.aof"]["bytes"], 6)
            malformed = directory / ".aof"
            malformed.touch()
            with self.assertRaisesRegex(RuntimeError, "segment filename"):
                aof_segments.segment_files(directory)
            malformed.unlink()
            (directory / "00000000000000000007.aof").symlink_to(
                directory / "00000000000000000000.aof"
            )
            with self.assertRaisesRegex(RuntimeError, "linked AOF"):
                aof_segments.segment_files(directory)

    def test_sealed_crc_scan_cannot_mask_an_edit_to_another_segment(self):
        names = [f"{lsn:020d}.aof" for lsn in (0, 3, 6)]
        original = {name: {"bytes": 100, "sha256": "a" * 64} for name in names}
        changed = {"bytes": 100, "sha256": "b" * 64}
        request = {
            "fault": "sealed-crc",
            "mode": "scan",
            "rows": 9,
            "status": [10, -1, 3],
            "exit_code": 2,
            "original": original,
        }
        before = {**original, names[1]: changed}
        report = aof_segments.segment_evidence(
            "outcome", **request, before=before, after=before
        )
        self.assertFalse(report["files_changed"])
        with self.assertRaisesRegex(RuntimeError, "sealed committed CRC"):
            aof_segments.segment_evidence(
                "outcome",
                **(request | {"status": [10, -1, 0]}),
                before=before,
                after=before,
            )
        before[names[0]] = changed
        with self.assertRaisesRegex(RuntimeError, "unexpected segment files"):
            aof_segments.segment_evidence(
                "outcome", **request, before=before, after=before
            )

    def test_publisher_refuses_an_incomplete_native_job_inventory(self):
        with tempfile.TemporaryDirectory() as temp:
            root = Path(temp)
            with self.assertRaisesRegex(RuntimeError, "job inventory"):
                publish_aof_segments.verify_observations(
                    root,
                    {"native_jobs": {"seed": {"exit_code": 0}}},
                    root / "witness.json",
                    1200,
                    64,
                )


if __name__ == "__main__":
    unittest.main()
