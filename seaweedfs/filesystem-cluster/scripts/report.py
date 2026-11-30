"""Publish native filesystem qualification using retained observations."""

import argparse
import hashlib
import json
import os
from pathlib import Path
import subprocess
import tempfile

import control as c

SOURCE = c.ROOT / "scripts/qualification-report"
BINARY = c.ROOT / ".build/qualification-report/seaweedfs-qualification-report"
INPUTS = (
    "CMakeLists.txt",
    "main.cpp",
    "report.cpp",
    "native_http.cpp",
    "report.hpp",
    "docker-counter-source/resources.cpp",
    "docker-counter-source/resources.hpp",
    "docker-counter-source/evidence.hpp",
)


def digest(path):
    with path.open("rb") as stream:
        return hashlib.file_digest(stream, "sha256").hexdigest()


def native_cgroup(row):
    sections = {}
    name = None
    for line in row["counters"].splitlines():
        if line.startswith("METRIC:"):
            name = line.removeprefix("METRIC:")
            sections[name] = []
        elif name:
            sections[name].append(line)
    cpu = dict(line.split() for line in sections.get("cpu.stat", []))
    io = {}
    for line in sections.get("io.stat", []):
        for field in line.split()[1:]:
            key, value = field.split("=")
            io[key] = io.get(key, 0) + int(value)
    peak = sections.get("memory.peak", [])
    cache = sections.get("cache_bytes", [])
    return {
        "lifetime_cpu_core_s": int(cpu["usage_usec"]) / 1e6 if cpu else None,
        "memory_peak_bytes": int(peak[0]) if peak else None,
        "lifetime_block_io": io or None,
        "cache_apparent_bytes": int(cache[0].split()[0]) if cache else None,
        "collector_error": row["measurement_error"],
    }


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


def reporter_identity():
    if BINARY.resolve() != BINARY or not BINARY.is_file():
        raise RuntimeError("Run make build-qualification-report before publication")
    source_link = SOURCE / "docker-counter-source"
    expected = c.ROOT.parents[1] / "ceph/filesystem-ha/scripts/recovery-report"
    if not source_link.is_symlink() or source_link.resolve() != expected:
        raise RuntimeError("Expected the tracked Docker counter source")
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
        raise RuntimeError("Native qualification reporter is stale; rebuild it")
    return source_sha, binary_sha


def resource_window(window):
    identity = reporter_identity()
    result = subprocess.check_output(
        [str(BINARY), "--resources", str(c.ROOT), str(window)],
        cwd=c.ROOT,
        text=True,
        env={},
        timeout=300,
    )
    if reporter_identity() != identity:
        raise RuntimeError("Report tooling changed while summarizing Docker counters")
    return json.loads(result)


def journal_proof(root):
    identity = reporter_identity()
    result = subprocess.run(
        [str(BINARY), "--journal-proof", str(root)],
        cwd=c.ROOT,
        text=True,
        capture_output=True,
        env={},
        timeout=300,
    )
    if result.returncode:
        raise RuntimeError(result.stderr.strip() or "Native journal proof failed")
    if reporter_identity() != identity:
        raise RuntimeError("Report tooling changed while verifying journals")
    return json.loads(result.stdout)


def fault_admission(mode, **facts):
    identity = reporter_identity()
    result = subprocess.run(
        [str(BINARY), "--fault-admission", str(c.ROOT)],
        input=json.dumps({"mode": mode, **facts}, allow_nan=False),
        cwd=c.ROOT,
        text=True,
        capture_output=True,
        env={},
        timeout=60,
    )
    if result.returncode:
        raise RuntimeError(result.stderr.strip() or "Native fault evidence rejected")
    if reporter_identity() != identity:
        raise RuntimeError("Qualification reporter changed during fault validation")
    return json.loads(result.stdout)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    for name in ("case", "resources", "native", "locks"):
        parser.add_argument(name, type=Path)
    parser.add_argument("--output", type=Path)
    args = parser.parse_args()
    identity = reporter_identity()
    paths = [
        path.absolute() for path in (args.case, args.resources, args.native, args.locks)
    ]
    for path in paths:
        if ".." in path.parts:
            raise RuntimeError("Refuse traversing report inputs")
        if any(p.is_symlink() for p in [path, *path.parents]):
            raise RuntimeError("Refuse linked report inputs")
        path.relative_to(c.ROOT / "results")
    if (
        not paths[0].is_dir()
        or not paths[3].is_dir()
        or any(not path.is_file() for path in paths[1:3])
    ):
        raise RuntimeError("Invalid report input types")
    resources, native = paths[1:3]
    raw_resources_sha, raw_native_sha = digest(resources), digest(native)
    metrics = resource_window(resources.relative_to(c.ROOT))
    storage = json.loads(native.read_text())
    envelope = {
        "resources": {"sha256": raw_resources_sha, "summary": metrics},
        "native": {
            "sha256": raw_native_sha,
            "cgroups": {
                role: native_cgroup(row)
                for role, row in storage["native_cgroups"].items()
            },
        },
    }
    if digest(resources) != raw_resources_sha or digest(native) != raw_native_sha:
        raise RuntimeError("Measurement inputs changed during reduction")
    result = json.loads(
        subprocess.check_output(
            [str(BINARY), str(c.ROOT), *map(str, paths)],
            input=json.dumps(envelope),
            text=True,
            env={},
            timeout=300,
        )
    )
    if reporter_identity() != identity:
        raise RuntimeError("Report tooling changed during publication")
    target = args.output or c.ROOT / "reports/QUALIFICATION.json"
    publish(target, result)
    print(target)


if __name__ == "__main__":
    main()
