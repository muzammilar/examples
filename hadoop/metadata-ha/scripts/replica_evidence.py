"""Call the host verifier for one HDFS namespace and physical readback."""

import hashlib
import json
from pathlib import Path
import subprocess


ROOT = Path(__file__).resolve().parents[1]
SOURCE = ROOT / "replica-evidence"
BINARY = ROOT / ".build/replica-evidence/hdfs-replica-evidence"
INPUTS = ("CMakeLists.txt", "main.cpp", "fence.cpp", "witness_archive.cpp")


def digest(path):
    if not path.is_file() or any(part.is_symlink() for part in (path, *path.parents)):
        raise RuntimeError(
            "Run make build-replica-evidence with local source and state"
        )
    checksum = hashlib.sha256()
    with path.open("rb") as stream:
        for block in iter(lambda: stream.read(2**20), b""):
            checksum.update(block)
    return checksum.hexdigest()


def identity():
    sources = "".join(digest(SOURCE / name) for name in INPUTS)
    return hashlib.sha256(sources.encode("ascii")).hexdigest(), digest(BINARY)


class ReplicaEvidence:
    def __init__(self):
        self.pin = identity()
        source = subprocess.check_output(
            [BINARY, "--source-sha256"], text=True, timeout=15, env={}
        ).strip()
        if source != self.pin[0] or identity() != self.pin:
            raise RuntimeError(
                "Replica checker is stale; run make build-replica-evidence"
            )
        reader = ROOT / "scripts/physical_blocks.py"
        self.reader_sha256 = digest(reader)
        raw = reader.read_bytes()
        if hashlib.sha256(raw).hexdigest() != self.reader_sha256:
            raise RuntimeError("Physical reader changed while binding its source")
        self.reader_source = raw.decode("utf-8")

    def check(self, command, **evidence):
        if identity() != self.pin:
            raise RuntimeError("Replica checker changed during the audit")
        result = subprocess.run(
            [BINARY, command],
            input=json.dumps(evidence, allow_nan=False),
            capture_output=True,
            text=True,
            timeout=120,
            env={},
        )
        if result.returncode:
            raise RuntimeError(result.stderr.strip() or "Replica evidence rejected")
        if identity() != self.pin:
            raise RuntimeError("Replica checker changed during the audit")
        return json.loads(result.stdout)
