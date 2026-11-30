"""Invoke the example's source-bound, read-only AOF verifier."""

import hashlib
import json
from pathlib import Path
import subprocess

PROJECT = Path(__file__).resolve().parents[1]
BINARY = PROJECT / ".build/aof-proof/aof-proof"
SOURCES = tuple(
    PROJECT / "aof-proof" / name
    for name in ("CMakeLists.txt", "main.cpp", "proof.cpp", "proof.hpp")
)


def digest(path):
    if not path.is_file() or path.resolve() != path:
        raise RuntimeError("missing or linked AOF proof input: " + str(path))
    with path.open("rb") as stream:
        return hashlib.file_digest(stream, "sha256").hexdigest()


def identity():
    sources = "".join(digest(path) for path in SOURCES)
    return hashlib.sha256(sources.encode("ascii")).hexdigest(), digest(BINARY)


def preflight():
    before = identity()
    compiled = subprocess.check_output(
        [BINARY, "--source-sha256"], env={}, timeout=10, text=True
    ).strip()
    if compiled != before[0] or identity() != before:
        raise RuntimeError("AOF proof tool is stale; run make build-aof-proof")
    return before


def run(mode, *arguments, data=None, rejection=RuntimeError):
    before = preflight()
    completed = subprocess.run(
        [BINARY, mode, *map(str, arguments)],
        input=data,
        capture_output=True,
        env={},
        timeout=300,
    )
    if identity() != before:
        raise RuntimeError("AOF proof tool changed during verification")
    if completed.returncode:
        raise rejection(completed.stderr.decode(errors="replace").strip())
    return json.loads(completed.stdout)
