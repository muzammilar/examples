"""Source-bound, read-only adjudication of this example's retained evidence."""

import hashlib
import json
from pathlib import Path
import subprocess

import enrichment_lab as lab

PROJECT = Path(__file__).resolve().parents[1]
BINARY = PROJECT / ".build/retained-history/retained-history"
INPUTS = (
    "CMakeLists.txt",
    "main.cpp",
    "report.cpp",
    "report.hpp",
    "health.cpp",
    "compression.cpp",
    "shutdown.cpp",
    "custody.cpp",
    "finalization.cpp",
)


def digest(path):
    if not path.is_file() or any(p.is_symlink() for p in [path, *path.parents]):
        raise RuntimeError("Missing or linked retained-history tooling: " + str(path))
    with path.open("rb") as stream:
        return hashlib.file_digest(stream, "sha256").hexdigest()


def source_hashes():
    return {name: digest(PROJECT / "retained-history" / name) for name in INPUTS}


def require_reporter():
    source = hashlib.sha256("".join(source_hashes().values()).encode()).hexdigest()
    binary = digest(BINARY)
    compiled = subprocess.check_output(
        [str(BINARY), "--source-sha256"], text=True, env={}, timeout=15
    ).strip()
    if compiled != source:
        raise RuntimeError(
            "Retained-history tooling is stale; run make build-retained-history"
        )
    return source, binary


def _invoke(arguments, facts, expected_sha, *, timeout=120):
    before = require_reporter()
    if expected_sha is not None and before[1] != expected_sha:
        raise RuntimeError("Retained-history reporter changed during the experiment")
    completed = subprocess.run(
        [str(BINARY), *arguments],
        input=json.dumps(facts, allow_nan=False),
        text=True,
        capture_output=True,
        env={},
        timeout=timeout,
    )
    if completed.returncode:
        raise RuntimeError(completed.stderr.strip() or "Retained-history proof failed")
    if require_reporter() != before:
        raise RuntimeError("Retained-history tooling changed during validation")
    return json.loads(completed.stdout)


def check(mode, root, *, expected_sha=None, **facts):
    return _invoke(
        [mode, str(lab.STATE.absolute()), str(root.absolute())], facts, expected_sha
    )


def health(mode, *, expected_sha=None, **facts):
    return _invoke(["--health"], dict(mode=mode, **facts), expected_sha, timeout=30)


def finalization(mode, *, expected_sha=None, **facts):
    return _invoke(
        ["--finalization"], dict(mode=mode, **facts), expected_sha, timeout=30
    )


def compression(paths):
    return _invoke(["--compression"], {"paths": [str(path) for path in paths]}, None)


def custody(mode, *, expected_sha=None, **facts):
    return _invoke(
        ["--custody"],
        dict(mode=mode, project=lab.PROJECT, root=str(lab.ROOT), **facts),
        expected_sha,
        timeout=30,
    )
