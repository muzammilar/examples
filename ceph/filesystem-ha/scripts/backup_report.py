"""Publish the native restore report; retain the shared resource-summary API."""

import argparse
import hashlib
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile

import lab

SOURCE = lab.ROOT / "scripts/backup-report"
BINARY = lab.ROOT / ".build/backup-report/cephfs-backup-report"
INPUTS = ("CMakeLists.txt", "main.cpp", "report.cpp", "report.hpp")


def digest(path):
    with path.open("rb") as stream:
        return hashlib.file_digest(stream, "sha256").hexdigest()


def native(mode, paths, envelope=None):
    return subprocess.check_output(
        [str(BINARY), mode, str(lab.ROOT), *map(str, paths)],
        input=None if envelope is None else json.dumps(envelope),
        text=True,
        timeout=300,
        env={},
    )


def existing_report(target, result):
    if any(path.is_symlink() for path in [target, *target.parents]):
        raise RuntimeError("Refuse linked report output ancestry")
    if not target.is_file() or json.loads(target.read_text()) != result:
        raise RuntimeError("Existing report differs; select a fresh --output path")


def sync_directory(path):
    directory = os.open(path, os.O_RDONLY | os.O_DIRECTORY)
    try:
        os.fsync(directory)
    finally:
        os.close(directory)


def publish(target, result):
    target = target.absolute()
    if any(path.is_symlink() for path in [target, *target.parents]):
        raise RuntimeError("Refuse linked report output ancestry")
    if target.exists():
        existing_report(target, result)
        sync_directory(target.parent)
        return
    fd, temporary = tempfile.mkstemp(prefix="." + target.name + "-", dir=target.parent)
    try:
        with os.fdopen(fd, "w") as stream:
            stream.write(json.dumps(result, indent=2) + "\n")
            stream.flush()
            os.fsync(stream.fileno())
        try:
            os.link(temporary, target)
        except FileExistsError:
            existing_report(target, result)
    finally:
        os.unlink(temporary)
        sync_directory(target.parent)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("manifest", type=Path)
    parser.add_argument("create", type=Path)
    parser.add_argument("restore", type=Path)
    parser.add_argument("--output", type=Path)
    args = parser.parse_args()
    if BINARY.resolve() != BINARY or not BINARY.is_file():
        raise RuntimeError("Run make build-backup-report before publication")
    binary_sha = digest(BINARY)
    source_sha = hashlib.sha256(
        "".join(digest(SOURCE / name) for name in INPUTS).encode("ascii")
    ).hexdigest()
    if (
        subprocess.check_output(
            [str(BINARY), "--source-sha256"], text=True, env={}, timeout=30
        ).strip()
        != source_sha
    ):
        raise RuntimeError("Native backup reporter is stale; rebuild it")
    paths = [args.manifest.absolute(), args.create.absolute(), args.restore.absolute()]
    selected = json.loads(native("--inputs", paths))
    helper = lab.ROOT / "scripts/resource_report.py"
    helper_sha = digest(helper)
    for value in selected.values():
        path = Path(value["path"])
        if digest(path) != value["sha256"]:
            raise RuntimeError("Resource evidence changed before reduction")
        value["summary"] = json.loads(
            subprocess.check_output(
                [sys.executable, str(helper), str(path)], text=True, timeout=300
            )
        )
        if digest(path) != value["sha256"]:
            raise RuntimeError("Resource evidence changed during reduction")
    result = json.loads(native("--report", paths, selected))
    if digest(BINARY) != binary_sha or digest(helper) != helper_sha:
        raise RuntimeError("Report tooling changed during publication")
    if (
        hashlib.sha256(
            "".join(digest(SOURCE / name) for name in INPUTS).encode("ascii")
        ).hexdigest()
        != source_sha
    ):
        raise RuntimeError("Native report sources changed during publication")
    target = args.output or (
        lab.ROOT
        / "reports"
        / ("FILE-RESTORE-" + result["manifest"]["backup"] + ".json")
    )
    publish(target, result)
    print(target)


if __name__ == "__main__":
    main()
