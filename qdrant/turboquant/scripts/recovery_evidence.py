"""Pinned host policy for captured Qdrant shard recovery observations."""

import hashlib
import json
import os
from pathlib import Path
import subprocess

ROOT = Path(__file__).absolute().parents[1]
SOURCE = ROOT / "shard-recovery"
BINARY = ROOT / ".build/shard-recovery/debug/qdrant-shard-recovery"
INPUTS = ("Cargo.toml", "Cargo.lock", "build.rs", "src/main.rs", "src/policy.rs")


def digest(path):
    if not path.is_file() or any(p.is_symlink() for p in (path, *path.parents)):
        raise RuntimeError("Expected regular owned recovery policy: " + str(path))
    with path.open("rb") as stream:
        result = hashlib.sha256()
        for block in iter(lambda: stream.read(1024 * 1024), b""):
            result.update(block)
    return result.hexdigest()


def source_checksum():
    return hashlib.sha256(
        "".join(digest(SOURCE / p) for p in INPUTS).encode()
    ).hexdigest()


class RecoveryEvidence:
    def __init__(self):
        if Path.cwd() != ROOT or any(p.is_symlink() for p in (ROOT, *ROOT.parents)):
            raise RuntimeError("Run recovery from the owned example checkout")
        if not os.access(BINARY, os.X_OK):
            raise RuntimeError("Run make build-shard-recovery before recovery")
        self.source = source_checksum()
        self.binary = digest(BINARY)
        if self.check("source-sha256") != self.source:
            raise RuntimeError(
                "Run make build-shard-recovery to refresh changed sources"
            )
        if self.check("protocol") != "qdrant-shard-recovery/1":
            raise RuntimeError("Unexpected recovery policy protocol")

    def check(self, operation, **request):
        before = (source_checksum(), digest(BINARY))
        if before != (self.source, self.binary):
            raise RuntimeError("Recovery policy changed during the case")
        result = subprocess.run(
            [str(BINARY), operation],
            input=json.dumps(request, allow_nan=False),
            text=True,
            capture_output=True,
            timeout=30,
            env={},
        )
        if (source_checksum(), digest(BINARY)) != before:
            raise RuntimeError("Recovery policy changed during the case")
        if result.returncode:
            raise RuntimeError(
                result.stderr.strip() or "Recovery policy refused observation"
            )
        return json.loads(result.stdout)
