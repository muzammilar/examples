"""Publish a source-bound native journal report, preserving existing evidence."""

import argparse
import hashlib
import json
import os
from pathlib import Path
import subprocess
import tempfile

PROJECT = Path(__file__).resolve().parents[1]
ROOT = PROJECT.parents[1]
BINARY = PROJECT / ".build/journal-report/journal-report"
INPUTS = ("CMakeLists.txt", "main.cpp", "report.cpp", "report.hpp")


def digest(path):
    if not path.is_file() or any(p.is_symlink() for p in [path, *path.parents]):
        raise RuntimeError("Missing or linked journal reporter input: " + str(path))
    with path.open("rb") as stream:
        return hashlib.file_digest(stream, "sha256").hexdigest()


def identity():
    return hashlib.sha256(
        "".join(digest(PROJECT / "journal-report" / name) for name in INPUTS).encode()
    ).hexdigest(), digest(BINARY)


def reduce(root):
    before = identity()
    compiled = subprocess.check_output(
        [str(BINARY), "--source-sha256"], text=True, env={}, timeout=30
    ).strip()
    if compiled != before[0] or identity() != before:
        raise RuntimeError("Journal reporter is stale; run make build-journal-report")
    result = json.loads(
        subprocess.check_output(
            [str(BINARY), str(ROOT), str(root.absolute())],
            text=True,
            env={},
            timeout=300,
        )
    )
    if identity() != before or result["publisher_sha256"] != before[0]:
        raise RuntimeError("Journal reporter changed during reduction")
    return result


def sync_directory(path):
    fd = os.open(path, os.O_RDONLY | os.O_DIRECTORY)
    try:
        os.fsync(fd)
    finally:
        os.close(fd)


def same_result(path, result):
    # Python equality conflates true/1 and false/0 in preserved JSON receipts.
    return json.dumps(json.loads(path.read_text()), sort_keys=True) == json.dumps(
        result, sort_keys=True
    )


def publish(root, output=None):
    result = reduce(root)
    target = (
        output or ROOT / "results/reports" / (root.name + "-journal.json")
    ).absolute()
    if any(p.is_symlink() for p in [target, *target.parents]):
        raise RuntimeError("Refuse linked report output ancestry")
    if output is None:
        target.parent.mkdir(exist_ok=True)
    if target.exists():
        if not target.is_file() or not same_result(target, result):
            raise RuntimeError(
                "Existing journal report differs; select a fresh --output"
            )
        sync_directory(target.parent)
        return target
    fd, temporary = tempfile.mkstemp(prefix="." + target.name + "-", dir=target.parent)
    try:
        with os.fdopen(fd, "w") as stream:
            stream.write(json.dumps(result, indent=2) + "\n")
            stream.flush()
            os.fsync(stream.fileno())
        try:
            os.link(temporary, target)
        except FileExistsError:
            if (
                not target.is_file()
                or target.is_symlink()
                or not same_result(target, result)
            ):
                raise RuntimeError("Concurrent journal report differs")
    finally:
        os.unlink(temporary)
        sync_directory(target.parent)
    return target


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("result_directory", type=Path)
    parser.add_argument("--output", type=Path)
    args = parser.parse_args()
    print(publish(args.result_directory, args.output))
