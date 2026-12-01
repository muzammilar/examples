"""Source-bound interface to the local retained-evidence checker."""

import hashlib
import json
from pathlib import Path
import subprocess

TOOL_ROOT = Path(__file__).absolute().parents[1]
SOURCES = (
    "Cargo.toml",
    "Cargo.lock",
    "build.rs",
    "src/main.rs",
    "src/retained.rs",
    "src/observation.rs",
)
_PINNED = None


def digest(path):
    if any(p.is_symlink() for p in (path, *path.parents)) or not path.is_file():
        raise RuntimeError("Expected unlinked native tooling: " + str(path))
    value = hashlib.sha256()
    with path.open("rb") as stream:
        for block in iter(lambda: stream.read(65536), b""):
            value.update(block)
    return value.hexdigest()


def identity():
    hashes = [digest(TOOL_ROOT / "scripts/case-report" / name) for name in SOURCES]
    link = TOOL_ROOT / "scripts/resource-reducer"
    expected = (
        TOOL_ROOT.parents[1]
        / "incident-platforms/docker-compose/scripts/resource-reducer"
    )
    if (
        not link.is_symlink()
        or link.readlink()
        != Path("../../../incident-platforms/docker-compose/scripts/resource-reducer")
        or link.resolve() != expected
    ):
        raise RuntimeError("Expected the tracked resource reducer source link")
    hashes.extend(digest(expected / name) for name in ("Cargo.toml", "src/lib.rs"))
    binary = TOOL_ROOT / ".build/case-report/debug/three-signal-case-report"
    return binary, hashlib.sha256("".join(hashes).encode()).hexdigest(), digest(binary)


def preflight():
    global _PINNED
    before = identity()
    if _PINNED is not None and before != _PINNED:
        raise RuntimeError("Retained checker changed during this controller run")
    if (
        subprocess.check_output(
            [str(before[0]), "--source-sha256"], text=True, timeout=15, env={}
        ).strip()
        != before[1]
        or identity() != before
    ):
        raise RuntimeError("Retained checker is stale; run make build-evidence")
    _PINNED = before
    return before


def check(root, mode, **request):
    before = preflight()
    result = subprocess.run(
        [str(before[0]), "--retained", mode, str(root.absolute())],
        input=json.dumps(request),
        text=True,
        capture_output=True,
        timeout=120,
        env={},
    )
    if result.returncode:
        raise RuntimeError(result.stderr.strip() or "Retained checker failed")
    if identity() != before:
        raise RuntimeError("Retained checker changed during qualification")
    return json.loads(result.stdout)


if __name__ == "__main__":
    import argparse

    parser = argparse.ArgumentParser(
        description="Read a retained resource window without contacting Docker"
    )
    parser.add_argument("window")
    parser.add_argument("phase_prefix", nargs="?")
    args = parser.parse_args()
    print(
        json.dumps(
            check(
                TOOL_ROOT,
                "resource-window",
                path=args.window,
                phase_prefix=args.phase_prefix,
            ),
            indent=2,
        )
    )
