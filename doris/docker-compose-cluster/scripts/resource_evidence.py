"""Source-bound host checks of Doris resource and recovery observations."""

import hashlib
import json
from pathlib import Path
import stat
import subprocess

ROOT = Path(__file__).absolute().parents[1]
SOURCE = ROOT / "resource-report"
SOURCE_NAMES = ("CMakeLists.txt", "main.cpp", "recovery.cpp", "recovery.hpp")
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
    material = "".join(digest(SOURCE / name) for name in SOURCE_NAMES)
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
        return self._run(mode, path=path.absolute())

    def check_observation(self, mode, observation):
        return self._run(mode, request=json.dumps(observation, allow_nan=False))

    def _run(self, mode, *, path=None, request=None):
        if identity() != self.pin:
            raise RuntimeError("Resource reporter changed during curation")
        command = [BINARY, mode]
        if path is not None:
            before = regular(path)
            command.extend([ROOT, path])
        result = subprocess.run(
            command,
            env={},
            input=request,
            text=True,
            capture_output=True,
            timeout=120,
        )
        if result.returncode:
            raise RuntimeError(
                result.stderr.strip() or "Native resource evidence rejected"
            )
        if identity() != self.pin or (path is not None and regular(path) != before):
            raise RuntimeError("Resource evidence or reporter changed during reduction")
        return json.loads(result.stdout)
