"""Run the source-bound host reducer against retained Typesense evidence."""

import hashlib
import json
from pathlib import Path
import subprocess


ROOT = Path(__file__).resolve().parents[1]
SOURCE = ROOT / "evidence"
BINARY = ROOT / ".build/evidence/debug/typesense-evidence"
INPUTS = (
    "Cargo.toml",
    "Cargo.lock",
    "build.rs",
    "src/main.rs",
    "src/history.rs",
    "src/traffic.rs",
    "src/report.rs",
    "src/topology.rs",
)


def digest(path):
    if path.resolve() != path or not path.is_file():
        raise RuntimeError("Missing or linked Typesense evidence input: " + str(path))
    with path.open("rb") as stream:
        return hashlib.file_digest(stream, "sha256").hexdigest()


def identity():
    payload = "".join(digest(SOURCE / name) for name in INPUTS)
    return hashlib.sha256(payload.encode("ascii")).hexdigest(), digest(BINARY)


def require_checker():
    before = identity()
    compiled = subprocess.check_output(
        [BINARY, "--source-sha256"], env={}, text=True, timeout=10
    ).strip()
    if compiled != before[0] or identity() != before:
        raise RuntimeError("Typesense evidence checker changed or is stale; run make build-evidence")
    return before


def check(*args, request=None):
    before = require_checker()
    result = subprocess.run(
        [BINARY, *args],
        input=None if request is None else json.dumps(request, allow_nan=False),
        capture_output=True, env={}, text=True, timeout=120,
    )
    if result.returncode:
        raise RuntimeError(result.stderr.strip() or "Typesense evidence check failed")
    if identity() != before:
        raise RuntimeError("Typesense evidence checker changed during validation")
    return json.loads(result.stdout)


def summarize(case):
    return check("traffic", Path(case).absolute())
