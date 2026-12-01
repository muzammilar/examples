"""Source-bound execution of this example's offline report reducer."""

import hashlib
import json
from pathlib import Path
import subprocess

ROOT = Path(__file__).resolve().parents[1]
SOURCE = ROOT / "scripts/recovery-report"
BINARY = ROOT / ".build/recovery-report/cephfs-recovery-report"
INPUTS = (
    "CMakeLists.txt",
    "main.cpp",
    "resources.cpp",
    "fault.cpp",
    "report.hpp",
    "evidence.hpp",
    "kernel.cpp",
    "resources.hpp",
    "history.cpp",
    "placement.cpp",
)


def digest(path):
    if not path.is_file() or any(p.is_symlink() for p in [path, *path.parents]):
        raise RuntimeError("Missing or linked report input: " + str(path))
    with path.open("rb") as stream:
        value = hashlib.sha256()
        for block in iter(lambda: stream.read(1024 * 1024), b""):
            value.update(block)
        return value.hexdigest()


def identity():
    return hashlib.sha256(
        "".join(digest(SOURCE / name) for name in INPUTS).encode("ascii")
    ).hexdigest(), digest(BINARY)


def preflight():
    before = identity()
    receipt = subprocess.check_output(
        [str(BINARY), "--source-sha256"], text=True, env={}, timeout=30
    )
    if receipt.strip() != before[0]:
        raise RuntimeError(
            "Native report reducer is stale; run make build-recovery-report"
        )
    if identity() != before:
        raise RuntimeError("Native report tooling changed during preflight")
    return before


def run(mode, *paths, root=None, envelope=None):
    before = preflight()
    completed = subprocess.run(
        [str(BINARY), mode, str(ROOT if root is None else root), *map(str, paths)],
        input=None if envelope is None else json.dumps(envelope, allow_nan=False),
        text=True,
        env={},
        timeout=300,
        capture_output=True,
    )
    if mode == "history":
        if completed.returncode == 3:
            raise ValueError(completed.stderr.strip())
        if completed.returncode:
            raise RuntimeError(completed.stderr.strip() or "Native history failed")
    elif mode == "mds-admission":
        if completed.returncode:
            raise RuntimeError(
                completed.stderr.strip() or "Native MDS admission failed"
            )
    else:
        completed.check_returncode()
    value = completed.stdout
    if identity() != before:
        raise RuntimeError("Native report tooling changed during reduction")
    return json.loads(value)
