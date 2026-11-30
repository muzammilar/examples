"""Use the example's local checker for captured WAL and upload observations."""

import hashlib
import json
import os
from pathlib import Path
import subprocess


BINARY = (
    Path(__file__).absolute().parents[1]
    / ".build/storage-evidence/debug/neon-storage-evidence"
)


def binary_checksum():
    if (
        not BINARY.is_file()
        or not os.access(BINARY, os.X_OK)
        or any(path.is_symlink() for path in (BINARY, *BINARY.parents))
    ):
        raise RuntimeError(
            "Run make build-storage-evidence before checking Neon storage"
        )
    with BINARY.open("rb") as stream:
        return hashlib.file_digest(stream, "sha256").hexdigest()


class StorageEvidence:
    def __init__(self):
        self.expected_checksum = binary_checksum()
        if self.check("protocol") != "neon-storage-evidence/1":
            raise RuntimeError(
                "Unexpected Neon storage checker; run make build-storage-evidence"
            )

    def check(self, mode, **capture):
        if binary_checksum() != self.expected_checksum:
            raise RuntimeError("Native storage checker changed during the run")
        result = subprocess.run(
            [BINARY, mode],
            input=json.dumps(capture, allow_nan=False),
            text=True,
            capture_output=True,
            timeout=30,
            env={},
        )
        if binary_checksum() != self.expected_checksum:
            raise RuntimeError("Native storage checker changed during the run")
        if result.returncode:
            raise RuntimeError(result.stderr.strip() or "Native storage check failed")
        return json.loads(result.stdout)
