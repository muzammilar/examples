"""Source-bound interface to the existing local native case reporter."""

import hashlib
import json
from pathlib import Path
import subprocess

TOOL_ROOT = Path(__file__).absolute().parents[1]
_PINNED = None
LOCAL = (
    "Cargo.toml",
    "Cargo.lock",
    "build.rs",
    "src/main.rs",
    "src/journal.rs",
    "src/gate.rs",
)


def digest(path):
    if not path.is_file() or any(p.is_symlink() for p in (path, *path.parents)):
        raise RuntimeError("Expected unlinked native case tooling: " + str(path))
    with path.open("rb") as stream:
        return hashlib.file_digest(stream, "sha256").hexdigest()


def identity():
    link = TOOL_ROOT / "scripts/resource-reducer"
    if not link.is_symlink() or link.readlink() != Path(
        "../../incident-platforms/docker-compose/scripts/resource-reducer"
    ):
        raise RuntimeError("Unexpected tracked resource reducer link")
    resource = (
        TOOL_ROOT.parent / "incident-platforms/docker-compose/scripts/resource-reducer"
    )
    hashes = [digest(TOOL_ROOT / "scripts/case-report" / name) for name in LOCAL]
    hashes += [digest(resource / name) for name in ("Cargo.toml", "src/lib.rs")]
    binary = TOOL_ROOT / ".build/case-report/debug/clickstack-case-report"
    return binary, hashlib.sha256("".join(hashes).encode()).hexdigest(), digest(binary)


def preflight():
    global _PINNED
    before = identity()
    if _PINNED is not None and before != _PINNED:
        raise RuntimeError("Native case gate changed during this controller run")
    if (
        subprocess.check_output(
            [str(before[0]), "--source-sha256"], text=True, timeout=15, env={}
        ).strip()
        != before[1]
        or identity() != before
    ):
        raise RuntimeError("Native case gate is stale; run make build-case-gate")
    _PINNED = before
    return before


def check(root, mode, **request):
    before = preflight()
    response = subprocess.run(
        [str(before[0]), "--gate", mode, str(root.absolute())],
        input=json.dumps(request),
        text=True,
        capture_output=True,
        timeout=120,
        env={},
    )
    if response.returncode:
        raise RuntimeError(response.stderr.strip() or "Native case gate failed")
    if identity() != before:
        raise RuntimeError("Native case gate changed during validation")
    return json.loads(response.stdout)


def case_id(root, case):
    try:
        relative = case.absolute().relative_to(root.absolute() / "results/cases")
    except ValueError as error:
        raise RuntimeError("Case path escaped this example") from error
    if len(relative.parts) != 1:
        raise RuntimeError("Expected a direct example-owned case")
    return relative.name
