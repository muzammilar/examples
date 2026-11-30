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
        raise RuntimeError(
            "Compactor evidence checker is stale; run make build-evidence-check"
        )
    return before


def run_checker(arguments, request, *, expected=None):
    before = require_checker()
    if expected is not None and before != expected:
        raise RuntimeError("Compactor evidence checker changed since case startup")
    completed = subprocess.run(
        [str(BINARY), *arguments],
        input=json.dumps(request),
        text=True,
        capture_output=True,
        env={},
        timeout=60,
    )
    if completed.returncode:
        raise RuntimeError(
            completed.stderr.strip() or "Compactor evidence check failed"
        )
    if identity() != before:
        raise RuntimeError("Compactor evidence checker changed during validation")
    return json.loads(completed.stdout)


def runtime_check(mode, checker=None, **request):
    return run_checker(["--runtime", mode], request, expected=checker)


def check_held_upload(case, invocation, status, record, inspection, checker):
    result = run_checker(
        [str(case), "--admit-held-upload"],
        {
            "invocation": invocation,
            "status": status,
            "record": record,
            "inspection": inspection,
        },
        expected=checker,
    )
    if result is not None:
        raise RuntimeError("Invalid held-upload admission result")


def check_compactor_case(case, metadata, result, manifest):
    checked = run_checker([str(case)], {"metadata": metadata, "result": result})
    artifacts = checked["artifacts"]
    if not isinstance(checked["evidence"], dict) or not isinstance(artifacts, dict):
        raise RuntimeError("Invalid compactor evidence checker result")
    manifest.update(artifacts)
    return checked["evidence"]
