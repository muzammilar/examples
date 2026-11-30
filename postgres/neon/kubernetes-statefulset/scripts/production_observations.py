"""Parse live timestamps and invoke the local native phase reporter."""

from datetime import datetime, timezone
import hashlib
import json
import os
from pathlib import Path
import subprocess


BINARY = (
    Path(__file__).absolute().parents[1]
    / ".build/observation-report/debug/greptime-observation-report"
)


def reporter_checksum():
    if (
        not BINARY.is_file()
        or not os.access(BINARY, os.X_OK)
        or any(path.is_symlink() for path in (BINARY, *BINARY.parents))
    ):
        raise RuntimeError(
            "Run make build-observation-report before collecting observations"
        )
    with BINARY.open("rb") as stream:
        return hashlib.file_digest(stream, "sha256").hexdigest()


def require_reporter():
    checksum = reporter_checksum()
    result = subprocess.run(
        [BINARY, "--phase-protocol"], capture_output=True, timeout=10, env={}
    )
    if (
        result.returncode
        or result.stdout != b"writer-reader-phase-report/1\n"
        or reporter_checksum() != checksum
    ):
        raise RuntimeError("Unexpected phase reporter; run make build-observation-report")
    return checksum


def timestamp(value):
    if isinstance(value, (int, float)):
        return datetime.fromtimestamp(value, timezone.utc)
    return datetime.fromisoformat(value.replace("Z", "+00:00"))


def summarize(writer_path, reader_path, markers, finished_at, *, reporter_sha=None):
    if reporter_sha is None:
        reporter_sha = require_reporter()
    elif reporter_checksum() != reporter_sha:
        raise RuntimeError("Native phase reporter changed during the run")
    request = {
        "markers": [{"phase": name, "at": at.isoformat()} for name, at in markers],
        "finished_at": finished_at.isoformat(),
    }
    result = subprocess.run(
        [BINARY, writer_path, reader_path],
        input=json.dumps(request, allow_nan=False),
        text=True,
        capture_output=True,
        timeout=120,
        env={},
    )
    if reporter_checksum() != reporter_sha:
        raise RuntimeError("Native phase reporter changed during the run")
    if result.returncode:
        raise RuntimeError(result.stderr.strip() or "Native observation reporter failed")
    return json.loads(result.stdout)
