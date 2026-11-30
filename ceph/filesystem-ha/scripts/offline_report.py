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
)


def digest(path):
    if not path.is_file() or any(p.is_symlink() for p in [path, *path.parents]):
        raise RuntimeError("Missing or linked report input: " + str(path))
    with path.open("rb") as stream:
        return hashlib.file_digest(stream, "sha256").hexdigest()


def identity():
    return hashlib.sha256(
        "".join(digest(SOURCE / name) for name in INPUTS).encode("ascii")
    ).hexdigest(), digest(BINARY)


def run(mode, *paths):
    before = identity()
    receipt = subprocess.check_output(
        [str(BINARY), "--source-sha256"], text=True, env={}, timeout=30
    )
    if receipt.strip() != before[0]:
        raise RuntimeError(
            "Native report reducer is stale; run make build-recovery-report"
        )
    value = subprocess.check_output(
        [str(BINARY), mode, str(ROOT), *map(str, paths)], text=True, env={}, timeout=300
    )
    if identity() != before:
        raise RuntimeError("Native report tooling changed during reduction")
    return json.loads(value)
