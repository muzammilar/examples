"""Run the source-bound native reducer against one saved Docker resource stream."""

import hashlib
from pathlib import Path
import stat
import subprocess
import sys


ROOT = Path(__file__).parent.resolve().parent
SOURCE = Path(__file__).resolve().parents[1] / "resource-evidence"
BINARY = ROOT / ".build/resource-evidence/cdc-resource-evidence"
SOURCES = tuple(SOURCE / name for name in ("CMakeLists.txt", "main.cpp"))


def regular_file(path):
    metadata = path.stat(follow_symlinks=False)
    if not stat.S_ISREG(metadata.st_mode) or any(
        parent.is_symlink() for parent in path.absolute().parents
    ):
        raise RuntimeError(f"Expected a regular unlinked resource input: {path}")
    return metadata


def digest(path):
    regular_file(path)
    checksum = hashlib.sha256()
    with path.open("rb") as stream:
        for block in iter(lambda: stream.read(2**20), b""):
            checksum.update(block)
    return checksum.hexdigest()


def native_identity():
    if (ROOT / "resource-evidence").resolve() != SOURCE:
        raise RuntimeError("The local reducer source does not match its tracked bridge")
    sources = "".join(digest(path) for path in SOURCES)
    return hashlib.sha256(sources.encode("ascii")).hexdigest(), digest(BINARY)


def stream_identity(path):
    result = regular_file(path)
    return (
        result.st_dev,
        result.st_ino,
        result.st_size,
        result.st_mtime_ns,
        result.st_ctime_ns,
    )


def reduce(path):
    try:
        identity = native_identity()
    except FileNotFoundError as error:
        raise RuntimeError(
            "Native resource reducer is missing; run make build-resource-evidence"
        ) from error
    compiled = subprocess.check_output(
        [BINARY, "--source-sha256"], text=True, timeout=15, env={}
    ).strip()
    if compiled != identity[0] or native_identity() != identity:
        raise RuntimeError(
            "Native resource reducer is stale; run make build-resource-evidence"
        )
    before = stream_identity(path)
    report = subprocess.run(
        [BINARY, path], text=True, capture_output=True, timeout=120, env={}
    )
    if report.returncode:
        raise RuntimeError(report.stderr.strip() or "Native resource report failed")
    if stream_identity(path) != before or native_identity() != identity:
        raise RuntimeError(
            "Resource evidence or its native reducer changed during reduction"
        )
    return report.stdout


def main():
    if len(sys.argv) != 2:
        raise SystemExit("usage: resource_report.py RESOURCE.jsonl")
    sys.stdout.write(reduce(Path(sys.argv[1])))


if __name__ == "__main__":
    main()
