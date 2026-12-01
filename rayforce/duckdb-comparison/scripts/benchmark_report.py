"""Publish the native JSON fold to a fresh example-owned ignored artifact."""

import hashlib
import json
import os
from pathlib import Path
import subprocess
import tempfile
import uuid

ROOT = Path(__file__).resolve().parents[1]
SOURCE = ROOT / "scripts/benchmark-report"
BINARY = ROOT / ".build/benchmark-report/benchmark-report"
INPUTS = ("CMakeLists.txt", "main.cpp", "report.cpp", "report.hpp", "case_log.cpp")
RECOVERY_ACTIVITY = (
    ROOT / "projects/duckdb-recovery/recovery-report/recovery_activity.cpp"
)


def digest(path):
    if not path.is_file() or any(p.is_symlink() for p in [path, *path.parents]):
        raise RuntimeError(
            "Missing or linked publisher; run make build-benchmark-report"
        )
    with path.open("rb") as stream:
        return hashlib.file_digest(stream, "sha256").hexdigest()


def identity():
    return hashlib.sha256(
        (
            "".join(digest(SOURCE / n) for n in INPUTS) + digest(RECOVERY_ACTIVITY)
        ).encode()
    ).hexdigest(), digest(BINARY)


def preflight():
    before = identity()
    receipt = subprocess.check_output(
        [BINARY, "--source-sha256"], text=True, env={}, timeout=30
    )
    if receipt.strip() != before[0] or identity() != before:
        raise RuntimeError(
            "Benchmark publisher is stale; run make build-benchmark-report"
        )
    return before


def invoke(arguments, pin, *, request=None):
    if identity() != pin:
        raise RuntimeError("Benchmark reporter changed before reduction")
    result = subprocess.run(
        [BINARY, *arguments],
        input=(
            json.dumps(request, allow_nan=False, separators=(",", ":"))
            if request is not None
            else None
        ),
        text=True,
        capture_output=True,
        env={},
        timeout=120,
    )
    if result.returncode:
        raise RuntimeError(result.stderr.strip() or "Benchmark publication failed")
    if identity() != pin:
        raise RuntimeError("Benchmark publisher changed during reduction")
    return json.loads(result.stdout)


def fold(runs):
    return invoke([ROOT, *[Path(p).absolute() for p in runs]], preflight())


def case_log(log, expected_count, *, pin=None):
    return invoke(
        ["--case-log"],
        pin if pin is not None else preflight(),
        request={"log": log, "expected_count": expected_count},
    )


def publish(runs, output=None):
    result = fold(runs)
    target = (
        Path(output).absolute()
        if output
        else ROOT / "results/benchmark-publications" / (uuid.uuid4().hex + ".json")
    )
    return publish_new(result, target)


def publish_new(result, target):
    if (
        ".." in target.parts
        or not target.is_relative_to(ROOT / "results")
        or target.suffix != ".json"
    ):
        raise RuntimeError(
            "Publication output must be a fresh JSON under owned results/"
        )
    if any(p.is_symlink() for p in [target, *target.parents]):
        raise RuntimeError("Refuse linked publication output ancestry")
    if target.exists():
        raise FileExistsError("Publication output already exists: " + str(target))
    target.parent.mkdir(parents=True, exist_ok=True)
    fd, temporary = tempfile.mkstemp(prefix="." + target.name + "-", dir=target.parent)
    try:
        with os.fdopen(fd, "w") as stream:
            json.dump(result, stream, indent=2, allow_nan=False)
            stream.write("\n")
            stream.flush()
            os.fsync(stream.fileno())
        os.link(temporary, target)
    finally:
        os.unlink(temporary)
        directory = os.open(target.parent, os.O_RDONLY | os.O_DIRECTORY)
        try:
            os.fsync(directory)
        finally:
            os.close(directory)
    return target
