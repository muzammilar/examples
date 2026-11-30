"""Run the pinned physical-header oracle before/after owned snapshot actions."""
import hashlib
import json
import os
from pathlib import Path
import subprocess

PROJECT = Path(__file__).resolve().parents[1]
SOURCE = PROJECT / "persistence-report"
BINARY = PROJECT / ".build/persistence-report/snapshot-report"
INPUTS = ("CMakeLists.txt", "main.cpp", "report.cpp", "report.hpp")


def digest(path):
    if not path.is_file() or any(p.is_symlink() for p in [path, *path.parents]):
        raise RuntimeError("Run make native-report-build; snapshot verifier inputs must be owned files")
    with path.open("rb") as stream:
        return hashlib.file_digest(stream, "sha256").hexdigest()


def identity(program=None):
    program = Path(program) if program is not None else BINARY
    source = hashlib.sha256("".join(f"{name}:{digest(SOURCE / name)}\n" for name in INPUTS).encode()).hexdigest()
    binary = digest(program)
    receipt = subprocess.check_output([program, "--source-sha256"], text=True, env={}, timeout=30).strip()
    if receipt != source or digest(program) != binary:
        raise RuntimeError("Snapshot header verifier is stale; run make native-report-build")
    return {"program": "snapshot-report --encoded-headers",
            "build_input_sha256": source, "binary_sha256": binary,
            "binary_artifact": "header-verifier.bin"}



def preserve(root, expected):
    if digest(BINARY) != expected["binary_sha256"] or identity() != expected:
        raise RuntimeError("Snapshot header verifier differs before preservation")
    with BINARY.open("rb") as stream:
        data = stream.read(64 * 1024 * 1024 + 1)
    if len(data) > 64 * 1024 * 1024 or hashlib.sha256(data).hexdigest() != expected["binary_sha256"] or identity() != expected:
        raise RuntimeError("Snapshot header verifier changed before preservation")
    target = root / expected["binary_artifact"]
    if any(p.is_symlink() for p in [target, *target.parents]):
        raise RuntimeError("Refuse linked snapshot verifier artifact")
    fd = os.open(target, os.O_WRONLY | os.O_CREAT | os.O_EXCL | os.O_NOFOLLOW, 0o600)
    with os.fdopen(fd, "wb") as stream:
        stream.write(data)
        stream.flush()
        os.fchmod(stream.fileno(), 0o500)
        os.fsync(stream.fileno())
    directory = os.open(root, os.O_RDONLY | os.O_DIRECTORY)
    try:
        os.fsync(directory)
    finally:
        os.close(directory)
    return target

def check(owner, storage, rows, expected=None, program=None):
    if type(rows) is not int or rows < 1:
        raise RuntimeError("Invalid encoded column header row count")
    program = Path(program) if program is not None else BINARY
    if expected is not None and digest(program) != expected["binary_sha256"]:
        raise RuntimeError("Snapshot header verifier differs from frozen preflight identity")
    before = identity(program)
    if expected is not None and before != expected:
        raise RuntimeError("Snapshot header verifier differs from frozen preflight identity")
    result = subprocess.run([program, "--encoded-headers", Path(owner).absolute(),
                             Path(storage).absolute(), str(rows)], text=True,
                            capture_output=True, env={}, timeout=30)
    if result.returncode:
        raise RuntimeError(result.stderr.strip() or "Encoded column header check failed")
    if identity(program) != before:
        raise RuntimeError("Snapshot header verifier changed during inspection")
    return json.loads(result.stdout)
