"""Source-bound offline phase decisions; transport and exact means stay Python."""

import hashlib
import json
from pathlib import Path
import stat
import subprocess

ROOT = Path(__file__).absolute().parents[1]
SOURCE = ROOT / "phase-evidence"
BINARY = ROOT / ".build/phase-evidence/hdfs-phase-evidence"
INPUTS = ("CMakeLists.txt", "main.cpp", "topology.cpp", "fault.cpp")
_checker = None


def regular(path):
    info = path.lstat()
    if not stat.S_ISREG(info.st_mode) or path.resolve() != path:
        raise ValueError("Expected unlinked regular phase evidence: " + str(path))
    return info.st_dev, info.st_ino, info.st_size, info.st_mtime_ns, info.st_ctime_ns


def digest(path):
    before = regular(path)
    value = hashlib.sha256()
    with path.open("rb") as stream:
        for block in iter(lambda: stream.read(2**20), b""):
            value.update(block)
    if regular(path) != before:
        raise ValueError("Phase source changed while hashing")
    return value.hexdigest()


def identity():
    value = "".join(digest(SOURCE / name) for name in INPUTS)
    return hashlib.sha256(value.encode()).hexdigest(), digest(BINARY)


def phase_inputs(path):
    if path.resolve() != path or not path.is_dir():
        raise ValueError("Expected canonical phase directory")
    files = [
        path / name
        for name in (
            "before-cgroups.json",
            "after-cgroups.json",
            "status.json",
            "resources.jsonl",
        )
    ]
    if (path / "pre-stop-cgroups.json").exists():
        files.append(path / "pre-stop-cgroups.json")
    files.extend(path.glob("*.log"))
    return {str(p): regular(p) for p in files}


class PhaseEvidence:
    def __init__(self):
        try:
            self.pin = identity()
        except FileNotFoundError as error:
            raise ValueError(
                "Run make build-phase-evidence before reporting"
            ) from error
        compiled = subprocess.check_output(
            [BINARY, "--source-sha256"], env={}, text=True, timeout=15
        ).strip()
        if compiled != self.pin[0] or identity() != self.pin:
            raise ValueError("Stale phase evidence tool; run make build-phase-evidence")

    def check(self, mode, *, path=None, request=None):
        if identity() != self.pin:
            raise ValueError("Phase evidence tool changed during curation")
        arguments = [BINARY, mode]
        before = None
        if path is not None:
            path = Path(path).absolute()
            before = phase_inputs(path)
            arguments.extend([ROOT, path])
        result = subprocess.run(
            arguments,
            input=None if request is None else json.dumps(request, allow_nan=False),
            env={},
            text=True,
            capture_output=True,
            timeout=120,
        )
        if result.returncode:
            raise ValueError(result.stderr.strip() or "Native phase evidence rejected")
        if identity() != self.pin or path is not None and phase_inputs(path) != before:
            raise ValueError("Phase inputs or tool changed during reduction")
        value = json.loads(result.stdout)
        if mode == "validate-phase" and value is not True:
            raise ValueError("Native phase evidence did not admit the phase")
        return value


def checker():
    global _checker
    if _checker is None:
        _checker = PhaseEvidence()
    return _checker


def check(mode, *, path=None, request=None):
    return checker().check(mode, path=path, request=request)
