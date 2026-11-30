"""Source-bound host reduction of Doris's preserved resource observations."""

import hashlib
import json
from pathlib import Path
import stat
import subprocess

ROOT = Path(__file__).absolute().parents[1]
SOURCE = ROOT / "resource-report"
BINARY = ROOT / ".build/resource-report/doris-resource-report"


def regular(path):
    info = path.lstat()
    if not stat.S_ISREG(info.st_mode) or any(
        p.is_symlink() for p in path.absolute().parents
    ):
        raise RuntimeError("Expected unlinked regular resource evidence: " + str(path))
    return info.st_dev, info.st_ino, info.st_size, info.st_mtime_ns, info.st_ctime_ns


def digest(path):
    before = regular(path)
    value = hashlib.sha256()
    with path.open("rb") as stream:
        for block in iter(lambda: stream.read(2**20), b""):
            value.update(block)
    if regular(path) != before:
        raise RuntimeError("Resource evidence changed while hashing")
    return value.hexdigest()


def identity():
    material = "".join(digest(SOURCE / name) for name in ("CMakeLists.txt", "main.cpp"))
    return hashlib.sha256(material.encode()).hexdigest(), digest(BINARY)


class ResourceEvidence:
    def __init__(self):
        try:
            self.pin = identity()
        except FileNotFoundError as error:
            raise RuntimeError(
                "Run make build-resource-report before reporting"
            ) from error
        source = subprocess.check_output(
            [BINARY, "--source-sha256"], env={}, text=True, timeout=15
        ).strip()
        if source != self.pin[0] or identity() != self.pin:
            raise RuntimeError(
                "Resource reporter is stale; run make build-resource-report"
            )

    def check(self, mode, *, path):
        if identity() != self.pin:
            raise RuntimeError("Resource reporter changed during curation")
        path = path.absolute()
        before = regular(path)
        result = subprocess.run(
            [BINARY, mode, ROOT, path],
            env={},
            text=True,
            capture_output=True,
            timeout=120,
        )
        if result.returncode:
            raise RuntimeError(
                result.stderr.strip() or "Native resource evidence rejected"
            )
        if identity() != self.pin or regular(path) != before:
            raise RuntimeError("Resource evidence or reporter changed during reduction")
        return json.loads(result.stdout)
