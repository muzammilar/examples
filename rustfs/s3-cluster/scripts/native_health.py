"""Source-bound transport for native RustFS health and disk audits."""

import hashlib
import json
from pathlib import Path
import subprocess

HERE = Path(__file__).absolute().parent
ROOT = HERE.parent
SOURCE_INPUTS = (
    "Cargo.toml",
    "Cargo.lock",
    "build.rs",
    "src/health.rs",
    "src/lib.rs",
    "src/main.rs",
)
PACKAGED = HERE / "physical-audit-source.sha256"


def digest(path):
    if not path.is_file() or any(p.is_symlink() for p in [path, *path.parents]):
        raise RuntimeError("Missing or linked native audit input: " + str(path))
    with path.open("rb") as stream:
        return hashlib.file_digest(stream, "sha256").hexdigest()


def source_sha():
    if PACKAGED.exists() or PACKAGED.is_symlink():
        digest(PACKAGED)
        value = PACKAGED.read_text().strip()
        if len(value) != 64 or any(c not in "0123456789abcdef" for c in value):
            raise RuntimeError("Invalid packaged physical audit source identity")
        return value
    source = ROOT / "physical-audit"
    combined = "".join(digest(source / name) for name in SOURCE_INPUTS)
    return hashlib.sha256(combined.encode("ascii")).hexdigest()


def require_auditor():
    binary = (
        HERE / "rustfs-physical-audit"
        if PACKAGED.exists()
        else ROOT / ".build/physical-audit/debug/rustfs-physical-audit"
    )
    if not binary.is_file():
        raise RuntimeError("Run make build-physical-audit or rebuild the tools image")
    before = source_sha(), digest(binary)
    compiled = subprocess.check_output(
        [binary, "--source-sha256"], text=True, timeout=15, env={}
    ).strip()
    if compiled != before[0]:
        raise RuntimeError(
            "Physical auditor is stale; run make build-physical-audit or rebuild tools"
        )
    return binary, before


def run_audit(args, request, *, timeout=30):
    binary, before = require_auditor()
    result = subprocess.run(
        [binary, *args],
        input=json.dumps(request, allow_nan=False),
        text=True,
        capture_output=True,
        timeout=timeout,
        env={},
    )
    if result.returncode:
        raise RuntimeError(result.stderr.strip() or "Native audit failed")
    if (source_sha(), digest(binary)) != before:
        raise RuntimeError("Physical auditor changed during validation")
    return json.loads(result.stdout)


def member_identity(views, *, repaired=False):
    return run_audit(["--health", "member"], dict(views=views, repaired=repaired))


def replacement_complete(value, *, endpoint=None, previous=()):
    return run_audit(
        ["--health", "replacement"],
        dict(receipt=value, endpoint=endpoint, previous=tuple(previous)),
    )


def inventory_identity(views, *, repaired=False, endpoint=None, previous=()):
    return run_audit(
        ["--health", "inventory"],
        dict(
            views=views, repaired=repaired, endpoint=endpoint, previous=tuple(previous)
        ),
    )


def heal_complete(result, *, minimum_objects=0):
    return run_audit(
        ["--health", "heal"], dict(receipt=result, minimum_objects=minimum_objects)
    )
