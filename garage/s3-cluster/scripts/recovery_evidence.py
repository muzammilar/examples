"""Source-bound host reduction of captured Garage recovery evidence."""

import hashlib
import json
from pathlib import Path
import subprocess

ROOT = Path(__file__).absolute().parents[1]
BINARY = ROOT / ".build/report-curator/debug/garage-saved-report"
_PINNED = None
SOURCES = (
    "Cargo.toml",
    "Cargo.lock",
    "build.rs",
    "src/main.rs",
    "src/recovery.rs",
    "src/runtime.rs",
    "src/traffic.rs",
    "src/resources/mod.rs",
    "src/resources/capture.rs",
)


def digest(path):
    if not path.is_file() or any(p.is_symlink() for p in (path, *path.parents)):
        raise RuntimeError("Expected unlinked native recovery tooling: " + str(path))
    with path.open("rb") as stream:
        return hashlib.file_digest(stream, "sha256").hexdigest()


def identity():
    source = hashlib.sha256(
        "".join(digest(ROOT / "report-curator" / name) for name in SOURCES).encode()
    ).hexdigest()
    return source, digest(BINARY)


def preflight():
    global _PINNED
    before = identity()
    if _PINNED is not None and before != _PINNED:
        raise RuntimeError("Native recovery checker changed during this controller run")
    compiled = subprocess.check_output(
        [str(BINARY), "--source-sha256"], text=True, timeout=15, env={}
    ).strip()
    if compiled != before[0] or identity() != before:
        raise RuntimeError(
            "Native recovery evidence checker is stale; run make build-report-native"
        )
    _PINNED = before
    return before


def invoke(arguments, request=None):
    before = preflight()
    result = subprocess.run(
        [str(BINARY), *arguments],
        input=None if request is None else json.dumps(request),
        text=True,
        capture_output=True,
        timeout=120,
        env={},
    )
    if result.returncode:
        raise RuntimeError(result.stderr.strip() or "Native recovery evidence failed")
    if identity() != before:
        raise RuntimeError("Native recovery evidence tooling changed during validation")
    return json.loads(result.stdout)


def check(mode, **request):
    return invoke(["recovery"], {"mode": mode, **request})


def runtime(mode, **request):
    return invoke(["runtime"], {"mode": mode, **request})


def traffic(mode, **request):
    return invoke(["traffic"], {"mode": mode, **request})


def placement(directory):
    return invoke(["placement", str(directory.absolute())])


def artifact_state(path):
    import stat

    if any(p.is_symlink() for p in (path, *path.parents)):
        raise RuntimeError("Linked native audit artifact: " + str(path))
    try:
        value = path.lstat()
    except FileNotFoundError:
        return None
    if not stat.S_ISREG(value.st_mode):
        raise RuntimeError("Expected regular native audit artifact: " + str(path))
    return [
        value.st_dev,
        value.st_ino,
        value.st_size,
        value.st_mtime_ns,
        value.st_ctime_ns,
    ]


def begin_audit(directory, mode):
    outputs = {
        "snapshot": ("native-ring.json", "physical-baseline.json"),
        "wait": ("native-ring.json", "block-placement.json", "physical-recovery.json"),
    }
    if mode not in outputs:
        raise ValueError("Unknown native audit mode")
    inputs = ["fixture.json"] + (["physical-baseline.json"] if mode == "wait" else [])
    frozen = {name: artifact_state(directory / name) for name in inputs}
    if any(value is None for value in frozen.values()):
        raise RuntimeError("Missing native audit input")
    return {
        "inputs": frozen,
        "outputs": {name: artifact_state(directory / name) for name in outputs[mode]},
    }


def finish_audit(directory, before):
    for name, value in before["inputs"].items():
        if artifact_state(directory / name) != value:
            raise RuntimeError(
                "Native audit input changed during this invocation: " + name
            )
    after = {}
    for name, value in before["outputs"].items():
        current = artifact_state(directory / name)
        # The pinned workload publisher creates a new temporary inode, fsyncs it,
        # then replaces the destination. Byte-identical successful output is valid.
        if current is None or value is not None and current[:2] == value[:2]:
            raise RuntimeError(
                "Native audit did not refresh this invocation's output: " + name
            )
        after[name] = current
    return after


if __name__ == "__main__":
    preflight()
