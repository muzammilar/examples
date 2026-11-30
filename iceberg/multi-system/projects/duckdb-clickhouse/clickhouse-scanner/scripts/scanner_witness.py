"""Call the local, source-bound verifier for scanner operation evidence."""

import hashlib
import json
import os
from pathlib import Path
import subprocess

ROOT = Path(__file__).resolve().parents[1]
SOURCE_DIR = Path("scripts/witness-report")
SOURCE_INPUTS = tuple(
    SOURCE_DIR / name
    for name in ("CMakeLists.txt", "main.cpp", "witness.cpp", "witness.hpp")
)
BINARY = ROOT / ".build/witness-report/scanner-witness"


def digest(path):
    if path.resolve() != path or not path.is_file():
        raise RuntimeError(f"missing or linked scanner witness input: {path}")
    with path.open("rb") as stream:
        return hashlib.file_digest(stream, "sha256").hexdigest()


def identity():
    if not os.access(BINARY, os.X_OK):
        raise RuntimeError("run make build-witness-report before scanner verification")
    inputs = "".join(digest(ROOT / path) for path in SOURCE_INPUTS)
    return hashlib.sha256(inputs.encode("ascii")).hexdigest(), digest(BINARY)


def run(mode, value, *arguments):
    before = identity()
    compiled = subprocess.run(
        [BINARY, "--source-sha256"],
        capture_output=True,
        text=True,
        timeout=5,
        env={},
    )
    if (
        compiled.returncode
        or compiled.stdout.strip() != before[0]
        or identity() != before
    ):
        raise RuntimeError(
            "scanner witness verifier is stale; rebuild before verification"
        )
    result = subprocess.run(
        [BINARY, mode, *arguments],
        input=json.dumps(value, allow_nan=False),
        capture_output=True,
        text=True,
        timeout=30,
        env={},
    )
    if identity() != before:
        raise RuntimeError("scanner witness verifier changed during verification")
    if result.returncode:
        raise RuntimeError(
            result.stderr.strip() or f"scanner witness exited {result.returncode}"
        )
    return json.loads(result.stdout)
