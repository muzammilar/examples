"""Source-bound host reporting for completed or interrupted sharding cases."""

from datetime import datetime
import hashlib
import json
import os
from pathlib import Path
import re
import subprocess


ROOT = Path(__file__).parent.resolve().parent
SOURCE = Path(__file__).resolve().parent / "shard-observation-report"
BINARY = ROOT / ".build/shard-observation-report/debug/shard-observation-report"
FILES = ("Cargo.toml", "Cargo.lock", "build.rs", "src/main.rs")
FRACTION = re.compile(r"(\d{2}:\d{2}:\d{2})\.(\d+)")
_pin = None


def timestamp(value):
    normalized = FRACTION.sub(
        lambda part: f"{part[1]}.{part[2].ljust(6, '0')[:6]}", value, count=1
    )
    return datetime.fromisoformat(normalized.replace("Z", "+00:00")).timestamp()


def digest(path):
    if path.resolve() != path or not path.is_file():
        raise ValueError(
            "Expected local sharding report source or executable: " + str(path)
        )
    checksum = hashlib.sha256()
    with path.open("rb") as stream:
        for block in iter(lambda: stream.read(2**20), b""):
            checksum.update(block)
    return checksum.hexdigest()


def identity():
    if (ROOT / "scripts/shard-observation-report").resolve() != SOURCE:
        raise ValueError(
            "The local shard reporter source differs from its tracked bridge"
        )
    if not os.access(BINARY, os.X_OK):
        raise ValueError(
            "Run make build-shard-observation-report before collecting evidence"
        )
    hashes = "".join(digest(SOURCE / name) for name in FILES)
    return hashlib.sha256(hashes.encode("ascii")).hexdigest(), digest(BINARY)


def invoke(argument, data=None):
    try:
        result = subprocess.run(
            [BINARY, argument],
            input=data,
            text=True,
            capture_output=True,
            timeout=120 if data is not None else 15,
            env={},
        )
    except (OSError, subprocess.SubprocessError) as error:
        raise ValueError("Could not run the local shard reporter") from error
    if result.returncode:
        raise ValueError(
            result.stderr.strip() or "Native shard observation report failed"
        )
    return result.stdout


def require_reporter():
    global _pin
    current = identity()
    if _pin is not None:
        if _pin != current:
            raise ValueError("Shard reporter changed during this controller run")
        return _pin
    if invoke("--source-sha256").strip() != current[0] or identity() != current:
        raise ValueError(
            "Stale shard reporter; run make build-shard-observation-report"
        )
    _pin = current
    return _pin


def summarize(case, markers, ended, *, scope):
    pin = require_reporter()
    request = json.dumps(
        {"scope": scope, "markers": markers, "ended": ended}, allow_nan=False
    )
    result = invoke(case.absolute(), data=request)
    if identity() != pin:
        raise ValueError("Shard reporter changed while collecting evidence")
    return json.loads(result)
