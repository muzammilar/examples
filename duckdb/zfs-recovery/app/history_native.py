"""Optional source-bound audit subprocess; journals and publication stay Python."""

import hashlib
import json
from pathlib import Path
import subprocess

ROOT = Path(__file__).absolute().parents[1]
SOURCES = (
    "CMakeLists.txt",
    "availability.cpp",
    "history.cpp",
    "history.hpp",
    "journal.cpp",
    "journal.hpp",
    "main.cpp",
    "resource_summary.cpp",
    "retirement.cpp",
    "runtime_admission.cpp",
    "suite_completion.cpp",
    "prelaunch.cpp",
    "prelaunch.hpp",
    "prelaunch-case.json",
    "prelaunch-case.hpp.in",
)
LIMIT = 4 * 1024 * 1024
_PIN = None


def digest(path):
    if not path.is_file() or any(p.is_symlink() for p in (path, *path.parents)):
        raise RuntimeError("Missing or linked native history input: " + str(path))
    with path.open("rb") as stream:
        return hashlib.file_digest(stream, "sha256").hexdigest()


def identity():
    source = hashlib.sha256(
        "".join(
            name + ":" + digest(ROOT / "recovery-audit" / name) + "\n"
            for name in SOURCES
        ).encode()
    ).hexdigest()
    if ROOT == Path("/opt/lab"):
        link = ROOT / "ducklab-history"
        binary = link.resolve(strict=True)
        if (
            not link.is_symlink()
            or binary.parent.parent.parent != Path("/nix/store")
            or binary.name != "ducklab-history"
        ):
            raise RuntimeError("Unexpected packaged native history path")
        # The immutable image pins the binary, not merely its claimed source ID.
        pin = ROOT / "native-history.sha256"
        digest(pin)
        fields = pin.read_text().split()
        if fields != [digest(binary), str(binary)]:
            raise RuntimeError("Packaged native history binary differs from its pin")
    else:
        binary = ROOT / ".build/recovery-audit/ducklab-history"
    return binary, source, digest(binary)


def preflight():
    global _PIN
    before = identity()
    if _PIN is not None and before != _PIN:
        raise RuntimeError("Native history changed during this controller run")
    compiled = subprocess.check_output(
        [str(before[0]), "source-sha256"], text=True, timeout=15, env={}
    ).strip()
    if compiled != before[1] or identity() != before:
        raise RuntimeError(
            "Native history is stale; run make native-build and rebuild the tools image"
        )
    _PIN = before
    return before


def provenance():
    binary, source, digest_value = preflight()
    return {
        "mode": "cpp",
        "source_sha256": source,
        "binary_sha256": digest_value,
        "adapter_sha256": digest(Path(__file__).absolute()),
        "scope": "Source-bound read-only history reducer; journal creation, workload and process fencing remain Python.",
    }


def invoke(action, *paths, request=None):
    before = preflight()
    body = None if request is None else json.dumps(request, allow_nan=False)
    if body is not None and len(body.encode()) > 64 * 1024 * 1024:
        raise ValueError("Native history request exceeds 64 MiB")
    completed = subprocess.run(
        [str(before[0]), action, *map(str, paths)],
        input=body,
        text=True,
        capture_output=True,
        timeout=900,
        env={},
    )
    if identity() != before:
        raise RuntimeError("Native history changed during validation")
    if completed.returncode:
        raise RuntimeError(
            completed.stderr.strip() or "Native history validation failed"
        )
    if len(completed.stdout.encode()) > LIMIT:
        raise RuntimeError("Native history response exceeds 4 MiB")
    return json.loads(completed.stdout)
