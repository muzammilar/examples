"""Source-pinned Citus placement and physical-copy admission."""

import hashlib
import json
from pathlib import Path
import stat
import subprocess

ROOT = Path(__file__).absolute().parents[1]
SOURCE = ROOT / "placement-audit"
BINARY = ROOT / ".build/placement-audit/citus-placement-audit"
INPUTS = ("CMakeLists.txt", "main.cpp", "wal.cpp")
_checker = None


def digest(path):
    info = path.lstat()
    if not stat.S_ISREG(info.st_mode) or path.resolve() != path:
        raise RuntimeError("Expected local unlinked placement audit source or binary")
    value = hashlib.sha256()
    with path.open("rb") as stream:
        for block in iter(lambda: stream.read(2**20), b""):
            value.update(block)
    after = path.lstat()
    fields = lambda s: (s.st_dev, s.st_ino, s.st_size, s.st_mtime_ns, s.st_ctime_ns)
    if fields(info) != fields(after):
        raise RuntimeError("Placement audit changed while hashing")
    return value.hexdigest()


def identity():
    source = "".join(digest(SOURCE / name) for name in INPUTS)
    return hashlib.sha256(source.encode()).hexdigest(), digest(BINARY)


class PlacementAudit:
    def __init__(self):
        try:
            self.pin = identity()
        except FileNotFoundError as error:
            raise RuntimeError(
                "Run make build-placement-audit before Citus verification"
            ) from error
        compiled = subprocess.check_output(
            [BINARY, "--source-sha256"], env={}, text=True, timeout=15
        ).strip()
        if compiled != self.pin[0] or identity() != self.pin:
            raise RuntimeError("Stale placement audit; run make build-placement-audit")

    def check(self, mode, **values):
        if identity() != self.pin:
            raise RuntimeError("Placement audit changed during this controller run")
        body = json.dumps(values, allow_nan=False)
        if len(body.encode()) > 8 * 2**20:
            raise RuntimeError("Placement snapshot exceeds 8 MiB")
        result = subprocess.run(
            [BINARY, mode],
            input=body,
            env={},
            text=True,
            capture_output=True,
            timeout=120,
        )
        if result.returncode:
            raise RuntimeError(
                result.stderr.strip() or "Native placement evidence rejected"
            )
        if identity() != self.pin:
            raise RuntimeError("Placement audit changed during validation")
        if len(result.stdout.encode()) > 8 * 2**20:
            raise RuntimeError("Placement response exceeds 8 MiB")
        answer = json.loads(result.stdout)
        if mode in ("validate", "complete") and answer is not True:
            raise RuntimeError("Native placement audit did not verify the snapshot")
        return answer


def audit():
    global _checker
    if _checker is None:
        _checker = PlacementAudit()
    elif identity() != _checker.pin:
        raise RuntimeError("Placement audit changed during this controller run")
    return _checker
