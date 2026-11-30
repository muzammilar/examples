"""Run the example-local Rust witness gates before consuming saved evidence."""

from functools import cache
import hashlib
import json
import subprocess

from lab import ROOT

MANIFEST = ROOT / "scripts/comparison-report"
BINARY = ROOT / ".build/comparison-report/debug/greptime-victoria-comparison-report"
SOURCES = (
    "Cargo.toml",
    "Cargo.lock",
    "build.rs",
    "src/main.rs",
    "src/baseline.rs",
    "src/cells.rs",
    "src/recovery.rs",
    "src/resources.rs",
    "src/storage.rs",
    "src/witness.rs",
)
RESOURCE = ROOT / "scripts/resource-reducer"
RESOURCE_SOURCE = (
    ROOT.parents[1] / "incident-platforms/docker-compose/scripts/resource-reducer"
)


def digest(path):
    if not path.is_file() or path.resolve() != path:
        raise RuntimeError(f"Missing or linked witness input: {path}")
    with path.open("rb") as stream:
        return hashlib.file_digest(stream, "sha256").hexdigest()


def identity():
    if RESOURCE.resolve() != RESOURCE_SOURCE or not RESOURCE.is_symlink():
        raise RuntimeError("Witness reducer source escaped its tracked link")
    sources = [MANIFEST / name for name in SOURCES] + [
        RESOURCE_SOURCE / name for name in ("Cargo.toml", "src/lib.rs")
    ]
    receipt = hashlib.sha256("".join(map(digest, sources)).encode("ascii")).hexdigest()
    return receipt, digest(BINARY)


@cache
def preflight():
    before = identity()
    result = subprocess.run(
        [BINARY, "--source-sha256"],
        cwd=ROOT,
        check=True,
        capture_output=True,
        text=True,
        timeout=10,
        env={},
    )
    if result.stdout.strip() != before[0] or identity() != before:
        raise RuntimeError("Witness gate is stale; run make build-comparison-witness")
    return before


def run(action, *arguments, root=ROOT, request=None):
    expected = preflight()
    verify_inputs = action != "live-observations"
    if verify_inputs and identity() != expected:
        raise RuntimeError("Witness gate changed before verification")
    result = subprocess.run(
        [BINARY, action, *arguments],
        cwd=root,
        env={},
        input=json.dumps(request, allow_nan=False) if request is not None else None,
        capture_output=True,
        text=True,
        timeout=30,
    )
    if verify_inputs and identity() != expected:
        raise RuntimeError("Witness gate changed during verification")
    if result.returncode:
        raise RuntimeError(result.stderr.strip() or f"Witness {action} failed")
    return json.loads(result.stdout)
