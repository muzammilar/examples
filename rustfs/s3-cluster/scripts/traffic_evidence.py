"""Run the source-bound host report and topology checks without Docker access."""

import hashlib
import json
from pathlib import Path
import subprocess

from native_health import digest

ROOT = Path(__file__).resolve().parents[1]
SOURCE = ROOT / "scripts/report-curator"
BINARY = ROOT / ".build/report-curator/debug/rustfs-saved-report"
INPUTS = (
    "Cargo.toml",
    "Cargo.lock",
    "build.rs",
    "src/main.rs",
    "src/topology.rs",
    "src/traffic.rs",
)


def identity():
    sources = "".join(digest(SOURCE / name) for name in INPUTS)
    return hashlib.sha256(sources.encode("ascii")).hexdigest(), digest(BINARY)


def require_reporter():
    if not BINARY.is_file():
        raise RuntimeError("Run make build-report-native before reading traffic evidence")
    before = identity()
    compiled = subprocess.check_output(
        [BINARY, "--source-sha256"], text=True, env={}, timeout=15
    ).strip()
    if compiled != before[0] or identity() != before:
        raise RuntimeError("Traffic reporter is stale; run make build-report-native")
    return before


def run(*arguments, request=None):
    before = require_reporter()
    result = subprocess.run(
        [BINARY, *arguments],
        input=None if request is None else json.dumps(request, allow_nan=False),
        text=True,
        capture_output=True,
        env={},
        timeout=120,
    )
    if result.returncode:
        raise RuntimeError(result.stderr.strip() or "Native traffic reduction failed")
    if identity() != before:
        raise RuntimeError("Traffic reporter changed during reduction")
    return json.loads(result.stdout)


def topology(operation, **request):
    return run("--topology", operation, request=request)
