"""Source-bound execution of this project's pure native maintenance oracle."""
import hashlib
import json
from pathlib import Path
import subprocess

PROJECT = Path(__file__).resolve().parents[1]
SOURCE = PROJECT / "body-oracle"
BINARY = PROJECT / ".build/body-oracle/body-oracle"
INPUTS = ("CMakeLists.txt", "main.cpp", "oracle.cpp", "oracle.hpp")


class BodyMismatchError(RuntimeError):
    """A well-formed body result disagrees with the declared deterministic data."""


def digest(path):
    if not path.is_file() or any(p.is_symlink() for p in [path, *path.parents]):
        raise RuntimeError("Missing or linked body oracle input; run make build-body-oracle")
    with path.open("rb") as stream:
        return hashlib.file_digest(stream, "sha256").hexdigest()


def identity():
    return (
        hashlib.sha256("".join(digest(SOURCE / n) for n in INPUTS).encode()).hexdigest(),
        digest(BINARY),
    )


def evaluate(mode, **fields):
    before = identity()
    try:
        receipt = subprocess.check_output(
            [BINARY, "--source-sha256"], text=True, env={}, timeout=30
        )
        if receipt.strip() != before[0] or identity() != before:
            raise RuntimeError("Body oracle is stale; run make build-body-oracle")
        result = subprocess.run(
            [BINARY], input=json.dumps({"mode": mode, **fields}, allow_nan=False),
            text=True, capture_output=True, timeout=120, env={},
        )
    except (OSError, subprocess.SubprocessError, ValueError) as error:
        raise RuntimeError("Body oracle execution failed: " + str(error)) from error
    if identity() != before:
        raise RuntimeError("Body oracle changed during validation")
    if result.returncode:
        error = BodyMismatchError if result.returncode == 3 else RuntimeError
        raise error(result.stderr.strip() or "Native body oracle failed")
    try:
        return json.loads(result.stdout)
    except ValueError as error:
        raise RuntimeError("Body oracle returned malformed JSON") from error
