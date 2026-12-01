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
INPUTS = (
    "CMakeLists.txt",
    "main.cpp",
    "report.cpp",
    "report.hpp",
    "evidence.hpp",
    "faults.cpp",
    "bodies.cpp",
)
SOURCES = (Path(__file__), *(PROJECT / "journal-report" / name for name in INPUTS))


class ReporterChanged(RuntimeError):
    pass


def digest(path):
    if not path.is_file() or any(p.is_symlink() for p in [path, *path.parents]):
        raise RuntimeError("Missing or linked journal reporter input: " + str(path))
    with path.open("rb") as stream:
        return hashlib.file_digest(stream, "sha256").hexdigest()


def identity():
    return hashlib.sha256(
        "".join(digest(PROJECT / "journal-report" / name) for name in INPUTS).encode()
    ).hexdigest(), digest(BINARY)


def preflight():
    before = identity()
    compiled = subprocess.check_output(
        [str(BINARY), "--source-sha256"], text=True, env={}, timeout=30
    ).strip()
    if compiled != before[0] or identity() != before:
        raise RuntimeError("Journal reporter is stale; run make build-journal-report")
    return before


def run_native(*arguments, data=None, rejection=None, expected_pin=None):
    try:
        before = preflight()
    except (OSError, RuntimeError, subprocess.SubprocessError) as error:
        if expected_pin is not None:
            raise ReporterChanged(
                "Could not reverify the admitted journal reporter"
            ) from error
        raise
    if expected_pin is not None and before != expected_pin:
        raise ReporterChanged("Journal reporter changed since workflow admission")
    finished = subprocess.run(
        [BINARY, *map(str, arguments)],
        input=data,
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE if rejection else None,
        env={},
        timeout=300,
    )
    try:
        unchanged = identity() == before
    except (OSError, RuntimeError) as error:
        raise ReporterChanged(
            "Could not reverify the journal reporter after use"
        ) from error
    if not unchanged:
        raise ReporterChanged("Journal reporter changed during verification")
    if finished.returncode and rejection:
        raise rejection(finished.stderr.decode(errors="replace").strip())
    finished.check_returncode()
    return json.loads(finished.stdout), before[0]


def reduce(root):
    result, source = run_native(ROOT, root.absolute())
    if result["publisher_sha256"] != source:
        raise RuntimeError("Journal reporter changed during reduction")
    return result


def fault_plan(data, history):
    result, _ = run_native(
        "--fault-plan", history.absolute(), data=data, rejection=ValueError
    )
    return result


def reconcile(seed, exported, events, *, expected_pin=None):
    result, _ = run_native(
        "--reconcile-bodies",
        seed.absolute(),
        exported.absolute(),
        data=json.dumps(events, allow_nan=False).encode("utf-8"),
        rejection=RuntimeError,
        expected_pin=expected_pin,
    )
    return result


def body_verifier(pin):
    return {"source_sha256": pin[0], "binary_sha256": pin[1]}


def apply_edit(data, details):
    offset = details["offset"]
    if not 0 <= offset < len(data) or data[offset] != details["old_byte"]:
        raise RuntimeError("Journal bytes do not match the planned edit")
    changed = bytearray(data)
    changed[offset] = details["new_byte"]
    return changed


def check_known_tail(path, validated_bytes, checksum):
    run_native(
        "--check-tail", path.absolute(), validated_bytes, checksum, rejection=ValueError
    )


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
