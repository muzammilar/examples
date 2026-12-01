"""Source-bound, read-only StarRocks operation admission."""

import hashlib
import json
from pathlib import Path
import subprocess

ROOT = Path(__file__).absolute().parents[1]
SOURCE = ROOT / "scripts/operation-evidence"
BINARY = ROOT / ".build/operation-evidence/debug/starrocks-operation-evidence"
INPUTS = ("Cargo.toml", "Cargo.lock", "build.rs", "src/main.rs", "src/policy.rs")


def digest(path):
    if path.resolve() != path or not path.is_file():
        raise RuntimeError(f"Expected unlinked operation evidence input: {path}")
    return hashlib.sha256(path.read_bytes()).hexdigest()


def identity():
    hashes = "".join(digest(SOURCE / name) for name in INPUTS)
    return hashlib.sha256(hashes.encode("ascii")).hexdigest(), digest(BINARY)


class OperationEvidence:
    def __init__(self):
        if ROOT.resolve() != ROOT or Path.cwd().resolve() != ROOT:
            raise RuntimeError("Run operation admission from this example's checkout")
        self.pin = identity()
        compiled = subprocess.check_output(
            [BINARY, "--source-sha256"], env={}, text=True, timeout=10
        ).strip()
        if compiled != self.pin[0] or identity() != self.pin:
            raise RuntimeError(
                "Stale operation evidence; run make build-operation-evidence"
            )

    def check(self, mode, **fields):
        if identity() != self.pin:
            raise RuntimeError("Operation evidence tool changed during the case")
        result = subprocess.run(
            [BINARY],
            input=json.dumps({"mode": mode, **fields}, allow_nan=False),
            text=True,
            capture_output=True,
            env={},
            timeout=15,
        )
        if result.returncode:
            raise RuntimeError(
                result.stderr.strip() or "Native operation admission refused"
            )
        if identity() != self.pin:
            raise RuntimeError("Operation evidence tool changed during the case")
        return json.loads(result.stdout)
