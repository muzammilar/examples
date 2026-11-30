"""Run the offline native compactor proof gate; never mutate retained evidence."""

import hashlib
import json
from pathlib import Path
import subprocess

PROJECT = Path(__file__).resolve().parents[1]
BINARY = PROJECT / ".build/evidence-check/compactor-evidence"
INPUTS = ("CMakeLists.txt", "main.cpp", "check.cpp", "check.hpp")
PHASES = ("before", "candidate", "interrupted", "recovered")
SURVIVORS = {"storage", "query", "writer-000", "writer-001", "reader-000", "reader-001"}


def digest(path):
    if not path.is_file() or any(p.is_symlink() for p in [path, *path.parents]):
        raise RuntimeError("Missing or linked compactor checker input: " + str(path))
    with path.open("rb") as stream:
        return hashlib.file_digest(stream, "sha256").hexdigest()


def identity():
    source = hashlib.sha256(
        "".join(digest(PROJECT / "evidence-check" / name) for name in INPUTS).encode()
    ).hexdigest()
    return source, digest(BINARY)


def require_checker():
    before = identity()
    result = subprocess.run(
        [str(BINARY), "--source-sha256"],
        text=True,
        capture_output=True,
        env={},
        timeout=30,
    )
    if result.returncode or result.stdout.strip() != before[0] or identity() != before:
        raise RuntimeError("Compactor evidence checker is stale; run make build-evidence-check")
    return before


def check_compactor_case(case, metadata, result, manifest):
    before = require_checker()
    completed = subprocess.run(
        [str(BINARY), str(case)],
        input=json.dumps({"metadata": metadata, "result": result}),
        text=True,
        capture_output=True,
        env={},
        timeout=60,
    )
    if completed.returncode:
        raise RuntimeError(completed.stderr.strip() or "Compactor evidence check failed")
    if identity() != before:
        raise RuntimeError("Compactor evidence checker changed during validation")
    checked = json.loads(completed.stdout)
    artifacts = checked["artifacts"]
    if not isinstance(checked["evidence"], dict) or not isinstance(artifacts, dict):
        raise RuntimeError("Invalid compactor evidence checker result")
    manifest.update(artifacts)
    return checked["evidence"]
